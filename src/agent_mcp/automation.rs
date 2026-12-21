use super::*;
use crate::{client::Data, flutter::FlutterSession};
use rustdesk_agent_mcp::automation as model;
use std::sync::atomic::{AtomicU64, Ordering};

mod evidence;
pub(super) mod windows;

struct Pending {
    id: String,
    result: Option<Result<Value, String>>,
}

struct Snapshot {
    captured: Instant,
    display: usize,
    raw: Value,
    elements: HashMap<String, Value>,
}

#[derive(Default)]
pub(super) struct State {
    pending: Mutex<Option<Pending>>,
    snapshot: Mutex<Option<Snapshot>>,
    unavailable: Mutex<Option<(Instant, String, String)>>,
    generation: AtomicU64,
    windows: windows::State,
}

impl State {
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
    pub fn reset(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.pending.lock().unwrap().take();
        self.snapshot.lock().unwrap().take();
        self.unavailable.lock().unwrap().take();
        self.windows.clear();
    }
}

struct PendingGuard<'a>(&'a State);
impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.0.pending.lock().unwrap().take();
    }
}

pub(crate) fn response(peer_id: &str, msg: &hbb_common::message_proto::Message) -> bool {
    let Some(response) = wire::decode(msg) else {
        return false;
    };
    let response = match response {
        Ok(response) => response,
        Err(e) => {
            log::warn!("MCP UIA response: {e}");
            return true;
        }
    };
    if !enabled() {
        return true;
    }
    let Some(s) = crate::flutter::sessions::get_session_by_peer_id(
        peer_id.into(),
        hbb_common::rendezvous_proto::ConnType::DEFAULT_CONN,
    ) else {
        return true;
    };
    for id in s.agent_session_ids() {
        let state = states().lock().unwrap().get(&id).cloned();
        let Some(state) = state else {
            continue;
        };
        let mut pending = state.automation.pending.lock().unwrap();
        if let Some(p) = pending.as_mut().filter(|p| response["id"] == p.id) {
            p.result = Some(
                if let Some(error) = response.get("error").and_then(Value::as_str) {
                    Err(error.into())
                } else {
                    response
                        .get("result")
                        .cloned()
                        .ok_or_else(|| "Missing UIA result".into())
                },
            );
        }
    }
    true
}

pub(super) fn check(
    id: SessionID,
    s: &FlutterSession,
    state: &State,
    generation: u64,
) -> Result<(), String> {
    let current = session::get(id)?;
    if !Arc::ptr_eq(s, &current) || state.generation.load(Ordering::SeqCst) != generation {
        return Err("Connection changed; observe the remote desktop again".into());
    }
    session::ready(s)
}

fn request(
    id: SessionID,
    s: &FlutterSession,
    state: &State,
    generation: u64,
    operation: &str,
    element: Option<&Value>,
    value: Option<&str>,
) -> Result<Value, String> {
    check(id, s, state, generation)?;
    if !s.is_default() {
        return Err("A desktop session is required".into());
    }
    if s.lc
        .read()
        .unwrap()
        .peer_info
        .as_ref()
        .map_or(true, |p| p.platform != "Windows")
    {
        return Err(UNSUPPORTED.into());
    }
    let mutation = !matches!(
        operation,
        "tree" | "taskbar_tree" | "capabilities" | "windows" | "foreground"
    );
    if mutation {
        desktop::input_allowed(s)?;
    }
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut payload = json!({"protocol":model::WIRE_VERSION,"id":request_id,"operation":operation});
    if let Some(element) = element {
        payload["element"] = element.clone();
    }
    if let Some(value) = value {
        payload["value"] = json!(value);
    }
    model::validate_request(&payload)?;
    let msg = wire::encode(&payload)?;
    *state.pending.lock().unwrap() = Some(Pending {
        id: request_id,
        result: None,
    });
    let _guard = PendingGuard(state);
    check(id, s, state, generation)?;
    session::send(s, Data::Message(msg))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        check(id, s, state, generation)?;
        if let Some(result) = state
            .pending
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|p| p.result.take())
        {
            return result;
        }
        if Instant::now() >= deadline {
            return Err(if mutation { "UIA action timed out; outcome unknown. Inspect get_ui_state before deciding whether to retry" }
                else { UNAVAILABLE }.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

const UNSUPPORTED: &str = "Remote UIA is available only on Windows";
const UNAVAILABLE: &str = "Remote UIA unavailable or timed out; the peer may need an mcp build";

fn tree(
    id: SessionID,
    s: &FlutterSession,
    state: &SessionState,
    display: usize,
    scope: &str,
) -> Value {
    state.automation.snapshot.lock().unwrap().take();
    if let Some((time, error, _)) = state
        .automation
        .unavailable
        .lock()
        .unwrap()
        .as_ref()
        .filter(|(_, _, cached_scope)| cached_scope == scope)
    {
        if time.elapsed() < Duration::from_secs(30) {
            return json!({"available":false,"error":error,"retry_after_ms":30000-time.elapsed().as_millis().min(30000)});
        }
    }
    let result = (|| {
        let mut raw = request(
            id,
            s,
            &state.automation,
            state.automation.generation.load(Ordering::SeqCst),
            if scope == "taskbar" {
                "taskbar_tree"
            } else {
                "tree"
            },
            None,
            None,
        )?;
        let elements = raw
            .get("elements")
            .and_then(Value::as_array)
            .ok_or("Invalid remote UIA tree")?;
        if elements.len() > model::MAX_NODES {
            return Err("Remote UIA tree exceeds node limit".into());
        }
        let lc = s.lc.read().unwrap();
        let d = lc
            .peer_info
            .as_ref()
            .and_then(|p| p.displays.get(display))
            .ok_or("Unknown display")?;
        model::on_display(&mut raw, (d.x, d.y), (d.width, d.height));
        drop(lc);
        let mut public = raw.clone();
        let mut elements = HashMap::new();
        let mut ids = HashMap::new();
        for e in raw["elements"].as_array().ok_or("Missing UIA elements")? {
            let id = e["element_id"].as_str().ok_or("Missing UIA element ID")?;
            let token = uuid::Uuid::new_v4().to_string();
            ids.insert(id.to_owned(), token.clone());
            elements.insert(token, e.clone());
        }
        for e in public["elements"]
            .as_array_mut()
            .ok_or("Missing UIA elements")?
        {
            e["element_id"] = json!(e["element_id"].as_str().and_then(|id| ids.get(id)));
            e["parent_id"] = json!(e["parent_id"].as_str().and_then(|id| ids.get(id)));
        }
        public["display"] = json!(display);
        public["coordinate_space"] = json!("display_relative_original_pixels");
        *state.automation.snapshot.lock().unwrap() = Some(Snapshot {
            captured: Instant::now(),
            display,
            raw,
            elements,
        });
        Ok::<_, String>(public)
    })();
    match result {
        Ok(tree) => {
            state.automation.unavailable.lock().unwrap().take();
            tree
        }
        Err(error) => {
            // Transient provider and window errors do not imply missing peer support.
            if matches!(error.as_str(), UNSUPPORTED | UNAVAILABLE) {
                *state.automation.unavailable.lock().unwrap() =
                    Some((Instant::now(), error.clone(), scope.into()));
            }
            json!({"available":false,"error":error})
        }
    }
}

pub(super) fn fresh_shot(
    id: SessionID,
    s: &FlutterSession,
    state: &SessionState,
    display: usize,
    timeout: i64,
) -> ToolResult {
    let after = state
        .frame
        .lock()
        .unwrap()
        .as_ref()
        .map(|f| f.sequence)
        .unwrap_or(0);
    s.refresh_video(display as i32);
    desktop::screenshot(
        id,
        s,
        state,
        json!({"display":display,"after_frame":after,"max_width":32768,"timeout_ms":timeout})
            .as_object()
            .ok_or("Invalid screenshot arguments")?,
    )
}

fn with_image(data: Value, shot: &Value) -> Value {
    let mut result = success(data);
    if let (Some(out), Some(items)) = (result["content"].as_array_mut(), shot["content"].as_array())
    {
        out.extend(items.iter().filter(|v| v["type"] == "image").cloned());
    }
    result
}

fn raw_target(state: &State, id: &str, display: usize) -> Result<(Value, Value), String> {
    let snapshot = state.snapshot.lock().unwrap();
    let snapshot = snapshot
        .as_ref()
        .filter(|s| s.display == display && s.captured.elapsed() < Duration::from_secs(30))
        .ok_or("UIA snapshot expired; call get_ui_tree or find_ui_element again")?;
    let element = snapshot
        .elements
        .get(id)
        .ok_or("Unknown element_id in this session's latest snapshot")?;
    Ok((element.clone(), snapshot.raw.clone()))
}

fn pattern(element: &Value, requested: &str) -> Result<&'static str, String> {
    let has = |name: &str| {
        element["patterns"]
            .as_array()
            .is_some_and(|p| p.iter().any(|v| v == name))
    };
    if element["enabled"] != true || element["offscreen"] == true || element["password"] == true {
        return Err("UIA target is disabled, offscreen, or a password control".into());
    }
    match requested {
        "auto" if has("Invoke") => Ok("invoke"),
        "auto" if has("Toggle") => Ok("toggle"),
        "invoke" if has("Invoke") => Ok("invoke"),
        "toggle" if has("Toggle") => Ok("toggle"),
        "set_value" if has("Value") => Ok("set_value"),
        _ => Err("Requested UIA pattern is unavailable".into()),
    }
}

fn present_tree(mut tree: Value, args: &Map<String, Value>) -> Value {
    let Some(elements) = tree.get_mut("elements").and_then(Value::as_array_mut) else {
        return tree;
    };
    if flag(args, "interactive_only") {
        elements.retain(|e| {
            !matches!(
                e["control_type"].as_str(),
                Some("Pane" | "Group" | "Separator")
            ) || e["name"].as_str().is_some_and(|s| !s.is_empty())
                || e["focused"] == true
                || e["password"] == true
                || e["patterns"]
                    .as_array()
                    .is_some_and(|patterns| !patterns.is_empty())
        });
    }
    if args.get("format").and_then(Value::as_str) == Some("compact_text") {
        let mut text = String::new();
        for e in elements {
            let b = &e["bounds"];
            if !text.is_empty() {
                text.push('\n');
            }
            let row = json!([
                e["element_id"],
                e["depth"],
                e["control_type"],
                e["name"],
                e["automation_id"],
                [b["x"], b["y"], b["width"], b["height"]],
                e["patterns"],
                e["enabled"],
                e["focused"],
                e["password"],
                e["value"],
                e["toggle_state"]
            ]);
            text.push_str(&row.to_string());
        }
        if let Some(object) = tree.as_object_mut() {
            object.remove("elements");
        }
        tree["columns"] = json!([
            "element_id",
            "depth",
            "control_type",
            "name",
            "automation_id",
            "bounds_xywh",
            "patterns",
            "enabled",
            "focused",
            "password",
            "value",
            "toggle_state"
        ]);
        tree["text"] = Value::String(text);
    }
    tree
}

fn evidence(args: &Map<String, Value>, key: &str) -> bool {
    args.get(key).and_then(Value::as_str) != Some("none")
}

fn verify(
    id: SessionID,
    s: &FlutterSession,
    state: &SessionState,
    display: usize,
    args: &Map<String, Value>,
    baseline: (u64, Option<&Value>, &Value),
    action: Result<Value, String>,
) -> Value {
    let (generation, before, bounds) = baseline;
    let (action, error) = match action {
        Ok(result) => (result, None),
        Err(error) => (Value::Null, Some(error)),
    };
    let screenshot = evidence(args, "return_screenshot");
    let include_uia = evidence(args, "return_uia");
    if screenshot || include_uia {
        std::thread::sleep(Duration::from_millis(number(args, "settle_ms", 0) as u64));
    }
    if let Err(reason) = check(id, s, &state.automation, generation) {
        let mut result = success(json!({"action":action,"action_error":error,
            "verification":{"error":reason,"uia_changed":null,"new_frame":false,"task_success":null},
            "guidance":"Connection changed; do not automatically retry the action"}));
        result["isError"] = json!(true);
        return result;
    }
    // Snapshot and UIA are independent observations; neither is proof of task completion.
    let shot = screenshot.then(|| {
        if args.get("return_screenshot").and_then(Value::as_str) == Some("crop") {
            return evidence::crop(id, s, state, display, bounds, args);
        }
        fresh_shot(
            id,
            s,
            state,
            display,
            number(args, "timeout_ms", 3000).min(3000),
        )
    });
    let scope = before
        .and_then(|v| v["scope"].as_str())
        .unwrap_or("foreground_window");
    let mut uia = if include_uia {
        tree(id, s, state, display, scope)
    } else {
        state.automation.snapshot.lock().unwrap().take();
        Value::Null
    };
    let after = state.automation.snapshot.lock().unwrap();
    let changed = before
        .zip(after.as_ref())
        .map(|(before, after)| before != &after.raw);
    if args.get("return_uia").and_then(Value::as_str) == Some("diff") {
        if let Some((old, current)) = before.zip(after.as_ref()) {
            uia = evidence::diff(old, &current.raw, uia);
        }
    }
    drop(after);
    let mut data = json!({"action":action,"action_error":error,"uia":uia,
        "verification":{"uia_changed":changed,"new_frame":matches!(shot, Some(Ok(_))),"task_success":null},
        "guidance":"Inspect UIA changes and the screenshot; do not retry uncertain actions automatically"});
    let mut result = match shot {
        None => success(data),
        Some(Ok(shot)) => {
            data["screen"] = shot["structuredContent"].clone();
            with_image(data, &shot)
        }
        Some(Err(error)) => {
            data["verification"]["screenshot_error"] = json!(error);
            success(data)
        }
    };
    if error.is_some() {
        result["isError"] = json!(true);
    }
    result
}

pub(super) fn call(
    id: SessionID,
    s: &FlutterSession,
    state: &SessionState,
    name: &str,
    args: &Map<String, Value>,
) -> ToolResult {
    session::ready(s)?;
    if !s.is_default() {
        return Err("A desktop session is required".into());
    }
    let generation = state.automation.generation.load(Ordering::SeqCst);
    let display = desktop::display(s, state, args);
    let timeout = number(args, "timeout_ms", 3000);
    if matches!(
        name,
        "list_windows" | "get_foreground_window" | "focus_window"
    ) {
        return windows::call(id, s, state, name, args);
    }
    let scope = args
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("foreground_window");
    if name == "run_ui_steps" {
        desktop::input_allowed(s)?;
        let mut batch = json!({"steps":args.get("steps")});
        if let Some(token) = args.get("expected_window").and_then(Value::as_str) {
            batch["window"] = state.automation.windows.resolve(token)?;
        }
        model::steps::validate(&batch)?;
        state.automation.snapshot.lock().unwrap().take();
        let reply = request(
            id,
            s,
            &state.automation,
            generation,
            "run_ui_steps",
            Some(&batch),
            None,
        )?;
        let failed = reply.get("failed_index").is_some();
        let mut result = success(reply);
        if failed {
            result["isError"] = json!(true);
        }
        super::actions::attach_evidence(id, s, state, args, generation, &mut result);
        return Ok(result);
    }
    if matches!(name, "invoke_ui_element" | "set_ui_value") {
        desktop::input_allowed(s)?;
        let (element, before) =
            raw_target(&state.automation, string(args, "element_id")?, display)?;
        let requested = if name == "set_ui_value" {
            "set_value"
        } else {
            args.get("action").and_then(Value::as_str).unwrap_or("auto")
        };
        let operation = pattern(&element, requested)?;
        check(id, s, &state.automation, generation)?;
        let action = request(
            id,
            s,
            &state.automation,
            generation,
            operation,
            Some(&element),
            args.get("value").and_then(Value::as_str),
        );
        return Ok(verify(
            id,
            s,
            state,
            display,
            args,
            (generation, Some(&before), &element["bounds"]),
            action,
        ));
    }
    let uia = if name == "get_ui_state" && args.get("include_uia") == Some(&Value::Bool(false)) {
        json!({"available":false,"skipped":true})
    } else {
        tree(id, s, state, display, scope)
    };
    check(id, s, &state.automation, generation)?;
    if name == "get_ui_tree" {
        return Ok(success(present_tree(uia, args)));
    }
    let matches = uia["elements"]
        .as_array()
        .map(|elements| model::find(elements, args))
        .unwrap_or_default();
    if name != "click_text" {
        let shot = fresh_shot(id, s, state, display, timeout)?;
        check(id, s, &state.automation, generation)?;
        if name == "get_ui_state" {
            return Ok(with_image(
                json!({"screen":shot["structuredContent"],"uia":uia}),
                &shot,
            ));
        }
        return Ok(with_image(
            json!({"found":!matches.is_empty(),"source":"uia","matches":matches,
            "screen":shot["structuredContent"],"uia":uia,
            "next_step":if matches.is_empty(){"Use the screenshot with a vision model"}else{"Choose an unambiguous target"}}),
            &shot,
        ));
    }
    desktop::input_allowed(s)?;
    let selected = match model::choose(&matches, args.get("match_index").and_then(Value::as_u64)) {
        Ok(selected) => selected,
        Err(error) => {
            let mut data = json!({"found":!matches.is_empty(),"matches":matches,"error":error});
            if evidence(args, "return_uia") {
                data["uia"] = uia;
            }
            let mut result =
                if args.get("return_screenshot").and_then(Value::as_str) == Some("crop") {
                    data["screenshot_error"] = json!("No unambiguous target for crop");
                    success(data)
                } else if evidence(args, "return_screenshot") {
                    let shot = fresh_shot(id, s, state, display, timeout)?;
                    check(id, s, &state.automation, generation)?;
                    data["screen"] = shot["structuredContent"].clone();
                    with_image(data, &shot)
                } else {
                    success(data)
                };
            result["isError"] = json!(true);
            return Ok(result);
        }
    };
    let before = state
        .automation
        .snapshot
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.raw.clone());
    let mut bounds = selected["bounds"].clone();
    let action = if selected["patterns"]
        .as_array()
        .is_some_and(|patterns| patterns.iter().any(|p| p == "Invoke" || p == "Toggle"))
    {
        let (element, _) = raw_target(
            &state.automation,
            selected["element_id"]
                .as_str()
                .ok_or("Missing element ID")?,
            display,
        )?;
        let operation = pattern(&element, "auto")?;
        request(
            id,
            s,
            &state.automation,
            generation,
            operation,
            Some(&element),
            None,
        )
    } else {
        // Re-observe before coordinate input because UIA rectangles may move.
        fresh_shot(id, s, state, display, timeout.min(3000))?;
        let raw_id = raw_target(
            &state.automation,
            selected["element_id"]
                .as_str()
                .ok_or("Missing element ID")?,
            display,
        )?
        .0["element_id"]
            .clone();
        let current = tree(id, s, state, display, scope);
        let found = current["elements"]
            .as_array()
            .map(|elements| model::find(elements, args))
            .unwrap_or_default();
        let selected = model::choose(&found, args.get("match_index").and_then(Value::as_u64))?;
        let element = raw_target(
            &state.automation,
            selected["element_id"]
                .as_str()
                .ok_or("Missing element ID")?,
            display,
        )?
        .0;
        if element["element_id"] != raw_id
            || element["enabled"] != true
            || element["offscreen"] == true
            || element["password"] == true
        {
            return Err("UIA target changed; find it again".into());
        }
        let current = selected.clone();
        bounds = current["bounds"].clone();
        let b = &bounds;
        let x = b["x"].as_f64().ok_or("Invalid target bounds")?
            + b["width"].as_f64().ok_or("Invalid target bounds")? / 2.0;
        let y = b["y"].as_f64().ok_or("Invalid target bounds")?
            + b["height"].as_f64().ok_or("Invalid target bounds")? / 2.0;
        check(id, s, &state.automation, generation)?;
        desktop::input(s, state, "mouse_click", json!({"display":display,"x":x.floor() as i64,"y":y.floor() as i64,"button":"left","clicks":1}).as_object().ok_or("Invalid click")?)
    };
    Ok(verify(
        id,
        s,
        state,
        display,
        args,
        (generation, before.as_ref(), &bounds),
        action,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_tree_preserves_visible_metadata_and_escapes_labels() {
        let tree = json!({"truncated":true,"elements":[
            {"control_type":"Pane","name":"","patterns":[]},
            {"control_type":"Group","name":"","focused":true},
            {"control_type":"Button","element_id":"token","name":"Click\nMe","patterns":["Invoke"]}]});
        assert_eq!(present_tree(tree.clone(), &Map::new()), tree);
        let args = json!({"format":"compact_text","interactive_only":true});
        let compact = present_tree(tree, args.as_object().unwrap());
        assert_eq!(compact["truncated"], true);
        assert!(compact.get("elements").is_none());
        let rows = compact["text"]
            .as_str()
            .unwrap()
            .lines()
            .map(|row| serde_json::from_str::<Value>(row).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][8], true);
        assert_eq!(rows[1][0], "token");
        assert_eq!(rows[1][3], "Click\nMe");
        let error = json!({"available":false,"error":"busy"});
        assert_eq!(
            present_tree(error.clone(), args.as_object().unwrap()),
            error
        );
    }

    #[test]
    fn snapshot_ids_are_session_display_and_generation_scoped() {
        let state = State::default();
        *state.snapshot.lock().unwrap() = Some(Snapshot {
            captured: Instant::now(),
            display: 1,
            raw: json!({"elements":[]}),
            elements: HashMap::from([("token".into(), json!({"element_id":"runtime"}))]),
        });
        assert!(raw_target(&state, "token", 1).is_ok());
        assert!(raw_target(&state, "token", 0).is_err());
        assert!(raw_target(&state, "another-session-token", 1).is_err());
        state.snapshot.lock().unwrap().as_mut().unwrap().captured =
            Instant::now() - Duration::from_secs(31);
        assert!(raw_target(&state, "token", 1).is_err());
        *state.pending.lock().unwrap() = Some(Pending {
            id: "old".into(),
            result: None,
        });
        state.reset();
        assert!(state.pending.lock().unwrap().is_none());
        assert!(state.snapshot.lock().unwrap().is_none());
        assert_eq!(state.generation.load(Ordering::SeqCst), 1);
    }
    #[test]
    fn selects_patterns_and_rejects_unsafe_targets() {
        let mut element = json!({"enabled":true,"offscreen":false,"password":false,"patterns":["Invoke","Toggle","Value"]});
        assert_eq!(pattern(&element, "auto").unwrap(), "invoke");
        assert_eq!(pattern(&element, "toggle").unwrap(), "toggle");
        assert_eq!(pattern(&element, "set_value").unwrap(), "set_value");
        element["patterns"] = json!(["Toggle"]);
        assert_eq!(pattern(&element, "auto").unwrap(), "toggle");
        assert!(pattern(&element, "invoke").is_err());
        for key in ["offscreen", "password"] {
            element[key] = json!(true);
            assert!(pattern(&element, "auto").is_err());
            element[key] = json!(false);
        }
        element["enabled"] = json!(false);
        assert!(pattern(&element, "auto").is_err());
    }
}
