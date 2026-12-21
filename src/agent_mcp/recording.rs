use super::*;
use crate::{
    client::{Data, LoginConfigHandler},
    flutter::FlutterSession,
};
use std::sync::mpsc;
use tokio::sync::mpsc::UnboundedSender;

const TIMEOUT: Duration = Duration::from_secs(3);
const UNKNOWN: &str = "Recording outcome unknown. Check get_recording_status before retrying";

#[derive(Clone)]
pub struct Request {
    id: SessionID,
    target: Option<bool>,
    deadline: Instant,
    reply: mpsc::Sender<Result<Option<Value>, String>>,
}

fn check_session(s: &FlutterSession, sender: &UnboundedSender<Data>) -> Result<(), String> {
    if !s.is_default() {
        return Err("Recording requires a remote desktop session".into());
    }
    session::ready(s)?;
    if !s.connection_round_state.lock().unwrap().is_connected()
        || !s
            .sender
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|tx| tx.same_channel(sender))
    {
        return Err("Connection changed during recording control".into());
    }
    Ok(())
}

impl Request {
    // Run in the connection loop, serialized with UI recording and permission changes.
    pub(crate) fn apply(
        &self,
        sender: UnboundedSender<Data>,
        video_ready: bool,
        update: impl FnOnce(),
    ) {
        let result = session::get(self.id).and_then(|s| {
            check_session(&s, &sender)?;
            if self.target.is_some() {
                writable()?;
            }
            self.execute(&s, &sender, video_ready, update)
        });
        if self.reply.send(result).is_err() {
            log::debug!("MCP recording caller is no longer waiting");
        }
    }

    fn execute(
        &self,
        s: &FlutterSession,
        sender: &UnboundedSender<Data>,
        video_ready: bool,
        update: impl FnOnce(),
    ) -> Result<Option<Value>, String> {
        let (previous, permission) = {
            let lc = s.lc.read().unwrap();
            (lc.record_state, lc.record_permission)
        };
        if self.target == Some(true) && !permission {
            return Err("Remote recording permission denied".into());
        }
        // The first video thread initializes record_state from the auto-record setting.
        if self.target.is_some() && !video_ready {
            return Ok(None);
        }
        let change = self.target.filter(|target| *target != previous);
        if let Some(start) = change {
            if Instant::now() >= self.deadline {
                return Err("Recording request expired before execution".into());
            }
            s.lc.write().unwrap().record_state = start;
            update();
            if start {
                sender
                    .send(Data::Message(LoginConfigHandler::refresh()))
                    .map_err(|_| UNKNOWN)?;
            }
        }
        let lc = s.lc.read().unwrap();
        Ok(Some(json!({
            "session": self.id.to_string(), "recording": video_ready && lc.record_state,
            "recording_permission": lc.record_permission, "video_ready": video_ready,
            "changed": change.is_some(), "storage": "controller", "file_verified": false
        })))
    }
}

pub(super) fn call(id: SessionID, s: &FlutterSession, target: Option<bool>) -> ToolResult {
    let sender = s
        .sender
        .read()
        .unwrap()
        .clone()
        .ok_or("Session transport is not ready")?;
    check_session(s, &sender)?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if Instant::now() >= deadline {
            return Err("No video frame received before recording timeout".into());
        }
        let (reply, rx) = mpsc::channel();
        sender
            .send(Data::AgentRecording(Request {
                id,
                target,
                deadline,
                reply,
            }))
            .map_err(|_| "Session transport is closed")?;
        let response = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| UNKNOWN)??;
        if let Some(mut status) = response {
            check_session(&session::get(id)?, &sender)?;
            if target.is_some() {
                status["save_directory"] = json!(crate::ui_interface::video_save_directory(false));
            }
            return Ok(success(status));
        }
        // Only a definite not-yet-started reply permits another attempt on this transport.
        std::thread::sleep(
            Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_is_bound_to_one_authenticated_desktop_transport() {
        use hbb_common::rendezvous_proto::ConnType;

        let s = FlutterSession::default();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        *s.sender.write().unwrap() = Some(tx.clone());
        s.connection_round_state.lock().unwrap().set_connected();
        assert!(check_session(&s, &tx).is_err());
        s.lc.write().unwrap().peer_info = Some(Default::default());
        check_session(&s, &tx).unwrap();
        for kind in [ConnType::TERMINAL, ConnType::FILE_TRANSFER] {
            s.lc.write().unwrap().conn_type = kind;
            assert!(check_session(&s, &tx).is_err());
        }
        s.lc.write().unwrap().conn_type = ConnType::DEFAULT_CONN;
        let (replacement, _rx) = tokio::sync::mpsc::unbounded_channel();
        *s.sender.write().unwrap() = Some(replacement.clone());
        assert!(check_session(&s, &tx).is_err());
        check_session(&s, &replacement).unwrap();
    }

    #[test]
    fn recording_waits_for_video_respects_permission_and_refreshes_only_on_start() {
        let s = FlutterSession::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut request = Request {
            id: SessionID::new_v4(),
            target: Some(true),
            deadline: Instant::now() + TIMEOUT,
            reply: mpsc::channel().0,
        };
        let unexpected = || panic!("unexpected recording change");
        s.lc.write().unwrap().record_permission = false;
        assert!(request.execute(&s, &tx, true, unexpected).is_err());
        s.lc.write().unwrap().record_permission = true;
        assert!(request
            .execute(&s, &tx, false, unexpected)
            .unwrap()
            .is_none());
        assert!(!s.lc.read().unwrap().record_state);
        let started = request.execute(&s, &tx, true, || {}).unwrap().unwrap();
        assert_eq!(started["recording"], true);
        assert_eq!(started["changed"], true);
        assert!(
            matches!(rx.try_recv(), Ok(Data::Message(msg)) if msg == LoginConfigHandler::refresh())
        );
        let repeated = request.execute(&s, &tx, true, unexpected).unwrap().unwrap();
        assert_eq!(repeated["changed"], false);
        request.target = None;
        let status = request.execute(&s, &tx, true, unexpected).unwrap().unwrap();
        assert_eq!(status["recording"], true);
        request.target = Some(false);
        let stopped = request.execute(&s, &tx, true, || {}).unwrap().unwrap();
        assert_eq!(stopped["recording"], false);
        assert_eq!(stopped["file_verified"], false);
        request.execute(&s, &tx, true, unexpected).unwrap();
        request.target = Some(true);
        request.deadline = Instant::now();
        assert!(request.execute(&s, &tx, true, unexpected).is_err());
        assert!(!s.lc.read().unwrap().record_state);
        assert!(rx.try_recv().is_err());
    }
}
