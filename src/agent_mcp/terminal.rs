use super::*;
use crate::{client::Data, flutter::FlutterSession};
use hbb_common::{
    base64::{engine::general_purpose::STANDARD, Engine as _},
    message_proto::{
        CloseTerminal, Message, OpenTerminal, ResizeTerminal, TerminalAction, TerminalData,
    },
};

pub(crate) mod initialization;

pub(crate) fn initialize_ui(
    session: &crate::flutter::FlutterSession,
    state: &initialization::State,
    stream: Option<&flutter_rust_bridge::StreamSink<crate::flutter_ffi::EventToUI>>,
) {
    let Some(stream) = stream else {
        return;
    };
    if !session.is_terminal()
        || !session
            .connection_round_state
            .lock()
            .unwrap()
            .is_connected()
        || session.lc.read().unwrap().peer_info.is_none()
        || !session
            .sender
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|sender| !sender.is_closed())
    {
        return;
    }
    for event in state.events() {
        stream.add(crate::flutter_ffi::EventToUI::Event(event));
    }
}

pub(crate) fn mark_action(action: &mut hbb_common::message_proto::TerminalAction) {
    action
        .special_fields
        .mut_unknown_fields()
        .add_varint(50003, 1);
}

pub(crate) fn is_action(action: &hbb_common::message_proto::TerminalAction) -> bool {
    matches!(
        action.special_fields.unknown_fields().get(50003),
        Some(hbb_common::protobuf::UnknownValueRef::Varint(1))
    )
}

pub(super) struct Terminal {
    pub phase: &'static str,
    pub output: ByteLog,
    pub generation: u64,
    pub details: Value,
}

impl Default for Terminal {
    fn default() -> Self {
        Self {
            phase: "starting",
            output: ByteLog::default(),
            generation: 1,
            details: json!({}),
        }
    }
}

impl Terminal {
    pub fn begin(&mut self) -> bool {
        if matches!(self.phase, "starting" | "ready") {
            return false;
        }
        self.phase = "starting";
        self.generation += 1;
        self.output = ByteLog::default();
        self.details = json!({});
        true
    }

    fn response(&mut self, data: &Value) {
        match data["type"].as_str() {
            Some("opened") => {
                self.phase = if data["success"] == true {
                    "ready"
                } else {
                    "failed"
                };
                self.details = data.clone();
            }
            Some("closed") => {
                self.phase = "exited";
                self.details = data.clone();
            }
            Some("error") => {
                self.phase = if data["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("Terminal service") && m.contains("not found"))
                {
                    "service_lost"
                } else {
                    "failed"
                };
                self.details = data.clone();
            }
            _ => {}
        }
    }
}

pub(super) fn reconnected(state: &SessionState) {
    for terminal in state.terminals.lock().unwrap().values_mut() {
        if terminal.phase != "exited" {
            terminal.phase = "disconnected";
        }
    }
}

pub(super) fn response(state: &SessionState, data: &Value) {
    let Some(id) = data["terminal_id"]
        .as_i64()
        .and_then(|id| i32::try_from(id).ok())
    else {
        return;
    };
    let mut terminals = state.terminals.lock().unwrap();
    // A service-wide failure with ID zero also completes pending opens.
    if id == 0 && data["type"] == "error" {
        for terminal in terminals.values_mut().filter(|t| t.phase != "exited") {
            terminal.response(data);
        }
        return;
    }
    if id <= 0 || (terminals.len() >= 16 && !terminals.contains_key(&id)) {
        return;
    }
    let entry = terminals.entry(id).or_default();
    if data["type"] == "data" {
        if let Some(encoded) = data["data"].as_str() {
            match STANDARD.decode(encoded) {
                Ok(bytes) => entry.output.append(&bytes),
                Err(error) => log::warn!("MCP terminal frame: {error}"),
            }
        }
    } else {
        entry.response(data);
    }
}

pub(super) fn opened(state: &SessionState, id: i32, timeout_ms: u64) -> Value {
    let started = Instant::now();
    loop {
        let terminals = state.terminals.lock().unwrap();
        let Some(terminal) = terminals.get(&id) else {
            return json!({"terminal_id":id,"state":"unknown","ready":false});
        };
        if terminal.phase != "starting" || started.elapsed() >= Duration::from_millis(timeout_ms) {
            return json!({"terminal_id":id,"state":terminal.phase,"ready":terminal.phase == "ready",
                "generation":terminal.generation,"details":terminal.details,
                "waited_ms":started.elapsed().as_millis() as u64});
        }
        drop(terminals);
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn send_action(
    s: &FlutterSession,
    state: &SessionState,
    name: &str,
    args: &Map<String, Value>,
) -> Result<(), String> {
    if !s.is_terminal() {
        return Err("A terminal session is required".into());
    }
    let id = number(args, "terminal_id", 1) as i32;
    if name == "terminal_open" {
        let mut terminals = state.terminals.lock().unwrap();
        if let Some(terminal) = terminals.get_mut(&id) {
            if !terminal.begin() {
                return Ok(());
            }
        } else if terminals.len() >= 16 {
            return Err("Maximum 16 terminals per session".into());
        }
        terminals.entry(id).or_default();
    } else if !state
        .terminals
        .lock()
        .unwrap()
        .get(&id)
        .is_some_and(|terminal| terminal.phase == "ready")
    {
        return Err("Terminal is not ready; wait for a successful opened event".into());
    }
    let mut action = TerminalAction::new();
    let rows = number(args, "rows", 24) as u32;
    let cols = number(args, "cols", 80) as u32;
    match name {
        "terminal_open" => action.set_open(OpenTerminal {
            terminal_id: id,
            rows,
            cols,
            ..Default::default()
        }),
        "terminal_input" => action.set_data(TerminalData {
            terminal_id: id,
            data: bytes::Bytes::from(string(args, "text")?.to_owned()),
            ..Default::default()
        }),
        "terminal_resize" => action.set_resize(ResizeTerminal {
            terminal_id: id,
            rows,
            cols,
            ..Default::default()
        }),
        "terminal_close" => action.set_close(CloseTerminal {
            terminal_id: id,
            ..Default::default()
        }),
        _ => return Err("Unknown terminal operation".into()),
    }
    let mut msg = Message::new();
    mark_action(&mut action);
    msg.set_terminal_action(action);
    if let Err(error) = session::send(s, Data::Message(msg)) {
        response(
            state,
            &json!({"terminal_id":id,"type":"error","message":error}),
        );
        return Err(error);
    }
    Ok(())
}

pub(super) fn output(state: &SessionState, args: &Map<String, Value>) -> ToolResult {
    let terminals = state.terminals.lock().unwrap();
    let terminal = terminals
        .get(&(number(args, "terminal_id", 1) as i32))
        .ok_or("Unknown terminal")?;
    let (bytes, next, truncated) = terminal.output.read(
        number(args, "cursor", 0) as u64,
        number(args, "limit", 65536) as usize,
    )?;
    let raw = String::from_utf8_lossy(&bytes);
    let include_bytes = args.get("include_base64") != Some(&Value::Bool(false))
        || matches!(&raw, std::borrow::Cow::Owned(_));
    let text = if flag(args, "strip_ansi") {
        super::process::plain_terminal_output(&raw)
    } else {
        raw.into_owned()
    };
    let mut result = json!({
        "ready":terminal.phase == "ready","state":terminal.phase,
        "generation":terminal.generation,"details":terminal.details,
        "text":text,"next_cursor":next,"truncated":truncated
    });
    if include_bytes {
        result["data_base64"] = json!(STANDARD.encode(&bytes));
    }
    Ok(success(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_preserves_split_utf8_and_byte_cursors() {
        let state = SessionState::default();
        let bytes = "红".as_bytes();
        response(
            &state,
            &json!({"type":"data","terminal_id":1,"data":STANDARD.encode(bytes)}),
        );
        let read = |limit| {
            let args = json!({"terminal_id":1,"limit":limit,"include_base64":false});
            output(&state, args.as_object().unwrap()).unwrap()["structuredContent"].clone()
        };
        let partial = read(1);
        assert_eq!(partial["next_cursor"], 1);
        assert_eq!(partial["data_base64"], STANDARD.encode(&bytes[..1]));
        let full = read(3);
        assert_eq!(full["text"], "红");
        assert_eq!(full["next_cursor"], 3);
        assert!(full.get("data_base64").is_none());
    }

    #[test]
    fn mcp_marker_survives_wire_encoding_without_changing_ui_actions() {
        use hbb_common::{message_proto::TerminalAction, protobuf::Message as _};
        let mut action = TerminalAction::new();
        assert!(!is_action(&action));
        mark_action(&mut action);
        let decoded = TerminalAction::parse_from_bytes(&action.write_to_bytes().unwrap()).unwrap();
        assert!(is_action(&decoded));
    }

    #[test]
    fn service_errors_complete_all_pending_opens_without_creating_id_zero() {
        let state = SessionState::default();
        for id in [1, 2] {
            state
                .terminals
                .lock()
                .unwrap()
                .insert(id, Terminal::default());
        }
        response(
            &state,
            &json!({"terminal_id":0,"type":"error","message":"Terminal service ts_test not found"}),
        );
        for id in [1, 2] {
            let result = opened(&state, id, 1000);
            assert_eq!(result["state"], "service_lost");
            assert_eq!(result["ready"], false);
        }
        assert!(!state.terminals.lock().unwrap().contains_key(&0));
    }

    #[test]
    fn reopen_is_idempotent_and_reconnect_requires_a_fresh_ack() {
        let state = Arc::new(SessionState::default());
        state
            .terminals
            .lock()
            .unwrap()
            .insert(7, Terminal::default());
        assert!(!state.terminals.lock().unwrap().get_mut(&7).unwrap().begin());
        assert_eq!(opened(&state, 7, 0)["state"], "starting");
        let remote = state.clone();
        let reply = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            response(
                &remote,
                &json!({"terminal_id":7,"type":"opened","success":true,"service_id":"ts_test","pid":42}),
            );
        });
        assert_eq!(opened(&state, 7, 1000)["state"], "ready");
        reply.join().unwrap();
        reconnected(&state);
        assert_eq!(opened(&state, 7, 0)["state"], "disconnected");
        let mut terminals = state.terminals.lock().unwrap();
        let terminal = terminals.get_mut(&7).unwrap();
        assert!(terminal.begin());
        assert_eq!(terminal.generation, 2);
        assert_eq!(terminal.phase, "starting");
        drop(terminals);
        response(
            &state,
            &json!({"terminal_id":7,"type":"opened","success":false,"message":"permission denied"}),
        );
        assert_eq!(
            opened(&state, 7, 0)["details"]["message"],
            "permission denied"
        );
        response(
            &state,
            &json!({"terminal_id":7,"type":"closed","exit_code":7}),
        );
        assert_eq!(opened(&state, 7, 0)["state"], "exited");
        assert_eq!(opened(&state, 7, 0)["details"]["exit_code"], 7);
    }
}
