mod diagnostics;
mod worker_record;
mod capabilities;
mod reconcile;
mod recovery_record;
mod artifact;
mod environment;
mod output;
mod head_tail;
mod download;
mod preflight;
mod read_file;
mod presentation;
mod platform;
mod store;
mod retention;
#[cfg(test)]
mod tests;
mod worker;
mod workspace;
mod bundle;
mod workspace_location;
mod workspace_files;
mod wait;
pub(super) mod recovery;
#[cfg(windows)]
mod setup;

use super::*;
use hbb_common::message_proto::Message;
use rustdesk_agent_mcp::{
    process as model,
    process_rpc::{Delivery, FailureKind},
};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) fn plain_terminal_output(text: &str) -> String {
    presentation::plain(text)
}

#[derive(Default)]
struct Pending {
    received: bool,
    result: Option<Result<Value, String>>,
}

impl Pending {
    fn accept(&mut self, response: &Value) {
        self.received = true;
        if response["received"] == true && response.get("result").is_none() && response.get("error").is_none() {
            return;
        }
        self.result = Some(match response["error"].as_str() {
            Some(error) => Err(error.into()),
            None => response.get("result").cloned().ok_or_else(|| "Missing process result".into()),
        });
    }
}

#[derive(Default)]
pub(super) struct State {
    pending: Mutex<HashMap<String, Pending>>,
    capabilities: Mutex<Option<(u64, Arc<Value>)>>,
    negotiation: rustdesk_agent_mcp::queue::OperationQueue,
}

impl State {
    pub(super) fn negotiated(&self, generation: u64) -> bool {
        self.peer(generation).is_some()
    }

    fn peer(&self, generation: u64) -> Option<Arc<Value>> {
        self.capabilities.lock().unwrap().as_ref()
            .filter(|(observed, _)| *observed == generation)
            .map(|(_, peer)| Arc::clone(peer))
    }
}

pub(crate) fn is_message(msg: &Message) -> bool {
    msg.union.is_none()
        && msg
            .special_fields
            .unknown_fields()
            .get(model::WIRE_FIELD)
            .is_some()
}

fn encode(value: &Value) -> Result<Message, String> {
    wire::PROCESS.encode(value)
}

fn decode(msg: &Message) -> Option<Result<Value, String>> {
    wire::PROCESS.decode(msg)
}

pub(crate) fn response(peer: &str, terminal: bool, msg: &Message) -> bool {
    let Some(response) = decode(msg) else {
        return false;
    };
    if !terminal || !enabled() {
        return true;
    }
    let response = match response {
        Ok(r) => r,
        Err(e) => {
            log::warn!("Process reply: {e}");
            return true;
        }
    };
    let Some(s) = crate::flutter::sessions::get_session_by_peer_id(
        peer.into(),
        hbb_common::rendezvous_proto::ConnType::TERMINAL,
    ) else {
        return true;
    };
    for id in s.agent_session_ids() {
        if let Some(state) = states().lock().unwrap().get(&id).cloned() {
            if let Some(id) = response["id"].as_str() {
                if let Some(p) = state.process.pending.lock().unwrap().get_mut(id) {
                    p.accept(&response);
                }
            }
        }
    }
    true
}

pub(super) fn call(
    budget: &RequestBudget,
    id: SessionID,
    s: &crate::flutter::FlutterSession,
    state: &SessionState,
    name: &str,
    args: &Map<String, Value>,
) -> ToolResult {
    let rpc = Rpc::new(budget, id, s, state);
    let peer = rpc
        .peer(
            false,
            Instant::now() + rustdesk_agent_mcp::process_rpc::DEFAULT_TIMEOUT,
        )
        .map_err(|error| {
            // Only the read-only handshake may have been delivered.
            RpcFailure::unsent(
                error.kind,
                format!("Capability negotiation: {}", error.message),
            )
            .render(name, args)
        })?;
    rustdesk_agent_mcp::process_rpc::validate_peer(&peer, name, args).map_err(|error| {
        RpcFailure::unsent(FailureKind::CapabilityMismatch, error).render(name, args)
    })?;
    let deadline = Instant::now() + rustdesk_agent_mcp::process_rpc::timeout(name, args);
    rpc.request(name, args, deadline)
        .map(|(value, _)| success(value))
        .map_err(|error| error.render(name, args))
}

pub(super) fn ensure_negotiated(
    budget: &RequestBudget,
    id: SessionID,
    s: &crate::flutter::FlutterSession,
    state: &SessionState,
    deadline: Instant,
) -> Result<(), String> {
    Rpc::new(budget, id, s, state)
        .peer(false, deadline)
        .map(|_| ())
        .map_err(|e| e.render("get_process_capabilities", &Map::new()))
}

pub(super) fn negotiate(
    budget: &RequestBudget,
    id: SessionID,
    s: &crate::flutter::FlutterSession,
    state: &SessionState,
    args: &Map<String, Value>,
) -> ToolResult {
    let rpc = Rpc::new(budget, id, s, state);
    let report = rpc
        .peer(
            true,
            Instant::now() + rustdesk_agent_mcp::process_rpc::DEFAULT_TIMEOUT,
        )
        .map_err(|e| e.render("get_process_capabilities", args))?;
    let mut peer = report.as_ref().clone();
    let mut controller = capabilities::observe();
    if args.get("summary_only") == Some(&Value::Bool(true)) {
        capabilities::summarize(&mut controller);
        capabilities::summarize(&mut peer);
    }
    Ok(success(json!({"session":id.to_string(),"negotiated":true,
        "device_id":s.lc.read().unwrap().get_id(),"connection_generation":rpc.generation,"observed_at_ms":store::now(),
        "controller":controller,"peer":peer})))
}

struct RpcFailure {
    kind: FailureKind,
    delivery: Delivery,
    request_id: String,
    message: String,
}

impl RpcFailure {
    fn unsent(kind: FailureKind, message: String) -> Self {
        Self {
            kind,
            delivery: Delivery::NotSent,
            request_id: uuid::Uuid::new_v4().to_string(),
            message,
        }
    }

    fn render(self, name: &str, args: &Map<String, Value>) -> String {
        rustdesk_agent_mcp::process_rpc::failure(
            name,
            &self.request_id,
            args,
            self.delivery,
            self.kind,
            &self.message,
        )
    }
}

struct Rpc<'a> {
    budget: &'a RequestBudget,
    id: SessionID,
    session: &'a crate::flutter::FlutterSession,
    state: &'a SessionState,
    generation: u64,
}

impl<'a> Rpc<'a> {
    fn new(
        budget: &'a RequestBudget,
        id: SessionID,
        session: &'a crate::flutter::FlutterSession,
        state: &'a SessionState,
    ) -> Self {
        Self {
            budget,
            id,
            session,
            state,
            generation: state.generation(),
        }
    }

    fn peer(&self, refresh: bool, deadline: Instant) -> Result<Arc<Value>, RpcFailure> {
        let process = &self.state.process;
        if !refresh {
            if let Some(peer) = process.peer(self.generation) {
                return Ok(peer);
            }
        }
        let _permit = process
            .negotiation
            .acquire(deadline.saturating_duration_since(Instant::now()), || {
                self.budget.check()
            })
            .map_err(|error| RpcFailure::unsent(FailureKind::Timeout, error))?;
        if refresh {
            let mut cached = process.capabilities.lock().unwrap();
            if matches!(cached.as_ref(), Some((generation, _)) if *generation == self.generation) {
                *cached = None;
            }
        } else if let Some(peer) = process.peer(self.generation) {
            return Ok(peer);
        }
        let mut query = Map::new();
        query.insert("session".into(), json!(self.id.to_string()));
        let (peer, request_id) = self.request("get_process_capabilities", &query, deadline)?;
        let invalid_reply = |kind, message: &str| RpcFailure {
            kind,
            message: message.to_owned(),
            request_id,
            delivery: Delivery::RemoteReceived,
        };
        if let Err(error) = rustdesk_agent_mcp::process_rpc::validate_capabilities(&peer) {
            return Err(invalid_reply(FailureKind::CapabilityMismatch, &error));
        }
        let mut cached = process.capabilities.lock().unwrap();
        if self.generation != self.state.generation() {
            return Err(invalid_reply(
                FailureKind::Disconnected,
                "Connection changed during capability negotiation",
            ));
        }
        let peer = Arc::new(peer);
        *cached = Some((self.generation, Arc::clone(&peer)));
        Ok(peer)
    }

    fn request(
        &self,
        name: &str,
        args: &Map<String, Value>,
        deadline: Instant,
    ) -> Result<(Value, String), RpcFailure> {
        let Self {
            budget,
            id,
            session: s,
            state,
            generation,
        } = *self;
        let request_id = uuid::Uuid::new_v4().to_string();
        let failure = |delivery: Delivery, kind: FailureKind, message: &str| RpcFailure {
            delivery,
            kind,
            request_id: request_id.clone(),
            message: message.to_owned(),
        };
        let not_ready = |delivery: Delivery, message: &str| {
            failure(
                delivery,
                if message == "Session is not authenticated yet" {
                    FailureKind::AuthRequired
                } else {
                    FailureKind::Disconnected
                },
                message,
            )
        };
        if !s.is_terminal() {
            return Err(failure(
                Delivery::NotSent,
                FailureKind::AuthRequired,
                "An authenticated terminal session is required",
            ));
        }
        session::ready(s).map_err(|e| not_ready(Delivery::NotSent, &e))?;
        {
            let mut pending = state.process.pending.lock().unwrap();
            if pending.len() >= 8 {
                return Err(failure(
                    Delivery::NotSent,
                    FailureKind::Capacity,
                    "Too many pending process requests on this session",
                ));
            }
            pending.insert(request_id.clone(), Pending::default());
        }
        struct Guard<'a>(&'a State, String);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.pending.lock().unwrap().remove(&self.1);
            }
        }
        let _guard = Guard(&state.process, request_id.clone());
        let msg = encode(
            &json!({"protocol":model::WIRE_VERSION,"id":request_id,"operation":name,"arguments":args,"receipts":true}),
        ).map_err(|e| failure(Delivery::NotSent, FailureKind::InvalidRequest, &e))?;
        let current = session::get(id).map_err(|e| not_ready(Delivery::NotSent, &e))?;
        if !Arc::ptr_eq(&current, s) || generation != state.generation() {
            return Err(failure(
                Delivery::NotSent,
                FailureKind::Disconnected,
                "Connection changed before sending the request",
            ));
        }
        let denied = |error: String| failure(Delivery::NotSent, FailureKind::PermissionDenied, &error);
        budget.check_authorization().map_err(denied)?;
        if rustdesk_agent_mcp::catalog::lookup(name)
            .is_some_and(|tool| tool.access == rustdesk_agent_mcp::catalog::Access::Write)
        {
            writable().map_err(denied)?;
        }
        budget
            .check()
            .map_err(|e| failure(Delivery::NotSent, FailureKind::Timeout, &e))?;
        if Instant::now() >= deadline {
            return Err(failure(
                Delivery::NotSent,
                FailureKind::Timeout,
                "Request expired before dispatch",
            ));
        }
        session::send(s, crate::client::Data::Message(msg))
            .map_err(|e| failure(Delivery::NotSent, FailureKind::Disconnected, &e))?;
        let request_timeout = deadline.saturating_duration_since(Instant::now());
        loop {
            let received = state
                .process
                .pending
                .lock()
                .unwrap()
                .get(&request_id)
                .is_some_and(|p| p.received);
            let delivery = if received {
                Delivery::RemoteReceived
            } else {
                Delivery::Queued
            };
            let current =
                session::get(id).map_err(|e| failure(delivery, FailureKind::Disconnected, &e))?;
            if !Arc::ptr_eq(&current, s) || generation != state.generation() {
                return Err(failure(
                    delivery,
                    FailureKind::Disconnected,
                    "Connection changed; query the same job_id after reconnect",
                ));
            }
            session::ready(s).map_err(|e| not_ready(delivery, &e))?;
            if let Some(result) = state
                .process
                .pending
                .lock()
                .unwrap()
                .get_mut(&request_id)
                .and_then(|p| p.result.take())
            {
                return match result {
                    Ok(result) => Ok((result, request_id)),
                    Err(error) => Err(failure(
                        Delivery::RemoteReceived,
                        FailureKind::RemoteError,
                        &error,
                    )),
                };
            }
            budget
                .check()
                .map_err(|e| failure(delivery, FailureKind::Timeout, &e))?;
            if Instant::now() >= deadline {
                return Err(failure(
                    delivery,
                    FailureKind::Timeout,
                    &format!(
                        "Remote process request timed out: {name} ({request_id}), deadline {} ms",
                        request_timeout.as_millis()
                    ),
                ));
            }
            std::thread::sleep(
                Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}

static REQUESTS: AtomicUsize = AtomicUsize::new(0);
static STORE_LOCK: Mutex<()> = Mutex::new(());
struct Permit;
impl Permit {
    fn acquire() -> Result<Self, String> {
        REQUESTS
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < 8).then_some(n + 1)
            })
            .map(|_| Self)
            .map_err(|_| "Remote process service is busy; retry the same job_id".into())
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        REQUESTS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn dispatch(
    msg: &Message,
    authorized_terminal: bool,
    token: Option<crate::terminal_service::UserToken>,
    tx: &Option<crate::server::Sender>,
) -> bool {
    let Some(request) = decode(msg) else {
        return false;
    };
    let request = match request {
        Ok(r) => r,
        Err(e) => {
            log::warn!("Process request: {e}");
            return true;
        }
    };
    let preparation = (|| {
        if !authorized_terminal {
            return Err(
                "Process operations require authorized terminal access and its OS identity".into(),
            );
        }
        model::validate_peer_operation(
            request["operation"].as_str().unwrap_or(""),
            &request["arguments"],
        )?;
        Ok((Permit::acquire()?, platform::Identity::new(token)?))
    })();
    let (permit, identity) = match preparation {
        Ok(prepared) => prepared,
        Err(error) => {
            reply(&request["id"], Err(error), tx);
            return true;
        }
    };
    let tx = tx.clone();
    if request["receipts"] == true {
        send_reply(&json!({"protocol":model::WIRE_VERSION,"id":request["id"],"received":true}), &tx);
    }
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let result = (|| {
            let _identity_guard = identity.enter()?;
            if request["operation"] == "get_process_capabilities" {
                return Ok(capabilities::observe());
            }
            if request["operation"] == "get_environment" {
                return environment::observe(&identity, &request["arguments"]);
            }
            if request["operation"] == "read_remote_file" {
                return read_file::call(&request["arguments"]);
            }
            let operation = request["operation"].as_str().ok_or("Missing operation")?;
            let _lock = if matches!(operation, "run_process" | "remove_process" | "remove_processes" | "reconcile_process" | "probe_environment")
                || rustdesk_agent_mcp::workspace::is_tool(operation)
            {
                Some(STORE_LOCK.lock().unwrap())
            } else {
                None
            };
            let store = store::Store::new(identity.root()?)?;
            if operation == "probe_environment" {
                return environment::probe(&identity,&store,&request["arguments"]);
            }
            let args = &request["arguments"];
            if operation == "run_workspace_bundle" {
                let job = bundle::start(&store, args, |dir| identity.launch(dir))?;
                drop(_lock);
                let job = wait::after_start(&store, job, args["wait_ms"].as_u64().unwrap_or(3000))?;
                let _collect = STORE_LOCK.lock().unwrap();
                return Ok(bundle::finish(&store, args, job));
            }
            let result = if rustdesk_agent_mcp::workspace::is_tool(operation) {
                workspace::call(&store, operation, args, |dir| identity.launch(dir))
            } else if operation == "run_process" {
                store.create(args, |dir| identity.launch(dir))
            } else {
                return store.call(operation, args);
            };
            drop(_lock);
            if matches!(operation, "run_process" | "run_workspace_process") {
                return wait::after_start(&store, result?, args["wait_ms"].as_u64().unwrap_or(0));
            }
            result
        })();
        reply(&request["id"], result, &tx);
    });
    true
}

fn reply(id: &Value, result: Result<Value, String>, tx: &Option<crate::server::Sender>) {
    let response = match result {
        Ok(result) => {
            json!({"protocol":model::WIRE_VERSION,"id":id,"result":result})
        }
        Err(error) => json!({"protocol":model::WIRE_VERSION,"id":id,"error":error}),
    };
    send_reply(&response, tx);
}

fn send_reply(response: &Value, tx: &Option<crate::server::Sender>) {
    match encode(response) {
        Ok(msg) => {
            if let Some(tx) = tx {
                if let Err(e) = tx.send((tokio::time::Instant::now(), Arc::new(msg))) {
                    log::debug!("Process reply connection closed: {e}");
                }
            }
        }
        Err(e) => log::error!("Encode process reply: {e}"),
    }
}

pub(crate) fn worker_requested() -> bool {
    #[cfg(windows)]
    if crate::platform::agent_uia::worker_requested() {
        return true;
    }
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--mcp-process-worker")) {
        return false;
    }
    let result = match (args.next(), args.next()) {
        (Some(path), None) => worker::run(std::path::Path::new(&path)),
        _ => Err("Invalid process worker arguments".into()),
    };
    if let Err(e) = result {
        log::error!("Process worker: {e}");
        std::process::exit(1);
    }
    true
}
