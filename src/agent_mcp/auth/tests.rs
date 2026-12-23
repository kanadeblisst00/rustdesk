use super::*;
use crate::{
    agent_mcp::{session, states, track, RequestBudget},
    client::Interface,
    flutter::{sessions, FlutterSession},
    flutter_ffi::SessionID,
};
use hbb_common::{
    config, message_proto::*, protobuf::Message as _, rendezvous_proto::ConnType,
    tcp::FramedStream, tokio,
};
use serde_json::{json, Value};
use std::time::Duration;

fn isolated(name: &str) -> bool {
    const CHILD: &str = "RUSTDESK_MCP_AUTH_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("agent_mcp::auth::tests::{name}"),
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return false;
    }
    *config::APP_NAME.write().unwrap() = format!("RustDeskAuthTest-{}", SessionID::new_v4());
    config::OVERWRITE_LOCAL_SETTINGS.write().unwrap().extend([
        ("enable-agent-mcp".into(), "Y".into()),
        ("agent-mcp-devices".into(), String::new()),
        ("agent-mcp-read-only".into(), "N".into()),
    ]);
    true
}

fn terminal() -> (
    SessionID,
    FlutterSession,
    tokio::sync::mpsc::UnboundedReceiver<client::Data>,
) {
    let s = FlutterSession::default();
    s.lc.write().unwrap().initialize(
        "auth-test-peer".into(),
        ConnType::TERMINAL,
        None,
        false,
        None,
        None,
        None,
    );
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    *s.sender.write().unwrap() = Some(tx);
    let id = SessionID::new_v4();
    sessions::insert_session(id, ConnType::TERMINAL, s.clone());
    (id, s, rx)
}

fn transport() -> (hbb_common::Stream, hbb_common::Stream) {
    let (client, server) = tokio::io::duplex(65536);
    let address = "127.0.0.1:1".parse().unwrap();
    (
        hbb_common::Stream::Tcp(FramedStream::from(client, address)),
        hbb_common::Stream::Tcp(FramedStream::from(server, address)),
    )
}

async fn challenge(s: &FlutterSession, preset: &str) -> LoginRequest {
    let (mut client, mut server) = transport();
    assert!(
        client::handle_hash(
            s.lc.clone(),
            preset,
            Hash {
                salt: "fixture-salt".into(),
                challenge: "fixture-challenge".into(),
                ..Default::default()
            },
            &**s,
            &mut client
        )
        .await
    );
    let bytes = server.next_timeout(1000).await.unwrap().unwrap();
    let message = Message::parse_from_bytes(&bytes).unwrap();
    match message.union.unwrap() {
        message::Union::LoginRequest(request) => request,
        _ => panic!("Expected an actual login request"),
    }
}

fn connect(timeout: u64) -> Value {
    session::connect(
        &RequestBudget::default(),
        json!({"device_id":"auth-test-peer", "kind":"terminal", "timeout_ms":timeout})
            .as_object()
            .unwrap(),
    )
    .unwrap()["structuredContent"]
        .clone()
}

#[test]
fn disconnected_transport_is_not_authentication_and_wait_expiry_is_explicit() {
    if !isolated("disconnected_transport_is_not_authentication_and_wait_expiry_is_explicit") {
        return;
    }
    let (id, s, _rx) = terminal();
    begin(&s.lc);
    let args = json!({"timeout_ms":0});
    let budget = RequestBudget::default();
    let waiting = wait_for_session(&budget, id, &s, args.as_object().unwrap()).unwrap();
    assert_eq!(
        waiting["structuredContent"]["authentication"],
        "authenticating"
    );
    assert_eq!(waiting["structuredContent"]["wait_timed_out"], true);
    s.lc.write().unwrap().peer_info = Some(PeerInfo::default());
    let ready = wait_for_session(&budget, id, &s, args.as_object().unwrap()).unwrap();
    assert_eq!(ready["structuredContent"]["connected"], true);
    assert_eq!(ready["structuredContent"]["wait_timed_out"], false);
    s.connection_round_state.lock().unwrap().set_disconnected(0);
    let closed = wait_for_session(&budget, id, &s, args.as_object().unwrap()).unwrap();
    assert_eq!(closed["structuredContent"]["connected"], false);
    assert_eq!(closed["structuredContent"]["authentication"], "disconnected");
    assert_eq!(closed["structuredContent"]["wait_timed_out"], false);
    let mut round = s.connection_round_state.lock().unwrap();
    let current = round.new_round();
    assert!(!round.is_disconnected());
    assert!(!round.set_disconnected(current - 1));
    assert!(!round.is_disconnected());
}

#[test]
fn process_calls_negotiate_once_per_connection_and_do_not_replay() {
    use crate::agent_mcp::{process, wire::PROCESS};
    if !isolated("process_calls_negotiate_once_per_connection_and_do_not_replay") {
        return;
    }
    let (id, s, mut rx) = terminal();
    s.lc.write().unwrap().peer_info = Some(PeerInfo::default());
    let state = track(id, false).unwrap();
    let args = json!({"session":id.to_string()});
    let call = |budget: &RequestBudget| {
        process::call(
            budget,
            id,
            &s,
            &state,
            "list_processes",
            args.as_object().unwrap(),
        )
    };
    let cancelled = RequestBudget::default();
    cancelled.cancel();
    assert!(call(&cancelled).unwrap_err().contains("not_sent"));
    assert!(rx.try_recv().is_err());

    let mut receive = |operation: &str| {
        let limit = std::time::Instant::now() + Duration::from_secs(3);
        let msg = loop {
            if let Ok(client::Data::Message(msg)) = rx.try_recv() {
                break msg;
            }
            assert!(std::time::Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(5));
        };
        let request = PROCESS.decode(&msg).unwrap().unwrap();
        assert_eq!(request["operation"], operation);
        request
    };
    let respond = |request: &Value, result: Value| {
        let reply = PROCESS
            .encode(&json!({"protocol":request["protocol"],
            "id":request["id"],"result":result}))
            .unwrap();
        assert!(process::response("auth-test-peer", true, &reply));
    };
    let mut exchange = |operation: &str, result: Value| respond(&receive(operation), result);
    for (reconnect, handshake) in [(false, true), (false, false), (true, true)] {
        if reconnect {
            state.connection_ready();
        }
        std::thread::scope(|scope| {
            let run = scope.spawn(|| call(&RequestBudget::default()));
            if handshake {
                let tool = &rustdesk_agent_mcp::catalog::lookup("list_processes")
                    .unwrap()
                    .definition;
                exchange(
                    "get_process_capabilities",
                    json!({
                        "negotiated":true, "protocol":rustdesk_agent_mcp::process::WIRE_VERSION, "operations":[tool]
                    }),
                );
            }
            exchange("list_processes", json!({"jobs":[]}));
            assert_eq!(
                run.join().unwrap().unwrap()["structuredContent"]["jobs"],
                json!([])
            );
        });
    }
    std::thread::scope(|scope| {
        let refresh = scope.spawn(|| {
            process::negotiate(
                &RequestBudget::default(), id, &s, &state, args.as_object().unwrap(),
            )
        });
        exchange(
            "get_process_capabilities",
            json!({"negotiated":true,"protocol":rustdesk_agent_mcp::process::WIRE_VERSION,
                "operations":[{"name":"list_processes"}]}),
        );
        assert!(refresh.join().unwrap().unwrap_err().contains("remote_capability_mismatch"));
        assert!(!state.process.negotiated(state.generation()));
    });

    std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            let args = json!({"session":id.to_string(),"job_id":"test"});
            process::call(
                &RequestBudget::default(),
                id,
                &s,
                &state,
                "cancel_process",
                args.as_object().unwrap(),
            )
        });
        let request = receive("get_process_capabilities");
        config::OVERWRITE_LOCAL_SETTINGS
            .write()
            .unwrap()
            .insert("agent-mcp-read-only".into(), "Y".into());
        let tool = &rustdesk_agent_mcp::catalog::lookup("cancel_process").unwrap().definition;
        respond(
            &request,
            json!({"negotiated":true,"protocol":rustdesk_agent_mcp::process::WIRE_VERSION,
                "operations":[tool]}),
        );
        let error = run.join().unwrap().unwrap_err();
        assert!(error.contains("permission_denied"));
        assert!(error.contains("not_sent"));
    });
    assert!(rx.try_recv().is_err());
}

#[test]
fn readiness_waits_for_delayed_authentication_on_the_original_uuid() {
    if !isolated("readiness_waits_for_delayed_authentication_on_the_original_uuid") { return; }
    let (id,s,_rx) = terminal();
    let state = track(id,false).unwrap();
    begin(&s.lc);
    let remote = s.clone();
    let authentication = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        remote.lc.write().unwrap().peer_info = Some(PeerInfo::default());
    });
    let args = json!({"channel":"authentication","timeout_ms":2000});
    let result = crate::agent_mcp::readiness::wait(
        &RequestBudget::default(),
        id,
        &s,
        &state,
        args.as_object().unwrap(),
    )
    .unwrap();
    authentication.join().unwrap();
    assert_eq!(result["structuredContent"]["ready"],true);
    assert_eq!(result["structuredContent"]["session"],id.to_string());
    assert_eq!(session::list().len(),1);
    assert_eq!(result["structuredContent"]["readiness"]["command_channel"],"unverified");
    s.connection_round_state.lock().unwrap().set_disconnected(0);
    let disconnected = crate::agent_mcp::readiness::wait(
        &RequestBudget::default(),
        id,
        &s,
        &state,
        args.as_object().unwrap(),
    )
    .unwrap();
    assert_eq!(disconnected["structuredContent"]["ready"], false);
    assert_eq!(
        disconnected["structuredContent"]["authentication"],
        "disconnected"
    );
}

#[test]
fn connect_restarts_a_disconnected_round_and_preserves_the_session() {
    if !isolated("connect_restarts_a_disconnected_round_and_preserves_the_session") {
        return;
    }
    let s = FlutterSession::default();
    s.lc.write().unwrap().initialize(
        "127.0.0.1:1".into(), ConnType::TERMINAL, None, false, None, None, None,
    );
    let id = SessionID::new_v4();
    sessions::insert_session(id, ConnType::TERMINAL, s.clone());
    s.connection_round_state.lock().unwrap().set_disconnected(0);
    let args = json!({"device_id":"127.0.0.1:1","kind":"terminal","headless":true,"force_relay":true,"timeout_ms":0});
    let result = session::connect(&RequestBudget::default(), args.as_object().unwrap()).unwrap();
    assert_eq!(result["structuredContent"]["session"], id.to_string());
    assert_eq!(s.reconnect_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(s.lc.read().unwrap().force_relay);
    assert_eq!(session::list().len(), 1);
}

#[tokio::test]
async fn cached_password_challenge_waits_for_authentication_in_reused_session() {
    if !isolated("cached_password_challenge_waits_for_authentication_in_reused_session") {
        return;
    }
    let (id, s, _rx) = tokio::task::spawn_blocking(terminal).await.unwrap();
    assert!(!challenge(&s, "fixture-password").await.password.is_empty());
    // The second handshake uses the cached password, with no preset supplied.
    assert!(!challenge(&s, "").await.password.is_empty());
    assert!(s.lc.read().unwrap().agent_has_login_challenge());
    let pending = session::info(id, &s);
    assert_eq!(pending["connected"], false);
    assert_eq!(pending["needs_password"], false);
    assert_eq!(pending["authentication"], "authenticating");
    let waiting = tokio::task::spawn_blocking(|| connect(2000));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !waiting.is_finished(),
        "connect_device returned before automatic authentication finished"
    );
    s.lc.write().unwrap().peer_info = Some(PeerInfo::default());
    let details = waiting.await.unwrap();
    assert_eq!(details["session"], id.to_string());
    assert_eq!(details["connected"], true);
    assert_eq!(details["needs_password"], false);
    assert_eq!(details["authentication"], "authenticated");
    assert_eq!(session::list().len(), 1);
}

#[tokio::test]
async fn local_password_prompt_waits_for_recent_session_or_remote_approval() {
    if !isolated("local_password_prompt_waits_for_recent_session_or_remote_approval") {
        return;
    }
    let (id, s, _rx) = tokio::task::spawn_blocking(terminal).await.unwrap();
    assert!(challenge(&s, "").await.password.is_empty());
    assert_eq!(
        session::info(id, &s)["authentication"],
        "password_or_approval"
    );
    let waiting = tokio::task::spawn_blocking(|| connect(2000));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !waiting.is_finished(),
        "A local prompt is not a rejection from the peer"
    );
    s.lc.write().unwrap().peer_info = Some(PeerInfo::default());
    assert_eq!(waiting.await.unwrap()["connected"], true);
}

#[tokio::test]
async fn explicit_authentication_errors_survive_late_mcp_tracking() {
    if !isolated("explicit_authentication_errors_survive_late_mcp_tracking") {
        return;
    }
    let (id, s, _rx) = tokio::task::spawn_blocking(terminal).await.unwrap();
    challenge(&s, "fixture-password").await;
    assert!(!states().lock().unwrap().contains_key(&id));
    assert!(s.handle_login_error(client::LOGIN_MSG_PASSWORD_WRONG));
    track(id, false).unwrap();
    let details = connect(2000);
    assert_eq!(details["connected"], false);
    assert_eq!(details["needs_password"], true);
    assert_eq!(details["authentication"], "password_required");
    let (mut client, mut server) = transport();
    client::handle_login_from_ui(
        s.lc.clone(),
        String::new(),
        String::new(),
        "replacement-fixture".into(),
        false,
        &mut client,
    )
    .await;
    assert!(server.next_timeout(1000).await.is_some());
    assert_eq!(session::info(id, &s)["needs_password"], false);
    for (error, state, password) in [
        (client::REQUIRE_2FA, "two_factor_required", false),
        (client::LOGIN_MSG_2FA_WRONG, "two_factor_required", false),
        (
            client::LOGIN_MSG_NO_PASSWORD_ACCESS,
            "waiting_remote_approval",
            false,
        ),
        (client::LOGIN_MSG_PASSWORD_EMPTY, "password_required", true),
    ] {
        assert!(s.handle_login_error(error));
        let info = session::info(id, &s);
        assert_eq!(info["authentication"], state);
        assert_eq!(info["needs_password"], password);
    }
    assert!(!s.handle_login_error("fixture login failure"));
    assert_eq!(connect(2000)["authentication"], "failed");
    reset(&s.lc);
    assert_eq!(session::info(id, &s)["authentication"], "connecting");
    s.handle_login_error(client::REQUIRE_2FA);
    let mut message = Message::new();
    message.set_auth_2fa(Auth2FA::default());
    outgoing(&s.lc, &message);
    assert_eq!(session::info(id, &s)["authentication"], "authenticating");
}

#[tokio::test]
async fn authentication_timeout_does_not_invent_a_password_requirement() {
    if !isolated("authentication_timeout_does_not_invent_a_password_requirement") {
        return;
    }
    let (id, s, _rx) = tokio::task::spawn_blocking(terminal).await.unwrap();
    challenge(&s, "fixture-password").await;
    let details = tokio::task::spawn_blocking(|| connect(100)).await.unwrap();
    assert_eq!(details["session"], id.to_string());
    assert_eq!(details["connected"], false);
    assert_eq!(details["needs_password"], false);
    assert_eq!(details["authentication"], "authenticating");
}

#[tokio::test]
async fn terminal_os_login_is_distinct_from_connection_password() {
    if !isolated("terminal_os_login_is_distinct_from_connection_password") {
        return;
    }
    let (id, s, _rx) = tokio::task::spawn_blocking(terminal).await.unwrap();
    s.lc.write().unwrap().is_terminal_admin = true;
    for (preset, state, password) in [
        ("", "os_login_and_password_required", true),
        ("fixture-password", "os_login_required", false),
    ] {
        let (mut client, _server) = transport();
        assert!(
            client::handle_hash(
                s.lc.clone(),
                preset,
                Hash {
                    salt: "fixture-salt".into(),
                    challenge: "fixture-challenge".into(),
                    ..Default::default()
                },
                &*s,
                &mut client
            )
            .await
        );
        let info = connect(2000);
        assert_eq!(info["session"], id.to_string());
        assert_eq!(info["authentication"], state);
        assert_eq!(info["needs_password"], password);
    }
}
