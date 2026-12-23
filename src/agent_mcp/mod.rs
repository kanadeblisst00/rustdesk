mod actions;
mod files;
pub(crate) mod auth;
mod connection_queue;
mod readiness;
mod lifecycle;
pub(crate) mod daemon;
mod desktop;
pub(crate) mod recording;
#[cfg(feature = "mcp-local")]
pub(crate) mod local;
#[cfg(not(feature = "mcp-isolated"))]
pub(crate) mod identity;
#[cfg(all(target_os = "macos", feature = "mcp-isolated"))]
pub(crate) mod isolated;
mod session;
pub(crate) mod terminal;
mod automation;
pub(crate) mod remote;
mod wire;
pub(crate) mod process;
#[cfg(test)]
mod network_tests;
pub(crate) use automation::response as automation_response;
pub(crate) use readiness::response as readiness_response;

use crate::flutter_ffi::SessionID;
use hbb_common::{config::LocalConfig, log, tokio};
use rustdesk_agent_mcp::{
    context::RequestBudget,
    events::{ByteLog, Events},
    success, Backend, Server, ToolResult,
};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

pub const ENABLE: &str = "enable-agent-mcp";
const TOKEN: &str = "agent-mcp-token";
const BIND_ADDRESS: &str = "agent-mcp-bind-address";
#[cfg(not(feature = "mcp-isolated"))]
const ADDRESS: &str = "127.0.0.1:59940";
#[cfg(feature = "mcp-isolated")]
const ADDRESS: &str = "127.0.0.1:59941";
static STARTED: Mutex<bool> = Mutex::new(false);
static STATE: OnceLock<Mutex<HashMap<SessionID, Arc<SessionState>>>> = OnceLock::new();
static STATUS: Mutex<String> = Mutex::new(String::new());

#[derive(Default)]
pub(super) struct SessionState {
    generation: std::sync::atomic::AtomicU64,
    readiness: readiness::State,
    events: Events,
    operation: Mutex<()>,
    desktop_operation: rustdesk_agent_mcp::queue::OperationQueue,
    screenshot: Mutex<()>,
    pending_screenshot: Mutex<Option<desktop::PendingScreenshot>>,
    frame: Mutex<Option<desktop::Frame>>,
    requested_display: Mutex<Option<usize>>,
    clipboard: Mutex<Option<(Instant, String)>>,
    terminals: Mutex<HashMap<i32, terminal::Terminal>>,
    jobs: Mutex<HashSet<i32>>,
    overwrites: Mutex<HashMap<(i32, i32), bool>>,
    directory: Mutex<Option<Value>>,
    automation: automation::State,
    process: process::State,
    headless: bool,
}

impl SessionState {
    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn connection_ready(&self) {
        // Reconnect keeps the UI UUID. In-flight process requests retain their receipt evidence.
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.frame.lock().unwrap().take();
        self.requested_display.lock().unwrap().take();
        self.pending_screenshot.lock().unwrap().take();
        self.clipboard.lock().unwrap().take();
        self.directory.lock().unwrap().take();
        terminal::reconnected(self);
        self.jobs.lock().unwrap().clear();
        self.overwrites.lock().unwrap().clear();
        self.automation.reset();
        self.readiness.reset();
    }
}

fn states() -> &'static Mutex<HashMap<SessionID, Arc<SessionState>>> {
    STATE.get_or_init(Default::default)
}

fn enabled() -> bool {
    LocalConfig::get_option(ENABLE) == "Y"
}

fn listen_address() -> Result<std::net::SocketAddrV4, &'static str> {
    let default = ADDRESS
        .parse::<std::net::SocketAddrV4>()
        .map_err(|_| "Invalid default MCP address")?;
    rustdesk_agent_mcp::http::parse_listen_address(
        &LocalConfig::get_option(BIND_ADDRESS),
        default.port(),
    )
}

pub fn local_option(key: &str) -> Option<String> {
    #[cfg(feature = "mcp-local")]
    if key == "agent-mcp-local-supported" {
        return Some(if local::supported() { "Y" } else { "N" }.into());
    }
    #[cfg(feature = "mcp-local")]
    if key == "agent-mcp-local-stopped" {
        return Some(if local::stopped() { "Y" } else { "N" }.into());
    }
    match key {
        "agent-mcp-supported" => Some("Y".into()),
        "agent-mcp-status" => Some(STATUS.lock().unwrap().clone()),
        "agent-mcp-endpoint" => Some(
            listen_address()
                .map(rustdesk_agent_mcp::http::client_endpoint)
                .unwrap_or_default(),
        ),
        "agent-mcp-default-address" => Some(ADDRESS.into()),
        _ => None,
    }
}

/// Application entry point, called only by the desktop's main event stream.
pub fn start() {
    let mut started = STARTED.lock().unwrap();
    if *started || lifecycle::stopping() {
        return;
    }
    match std::thread::Builder::new()
        .name("rustdesk-agent-mcp".into())
        .spawn(|| {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => {
                    *STATUS.lock().unwrap() = format!("MCP runtime: {e}");
                    *STARTED.lock().unwrap() = false;
                    return;
                }
            };
            let run = async {
                loop {
                    if !enabled() {
                        *STATUS.lock().unwrap() = "Stopped".into();
                        cleanup();
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                    if LocalConfig::get_option(TOKEN).len() < 32 {
                        LocalConfig::set_option(
                            TOKEN.into(),
                            format!(
                                "{}{}",
                                uuid::Uuid::new_v4().simple(),
                                uuid::Uuid::new_v4().simple()
                            ),
                        );
                    }
                    let address = match listen_address() {
                        Ok(address) => address,
                        Err(e) => {
                            *STATUS.lock().unwrap() = format!("MCP listener: {e}");
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            continue;
                        }
                    };
                    if !rustdesk_agent_mcp::http::valid_token(&LocalConfig::get_option(TOKEN)) {
                        *STATUS.lock().unwrap() = "MCP token must contain 32–256 visible ASCII characters without spaces".into();
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    match rustdesk_agent_mcp::http::bind(address).await {
                        Ok(listener) => {
                            *STATUS.lock().unwrap() = format!("Listening on http://{address}/mcp");
                            let server = Arc::new(Server::new(Arc::new(DesktopBackend { address })));
                            if let Err(e) = rustdesk_agent_mcp::http::serve(listener, server).await
                            {
                                log::error!("Agent MCP server: {e}");
                                *STATUS.lock().unwrap() = format!("MCP server: {e}");
                            }
                        }
                        Err(e) => {
                            *STATUS.lock().unwrap() = format!("MCP listener: {e}");
                            log::error!("Agent MCP listener: {e}");
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            };
            runtime.block_on(async {
                tokio::select! {
                    _ = lifecycle::cancelled() => {},
                    _ = run => {},
                }
            });
            cleanup();
            // Dropping the runtime closes accepted sockets, including incomplete
            // HTTP requests that cannot finish a graceful shutdown by themselves.
            runtime.shutdown_timeout(Duration::from_secs(1));
            *STATUS.lock().unwrap() = "Stopped".into();
        }) {
        Ok(thread) => {
            lifecycle::remember(thread);
            *started = true;
        }
        Err(e) => {
            *STATUS.lock().unwrap() = format!("MCP thread: {e}");
            log::error!("Agent MCP thread: {e}");
        }
    }
}

fn cleanup() {
    #[cfg(feature = "mcp-local")]
    local::revoke();
    let previous = std::mem::take(&mut *states().lock().unwrap());
    for (id, state) in previous {
        if state.headless {
            crate::flutter_ffi::session_close(id);
        }
    }
}

struct DesktopBackend {
    address: std::net::SocketAddrV4,
}

impl Backend for DesktopBackend {
    #[cfg(feature = "mcp-local")]
    fn authenticate(&self, supplied: &str) -> Option<rustdesk_agent_mcp::context::CallContext> {
        let token = self.token()?;
        if rustdesk_agent_mcp::http::token_equal(&token, supplied) {
            return Some(rustdesk_agent_mcp::context::CallContext::new(
                "legacy-remote".into(), String::new(), false,
            ));
        }
        local::authenticate(supplied)
    }

    fn call_authorized(
        &self, context: &rustdesk_agent_mcp::context::CallContext,
        name: &str, args: &Map<String, Value>,
    ) -> ToolResult {
        #[cfg(feature = "mcp-local")]
        {
            if context.local {
                return local::call(context, name, args);
            }
            if matches!(name, "connect_local" | "get_local_status" | "stop_local")
                || matches!(args.get("target_type").and_then(Value::as_str), Some("local" | "all"))
            {
                return Err("Local control requires a separate local credential".into());
            }
        }
        #[cfg(feature = "mcp-local")]
        let name = if name == "disconnect_session" {
            "disconnect_device"
        } else {
            name
        };
        Self::remote(context.budget(), name, args)
    }

    fn token(&self) -> Option<String> {
        (!lifecycle::stopping() && enabled() && listen_address() == Ok(self.address))
            .then(|| LocalConfig::get_option(TOKEN))
            .filter(|token| rustdesk_agent_mcp::http::valid_token(token))
    }

    fn call(&self, name: &str, args: &Map<String, Value>) -> ToolResult {
        Self::remote(&RequestBudget::for_tool(name, args), name, args)
    }
}

impl DesktopBackend {
    fn remote(budget: &RequestBudget, name: &str, args: &Map<String, Value>) -> ToolResult {
        ensure_enabled()?;
        if name == "get_capabilities" {
            if let Some(id) = args.get("session").and_then(Value::as_str) {
                let id = SessionID::parse_str(id).map_err(|_| "Invalid session UUID")?;
                let s = session::get(id)?;
                let state = track(id, false)?;
                return process::negotiate(budget, id, &s, &state, args);
            }
            return Ok(success(
                json!({"transport":["streamable-http","stdio-proxy"],
                "desktop":true,"terminal":true,"files":true,"headless":true,
                "recording":{"supported":true,"session_kind":"desktop","scope":"connection","storage":"controller","audio":false,"requires_recording_permission":true,"file_verified":false},
                "capability_scope":"controller; remote support must be queried with get_capabilities(session)",
                "session_capability_negotiation":true,
                "background_controller":daemon::active(),"headless_required":daemon::active(),
                "processes":{"supported":true,"requires_upgraded_peer":true,"session_kind":"terminal","durable_logs":true,"structured_failure":true,"survives_disconnect":true,"max_active":16,"max_retained":256,"default_timeout_ms":3600000,"max_timeout_ms":86400000,"extend_timeout":true,"timeout_policy":"terminate_process_tree","environment_script":true,"wait_for_process":true,"max_wait_ms":60000,"batch_remove":true,"optional_log_retention":true,"read_remote_file":true,"recover_processes_by_device":true,"windows_shells":["none","cmd","powershell"],"output_encodings":["auto","utf-8","oem","cp936","base64"],"structured_log_presentation":true,"default_log_limit_policy":"truncate","log_limit_policies":["truncate","terminate","head_tail"],"default_log_bytes_per_stream":16777216,"max_log_bytes_per_stream":268435456,"recovery":"query_same_job_id; stale worker is unknown, never automatically restarted"},
                "workspaces":{"supported":true,"requires_upgraded_peer":true,"max_workspaces":64,"exclusive_commands":true,"custom_root":true,"publish_artifact":true,"max_publish_bytes":536870912,"verified_file_replacement":true,"file_chunk_bytes":16384,"file_transfer_session_required":false,"source_fingerprint":"sha256","source_excludes":true,"separate_source_verification":true,"artifact_checksums":"sha256","source_revision":"caller-declared; not Git verified"},
                "concurrency":{"http_control_slots":8,"http_event_wait_slots":4,"connection_queue":"per device and kind","connection_queue_timeout_ms":30000,"stdio_default_parallel":8},
                "environment":{"inspection":true,"requires_upgraded_peer":true,"versions_and_packages":"explicit command probes","automatic_installation":false,"dependency_policy":rustdesk_agent_mcp::process::dependency_policy()},
                "clipboard":"remote text read/write (permission dependent)",
                "clipboard_details":{"get":"last text received from remote","set":"replace remote text clipboard; paste is separate","remote_acknowledged":false},
                "accessibility_tree":true,
                "uia_details":{"provider":"Windows UI Automation","scope":"foreground_window","scopes":["foreground_window","taskbar"],"requires_upgraded_peer":true},
                "windows":{"list":true,"foreground":true,"focus":true,"platform":"Windows","requires_upgraded_peer":true,"activation_may_be_denied":true},
                "actions":{"delivery":"queued_to_rustdesk_transport","remote_acknowledged":false,"max_batch_actions":20,"max_delay_ms":10000,"screenshot_after":true,"foreground_observation_guard":true,"max_waiting_calls":8,"queue_timeout_ms":10000},
                "camera":false,"host_skills":false,"max_sessions":16,"max_events":256,
                "terminal_details":{"open_ack_wait_ms":3000,"max_open_ack_wait_ms":10000,"reopen_same_id":true,"output_generation":true},
                "max_terminal_bytes":1048576,"max_frame_bytes":67108864,
                "device_allowlist":LocalConfig::get_option("agent-mcp-devices"),
                "read_only":LocalConfig::get_option("agent-mcp-read-only")=="Y"}),
            ));
        }
        if name == "list_connections" {
            return Ok(success(json!({"connections":session::list()})));
        }
        if name == "connect_device" {
            writable()?;
            if daemon::active() && !flag(args, "headless") {
                return Err("Background MCP requires connect_device(headless:true)".into());
            }
            return session::connect(budget, args);
        }
        use rustdesk_agent_mcp::catalog::{lookup, Access, Route};
        let tool = lookup(name).ok_or("Unknown tool")?;
        if tool.route == Route::Recovery {
            writable()?;
            return process::recovery::call(budget, args);
        }
        let id =
            SessionID::parse_str(string(args, "session")?).map_err(|_| "Invalid session UUID")?;
        let s = session::get(id)?;
        let state = track(id, false)?;
        let read_only = tool.access == Access::Read;
        if !read_only {
            writable()?;
        }
        if matches!(name, "get_recent_events" | "wait_for_event") {
            let wait = if name == "wait_for_event" {
                number(args, "timeout_ms", 10000)
            } else {
                0
            };
            let result = state.events.read(
                number(args, "cursor", 0) as u64,
                args.get("event_type").and_then(Value::as_str),
                Duration::from_millis(wait as u64),
                || enabled() && session::get(id).is_ok(),
            )?;
            return Ok(success(result));
        }
        if name == "screenshot" {
            return desktop::screenshot(id, &s, &state, args);
        }
        if name == "wait_for_session_ready" {
            return readiness::wait(budget, id, &s, &state, args);
        }
        if name == "terminal_output" {
            if session::ready(&s).is_err() { terminal::reconnected(&state); }
            return terminal::output(&state, args);
        }
        if matches!(tool.route, Route::Process | Route::Workspace) {
            return process::call(budget, id, &s, &state, name, args);
        }
        if matches!(name, "get_connection_info" | "list_displays") {
            let mut info = session::info(id, &s);
            if name == "get_connection_info" {
                info["latest_quality"] = json!(state.events.latest_quality());
            }
            return Ok(success(info));
        }
        let queued_at = Instant::now();
        let _queued = if s.is_default() {
            let generation = state.generation();
            Some(
                state
                    .desktop_operation
                    .acquire(Duration::from_secs(10), || {
                        ensure_enabled()?;
                        let current = session::get(id)?;
                        if !Arc::ptr_eq(&s, &current) || generation != state.generation() {
                            return Err(
                                "Connection changed while waiting; observe before retrying".into(),
                            );
                        }
                        if !read_only {
                            writable()?;
                        }
                        Ok(())
                    })?,
            )
        } else {
            None
        };
        let _operation = state
            .operation
            .try_lock()
            .map_err(|_| "Another action is in progress on this session")?;
        ensure_enabled()?;
        if tool.route == Route::Automation {
            return automation::call(id, &s, &state, name, args);
        }
        if name == "execute_actions" {
            let queue_wait_ms = queued_at.elapsed().as_millis();
            let mut result = actions::call(id, &s, &state, args)?;
            result["structuredContent"]["queue_wait_ms"] = json!(queue_wait_ms);
            result["content"][0]["text"] = json!(result["structuredContent"].to_string());
            return Ok(result);
        }
        if name == "mouse_drag" && flag(args, "screenshot_after") {
            let generation = state.generation();
            let mut result = desktop::input(&s, &state, name, args)?;
            actions::attach_evidence(id, &s, &state, args, generation, &mut result);
            return Ok(result);
        }
        if name.starts_with("mouse_") || name.starts_with("keyboard_") {
            return desktop::input(&s, &state, name, args);
        }
        if name.starts_with("file_") {
            return files::call(id, &s, &state, name, args);
        }
        session::call(id, &s, &state, name, args)
    }
}

fn ensure_enabled() -> Result<(), String> {
    if enabled() && !lifecycle::stopping() {
        Ok(())
    } else {
        Err("MCP is disabled".into())
    }
}
fn writable() -> Result<(), String> {
    ensure_enabled()?;
    if LocalConfig::get_option("agent-mcp-read-only") == "Y" {
        Err("MCP is in read-only mode".into())
    } else {
        Ok(())
    }
}
fn string<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Missing {key}"))
}
fn number(args: &Map<String, Value>, key: &str, default: i64) -> i64 {
    args.get(key).and_then(Value::as_i64).unwrap_or(default)
}
fn flag(args: &Map<String, Value>, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn prune() {
    let live: HashSet<_> = crate::flutter::sessions::get_sessions()
        .iter()
        .flat_map(|s| s.agent_session_ids())
        .collect();
    states().lock().unwrap().retain(|id, _| live.contains(id));
}

fn track(id: SessionID, headless: bool) -> Result<Arc<SessionState>, String> {
    prune();
    let mut states = states().lock().unwrap();
    if let Some(s) = states.get(&id) {
        return Ok(s.clone());
    }
    if states.len() >= 16 {
        return Err("MCP session limit reached; disconnect a session".into());
    }
    let state = Arc::new(SessionState {
        headless,
        ..Default::default()
    });
    states.insert(id, state.clone());
    Ok(state)
}

pub fn event(id: SessionID, name: &str, data: &impl serde::Serialize) {
    if !enabled() {
        return;
    }
    let state = states().lock().unwrap().get(&id).cloned();
    let Some(state) = state else {
        return;
    };
    if name == "connection_ready" {
        state.connection_ready();
    }
    let data = match serde_json::to_value(data) {
        Ok(data) => data,
        Err(e) => {
            log::warn!("MCP event: {e}");
            return;
        }
    };
    if name == "file_dir" && data.get("is_local").and_then(Value::as_str) == Some("false") {
        state.events.push(name, files::directory_event(&state, &data));
        return;
    }
    if name == "override_file_confirm" {
        let parse = |key| {
            data.get(key)
                .and_then(Value::as_str)
                .and_then(|v| v.parse::<i32>().ok())
        };
        if let (Some(job), Some(file)) = (parse("id"), parse("file_num")) {
            if state.jobs.lock().unwrap().contains(&job) {
                let mut pending = state.overwrites.lock().unwrap();
                if pending.len() < 256 {
                    pending.insert((job, file), data["is_upload"] == "true");
                }
            }
        }
    }
    if name == "terminal_response" {
        terminal::response(&state, &data);
        if data["type"] == "data" {
            state.events.push(name, json!({"type":"data","terminal_id":data["terminal_id"]}));
            return;
        }
    }
    if data.to_string().len() <= 65536 {
        state.events.push(name, data.clone());
    } else {
        state.events.push(
            name,
            json!({"omitted":true,"reason":"event exceeds 64 KiB"}),
        );
    }
}

pub fn clipboard(peer_id: &str, clipboard: &hbb_common::message_proto::Clipboard) {
    use hbb_common::message_proto::ClipboardFormat;
    if !enabled() || clipboard.format.enum_value_or_default() != ClipboardFormat::Text {
        return;
    }
    let data = if clipboard.compress {
        hbb_common::compress::decompress(&clipboard.content)
    } else {
        clipboard.content.to_vec()
    };
    if data.len() > 262144 {
        return;
    }
    let Ok(text) = String::from_utf8(data) else {
        return;
    };
    let Some(s) = crate::flutter::sessions::get_session_by_peer_id(
        peer_id.into(),
        hbb_common::rendezvous_proto::ConnType::DEFAULT_CONN,
    ) else {
        return;
    };
    for id in s.agent_session_ids() {
        if let Some(state) = states().lock().unwrap().get(&id).cloned() {
            *state.clipboard.lock().unwrap() = Some((Instant::now(), text.clone()));
            state
                .events
                .push("clipboard_changed", json!({"bytes":text.len()}));
        }
    }
}

pub fn frame(ids: impl FnOnce() -> Vec<SessionID>, display: usize, rgba: &scrap::ImageRgb) {
    if !enabled() {
        return;
    }
    for id in ids() {
        let state = states().lock().unwrap().get(&id).cloned();
        let Some(state) = state else {
            continue;
        };
        if *state.requested_display.lock().unwrap() != Some(display) {
            continue;
        }
        let mut frame = state.frame.lock().unwrap();
        if frame
            .as_ref()
            .is_some_and(|f| f.captured.elapsed() < Duration::from_millis(150))
        {
            continue;
        }
        let sequence = frame.as_ref().map(|f| f.sequence + 1).unwrap_or(1);
        match desktop::Frame::from_rgb(display, sequence, rgba) {
            Ok(new) => *frame = Some(new),
            Err(e) => log::debug!("MCP frame unavailable: {e}"),
        }
    }
}

pub fn screenshot_response(
    peer_id: &str,
    response: &hbb_common::message_proto::ScreenshotResponse,
) -> bool {
    if !response.sid.starts_with("agent-mcp:") {
        return false;
    }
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
        let mut pending = state.pending_screenshot.lock().unwrap();
        if let Some(pending) = pending.as_mut().filter(|p| p.id == response.sid) {
            pending.result = Some(if !response.msg.is_empty() {
                Err(response.msg.clone())
            } else if response.data.len() > rustdesk_agent_mcp::pixels::MAX_FRAME_BYTES {
                Err("Remote screenshot exceeds size limit".into())
            } else {
                Ok(response.data.to_vec())
            });
        }
    }
    true
}
