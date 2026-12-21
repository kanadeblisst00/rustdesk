use super::*;
use crate::flutter::FlutterSession;

pub(super) fn call(
    id: SessionID,
    s: &FlutterSession,
    state: &SessionState,
    args: &Map<String, Value>,
) -> ToolResult {
    if !s.is_default() {
        return Err("A desktop session is required".into());
    }
    let prepared = rustdesk_agent_mcp::actions::prepare(&id.to_string(), args)?;
    let generation = state.automation.generation();
    let deadline = Instant::now() + Duration::from_secs(35);
    let check = || -> Result<(), String> {
        writable()?;
        automation::check(id, s, &state.automation, generation)?;
        if Instant::now() >= deadline {
            return Err("Batch time budget exhausted; remaining actions were not queued".into());
        }
        Ok(())
    };
    let mut completed = Vec::new();
    let mut failure = None;
    for (index, action) in prepared.iter().enumerate() {
        let started = Instant::now();
        let result = (|| {
            check()?;
            let foreground = args
                .get("expected_window")
                .and_then(Value::as_str)
                .map(|token| automation::windows::assert_foreground(id, s, state, token))
                .transpose()?;
            check()?;
            let result = if action.name == "clipboard_set" {
                session::call(id, s, state, &action.name, &action.arguments)?
            } else {
                desktop::input(s, state, &action.name, &action.arguments)?
            };
            completed.push(json!({"index":index,"name":action.name,"status":"queued",
                "result":result["structuredContent"],"observed_foreground":foreground,
                "queue_elapsed_ms":started.elapsed().as_millis()}));
            let delay_end = Instant::now() + Duration::from_millis(action.delay_ms);
            while Instant::now() < delay_end {
                check()?;
                std::thread::sleep(
                    delay_end
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(20)),
                );
            }
            Ok::<_, String>(())
        })();
        if let Err(error) = result {
            failure = Some((index, error));
            break;
        }
    }
    let mut result = success(
        json!({"queued_actions":completed.len(),"completed":completed,
        "delivery":"queued_to_rustdesk_transport","task_success":null}),
    );
    if let Some((index, error)) = failure {
        result["isError"] = json!(true);
        result["structuredContent"]["failed_index"] = json!(index);
        result["structuredContent"]["error"] = json!(error);
    }
    attach_evidence(id, s, state, args, generation, &mut result);
    Ok(result)
}

pub(super) fn attach_evidence(
    id: SessionID,
    s: &FlutterSession,
    state: &SessionState,
    args: &Map<String, Value>,
    generation: u64,
    result: &mut Value,
) {
    if flag(args, "screenshot_after") {
        std::thread::sleep(Duration::from_millis(number(args, "settle_ms", 200) as u64));
        let shot = automation::check(id, s, &state.automation, generation).and_then(|_| {
            automation::fresh_shot(
                id,
                s,
                state,
                desktop::display(s, state, args),
                number(args, "timeout_ms", 3000).min(3000),
            )
        });
        match shot {
            Ok(shot) => {
                result["structuredContent"]["screen"] = shot["structuredContent"].clone();
                if let (Some(out), Some(items)) =
                    (result["content"].as_array_mut(), shot["content"].as_array())
                {
                    out.extend(items.iter().filter(|item| item["type"] == "image").cloned());
                }
            }
            Err(error) => result["structuredContent"]["screenshot_error"] = json!(error),
        }
    }
    // Keep the text representation consistent with structuredContent, including partial failures.
    result["content"][0]["text"] = json!(result["structuredContent"].to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Data;
    use hbb_common::{config, message_proto::*, rendezvous_proto::ConnType};

    #[test]
    fn window_aware_batches_preserve_input_order_and_stop_on_error() {
        if std::env::var_os("RUSTDESK_MCP_ACTIONS_TEST_CHILD").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "agent_mcp::actions::tests::window_aware_batches_preserve_input_order_and_stop_on_error", "--test-threads=1"])
                .env("RUSTDESK_MCP_ACTIONS_TEST_CHILD", "1").output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        *config::APP_NAME.write().unwrap() = format!("RustDeskActionsTest-{}", SessionID::new_v4());
        config::OVERWRITE_LOCAL_SETTINGS.write().unwrap().extend([
            ("enable-agent-mcp".into(), "Y".into()),
            ("agent-mcp-read-only".into(), "N".into()),
            ("agent-mcp-devices".into(), String::new()),
        ]);
        let id = SessionID::new_v4();
        let s = FlutterSession::default();
        *s.server_keyboard_enabled.write().unwrap() = true;
        *s.server_clipboard_enabled.write().unwrap() = true;
        {
            let mut lc = s.lc.write().unwrap();
            lc.get_config().info.platform = "Windows".into();
            lc.peer_info = Some(PeerInfo {
                platform: "Windows".into(),
                displays: vec![DisplayInfo {
                    width: 2000,
                    height: 8,
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        *s.sender.write().unwrap() = Some(tx.clone());
        crate::flutter::sessions::insert_session(id, ConnType::DEFAULT_CONN, s.clone());
        let state = track(id, false).unwrap();
        *state.requested_display.lock().unwrap() = Some(0);
        *state.frame.lock().unwrap() = Some(desktop::Frame {
            display: 0,
            width: 2000,
            height: 8,
            rgba: Arc::new(vec![255; 2000 * 8 * 4]),
            sequence: 1,
            captured: Instant::now(),
        });

        let window = json!({"handle":"1","process_id":"2","process_started":"3","class_name":"Chat","title":"Chat","process_name":"TestChat"});
        let active = Arc::new(Mutex::new(window.clone()));
        let (observed_tx, observed_rx) = std::sync::mpsc::channel();
        let worker_active = active.clone();
        let worker_state = state.clone();
        let ui_tree = Arc::new(Mutex::new(
            json!({"available":true,"scope":"foreground_window","elements":[]}),
        ));
        let worker_tree = ui_tree.clone();
        let (uia_tx, uia_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            while let Some(data) = rx.blocking_recv() {
                match data {
                    Data::Message(message) => {
                        if let Some(request) = wire::decode(&message) {
                            let request = request.unwrap();
                            let result = match request["operation"].as_str().unwrap() {
                                "windows" => json!({"windows":[window,
                                    {"class_name":"PseudoConsoleWindow","title":"hidden"},
                                    {"title":"","bounds":{"width":22,"height":22}},
                                    {"title":"","bounds":{"width":400,"height":4}},
                                    {"title":"badge","bounds":{"width":22,"height":22}},
                                    {"bounds":{"width":1,"height":1}},
                                    {"minimized":true,"bounds":{"width":0,"height":0}}],"truncated":false}),
                                "foreground" => {
                                    json!({"active_window":worker_active.lock().unwrap().clone()})
                                }
                                "focus_window" => json!({"focused":true,"active_window":window}),
                                "tree" => worker_tree.lock().unwrap().clone(),
                                "run_ui_steps" => {
                                    uia_tx.send(request.clone()).unwrap();
                                    json!({"completed":[{"index":0,"matched":true}],"failed_index":1,"error":"disabled"})
                                }
                                "invoke" | "toggle" | "set_value" => {
                                    uia_tx.send(request.clone()).unwrap();
                                    json!({"acknowledged":true})
                                }
                                _ => panic!("Unexpected request"),
                            };
                            let reply = wire::encode(&json!({"protocol":rustdesk_agent_mcp::automation::WIRE_VERSION,"id":request["id"],"error":result.get("error").filter(|_|request["operation"]=="tree"),"result":result})).unwrap();
                            assert!(automation::response("", &reply));
                        } else if message.misc().refresh_video() {
                            let mut frame = worker_state.frame.lock().unwrap();
                            frame.as_mut().unwrap().sequence += 1;
                            frame.as_mut().unwrap().captured = Instant::now();
                        } else {
                            observed_tx.send(message).unwrap();
                        }
                    }
                    Data::Close => break,
                    _ => panic!("Unexpected transport data"),
                }
            }
        });
        let found = automation::call(
            id,
            &s,
            &state,
            "list_windows",
            json!({"process_name":"testchat"}).as_object().unwrap(),
        )
        .unwrap();
        for (args, count) in [(json!({}), 3), (json!({"include_auxiliary":true}), 7)] {
            let listed =
                automation::call(id, &s, &state, "list_windows", args.as_object().unwrap())
                    .unwrap();
            let windows = listed["structuredContent"]["windows"].as_array().unwrap();
            assert_eq!(windows.len(), count);
            assert_eq!(windows[1]["focusable"], false);
        }
        let token = found["structuredContent"]["windows"][0]["window_id"]
            .as_str()
            .unwrap();
        let focused = automation::call(
            id,
            &s,
            &state,
            "focus_window",
            json!({"window_id":token}).as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(focused["structuredContent"]["focused"], true);
        let batch = json!({"session":id.to_string(),"expected_window":token,"actions":[
            {"name":"clipboard_set","arguments":{"text":"hello 中文"},"delay_ms":30},
            {"name":"keyboard_hotkey","arguments":{"keys":["Ctrl","v"]}},
        ]});
        let start = Instant::now();
        let result = call(id, &s, &state, batch.as_object().unwrap()).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(30));
        assert_eq!(result["structuredContent"]["queued_actions"], 2);
        assert_eq!(
            result["structuredContent"]["completed"][1]["observed_foreground"]["title"],
            "Chat"
        );
        assert!(result["structuredContent"]["task_success"].is_null());
        assert_eq!(
            observed_rx
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .clipboard()
                .content
                .as_ref(),
            "hello 中文".as_bytes()
        );
        for down in [true, true, false, false] {
            assert_eq!(
                observed_rx
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap()
                    .key_event()
                    .down,
                down
            );
        }
        active.lock().unwrap()["process_started"] = json!("4");
        let stopped = call(id, &s, &state, batch.as_object().unwrap()).unwrap();
        assert_eq!(stopped["isError"], true);
        assert_eq!(stopped["structuredContent"]["queued_actions"], 0);
        assert!(observed_rx.try_recv().is_err());

        let partial = json!({"session":id.to_string(),"screenshot_after":true,"actions":[
            {"name":"keyboard_hotkey","arguments":{"keys":["Win"]}},
            {"name":"keyboard_hotkey","arguments":{"keys":["unknown-key"]}},
            {"name":"keyboard_input","arguments":{"text":"must not type"}}
        ]});
        let result = call(id, &s, &state, partial.as_object().unwrap()).unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["queued_actions"], 1);
        assert_eq!(result["structuredContent"]["failed_index"], 1);
        assert_eq!(result["structuredContent"]["screen"]["frame_id"], 2);
        assert!(result["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["type"] == "image"));
        assert_eq!(
            observed_rx
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .key_event()
                .control_key(),
            ControlKey::Meta
        );
        assert!(observed_rx.try_recv().is_err());

        for alias in ["Meta", "Win", "LWin", "Super", "Cmd"] {
            desktop::input(
                &s,
                &state,
                "keyboard_hotkey",
                json!({"keys":[alias]}).as_object().unwrap(),
            )
            .unwrap();
            assert_eq!(
                observed_rx
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap()
                    .key_event()
                    .control_key(),
                ControlKey::Meta
            );
        }

        let raw = desktop::input(
            &s,
            &state,
            "keyboard_input",
            json!({"text":"中\n文"}).as_object().unwrap(),
        )
        .unwrap();
        assert!(raw["structuredContent"]["warning"].is_string());
        assert_eq!(
            observed_rx
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .key_event()
                .seq(),
            "中\n文"
        );
        let multiline = json!({"text":"中文\r\n\n结尾\n","newline_mode":"enter"});
        desktop::input(&s, &state, "keyboard_input", multiline.as_object().unwrap()).unwrap();
        for expected in ["中文", "", "", "结尾", ""] {
            let event = observed_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let key = event.key_event();
            if expected.is_empty() {
                assert_eq!(key.control_key(), ControlKey::Return);
            } else {
                assert_eq!(key.seq(), expected);
            }
        }
        let fresh = desktop::screenshot(
            id,
            &s,
            &state,
            json!({"request_fresh_frame":true}).as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(fresh["structuredContent"]["frame_id"], 3);
        let shot = desktop::screenshot(id, &s, &state, &Map::new()).unwrap();
        assert_eq!(shot["structuredContent"]["width"], 2000);
        assert_eq!(shot["structuredContent"]["scale_x"], 1.0);
        let shot = desktop::screenshot(
            id,
            &s,
            &state,
            json!({"region":{"x":100,"y":2,"width":128,"height":4},"max_width":64})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            shot["structuredContent"]["image_to_display"],
            json!({"offset_x":100,"offset_y":2,"scale_x":2.0,"scale_y":2.0})
        );
        let state_result =
            automation::call(id, &s, &state, "get_foreground_window", &Map::new()).unwrap();
        assert_eq!(
            state_result["structuredContent"]["active_window"]["process_started"],
            "4"
        );
        let observation = automation::call(
            id,
            &s,
            &state,
            "get_ui_state",
            json!({"include_uia":false}).as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(observation["structuredContent"]["uia"]["skipped"], true);
        assert!(observation["structuredContent"].get("ocr").is_none());
        let backend = DesktopBackend {
            address: "127.0.0.1:59940".parse().unwrap(),
        };
        let frame = state.frame.lock().unwrap().as_ref().unwrap().sequence;
        let drag = json!({"session":id.to_string(),"x":2,"y":1,"to_x":10,"to_y":5,
            "duration_ms":50,"screenshot_after":true,"settle_ms":0});
        let dragged = backend
            .call("mouse_drag", drag.as_object().unwrap())
            .unwrap();
        assert_eq!(dragged["structuredContent"]["queued"], true);
        assert_eq!(
            dragged["structuredContent"]["screen"]["frame_id"],
            frame + 1
        );
        assert_eq!(observed_rx.try_iter().last().unwrap().mouse_event().x, 10);
        let session = json!({"session":id.to_string()});
        assert!(backend
            .call("clipboard_get", session.as_object().unwrap())
            .is_err());
        *state.clipboard.lock().unwrap() = Some((Instant::now(), "received".into()));
        let clipboard = backend
            .call("clipboard_get", session.as_object().unwrap())
            .unwrap();
        assert_eq!(clipboard["structuredContent"]["text"], "received");
        assert_eq!(clipboard["structuredContent"]["source"], "last_received");
        assert!(clipboard["structuredContent"]["received_age_ms"].is_number());
        let capabilities = backend.call("get_capabilities", &Map::new()).unwrap();
        assert!(capabilities["structuredContent"].get("ocr").is_none());
        assert!(capabilities["structuredContent"]
            .get("ocr_details")
            .is_none());

        let query = json!({"text":"Save"});
        for name in ["find_ui_element", "find_element", "click_text"] {
            let missing =
                automation::call(id, &s, &state, name, query.as_object().unwrap()).unwrap();
            assert_eq!(missing["structuredContent"]["found"], false);
            assert!(missing["structuredContent"].get("ocr").is_none());
            assert!(missing["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["type"] == "image"));
            assert_eq!(missing["isError"] == true, name == "click_text");
            assert!(observed_rx.try_recv().is_err());
            assert!(uia_rx.try_recv().is_err());
        }
        ui_tree.lock().unwrap()["error"] = json!("UIA_TREE_UNAVAILABLE: window changed");
        let busy = automation::call(id, &s, &state, "get_ui_tree", &Map::new()).unwrap();
        assert_eq!(busy["structuredContent"]["available"], false);
        ui_tree
            .lock()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("error");
        let button = json!({"element_id":"button","name":"Save","automation_id":"save",
            "control_type":"Button","enabled":true,"offscreen":false,"password":false,
            "bounds":{"x":10,"y":0,"width":20,"height":8},"patterns":["Invoke"]});
        ui_tree.lock().unwrap()["elements"] = json!([button]);
        let compact = automation::call(
            id,
            &s,
            &state,
            "get_ui_tree",
            json!({"format":"compact_text"}).as_object().unwrap(),
        )
        .unwrap();
        let row: Value =
            serde_json::from_str(compact["structuredContent"]["text"].as_str().unwrap()).unwrap();
        let lean = json!({"element_id":row[0],"return_uia":"none","return_screenshot":"none"});
        let frame = state.frame.lock().unwrap().as_ref().unwrap().sequence;
        let invoked = automation::call(
            id,
            &s,
            &state,
            "invoke_ui_element",
            lean.as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(
            uia_rx.recv_timeout(Duration::from_secs(1)).unwrap()["operation"],
            "invoke"
        );
        assert_eq!(
            invoked["structuredContent"]["verification"]["new_frame"],
            false
        );
        assert!(invoked["structuredContent"]["uia"].is_null());
        assert!(invoked["structuredContent"].get("screen").is_none());
        assert_eq!(
            state.frame.lock().unwrap().as_ref().unwrap().sequence,
            frame
        );
        assert!(automation::call(
            id,
            &s,
            &state,
            "invoke_ui_element",
            lean.as_object().unwrap()
        )
        .is_err());
        let found = automation::call(
            id,
            &s,
            &state,
            "find_ui_element",
            query.as_object().unwrap(),
        )
        .unwrap();
        assert_eq!(found["structuredContent"]["source"], "uia");
        assert_eq!(found["structuredContent"]["matches"][0]["name"], "Save");
        let clicked =
            automation::call(id, &s, &state, "click_text", query.as_object().unwrap()).unwrap();
        assert_eq!(clicked["structuredContent"]["action"]["acknowledged"], true);
        assert_eq!(
            clicked["structuredContent"]["verification"]["new_frame"],
            true
        );
        assert_eq!(clicked["structuredContent"]["uia"]["available"], true);
        assert_eq!(
            state.frame.lock().unwrap().as_ref().unwrap().sequence,
            frame + 2
        );
        assert_eq!(
            uia_rx.recv_timeout(Duration::from_secs(1)).unwrap()["operation"],
            "invoke"
        );
        assert!(observed_rx.try_recv().is_err());

        let cropped =
            json!({"text":"Save","return_uia":"diff","return_screenshot":"crop","crop_padding":2});
        let after =
            automation::call(id, &s, &state, "click_text", cropped.as_object().unwrap()).unwrap();
        assert_eq!(after["structuredContent"]["uia"]["unchanged_count"], 1);
        assert_eq!(after["structuredContent"]["screen"]["origin_x"], 8);
        assert_eq!(after["structuredContent"]["screen"]["width"], 24);
        assert_eq!(
            uia_rx.recv_timeout(Duration::from_secs(1)).unwrap()["operation"],
            "invoke"
        );
        let steps = json!({"session":id.to_string(),"steps":[{"name":"find_ui_element","text":"Save"},{"name":"click_text","text":"Save"}]});
        let result = backend
            .call("run_ui_steps", steps.as_object().unwrap())
            .unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["failed_index"], 1);
        let request = uia_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(request["element"]["steps"], steps["steps"]);
        assert!(uia_rx.try_recv().is_err());
        ui_tree.lock().unwrap()["elements"][0]["patterns"] = json!([]);
        let clicked =
            automation::call(id, &s, &state, "click_text", query.as_object().unwrap()).unwrap();
        assert_ne!(clicked["isError"], true);
        for _ in 0..2 {
            let message = observed_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert_eq!(message.mouse_event().x, 20);
            assert_eq!(message.mouse_event().y, 4);
        }
        assert!(uia_rx.try_recv().is_err());

        s.lc.write().unwrap().peer_info.as_mut().unwrap().platform = "Linux".into();
        let unavailable = automation::call(id, &s, &state, "get_ui_state", &Map::new()).unwrap();
        assert_eq!(unavailable["structuredContent"]["uia"]["available"], false);
        assert!(unavailable["structuredContent"].get("ocr").is_none());
        assert!(unavailable["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["type"] == "image"));
        tx.send(Data::Close).unwrap();
        worker.join().unwrap();
        crate::flutter::sessions::remove_session_by_session_id(&id);
    }
}
