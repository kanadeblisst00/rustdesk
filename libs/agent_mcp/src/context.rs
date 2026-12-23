use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

/// Created by credential verification, never deserialized from MCP arguments.
#[derive(Clone)]
pub struct CallContext {
    pub principal: String,
    pub credential: String,
    pub local: bool,
    budget: RequestBudget,
}

pub const CONNECTION_QUEUE: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct RequestBudget {
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    authorized: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Default for RequestBudget {
    fn default() -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(60),
            cancelled: Arc::new(AtomicBool::new(false)),
            authorized: None,
        }
    }
}

impl RequestBudget {
    pub fn for_tool(name: &str, args: &serde_json::Map<String, serde_json::Value>) -> Self {
        let mut budget = Self::default();
        budget.configure(Instant::now(), name, args);
        budget
    }

    fn configure(
        &mut self,
        start: Instant,
        name: &str,
        args: &serde_json::Map<String, serde_json::Value>,
    ) {
        use crate::process_rpc::{timeout, DEFAULT_TIMEOUT};
        let requested = |max| {
            args.get("timeout_ms")
                .map_or(Some(12000), serde_json::Value::as_u64)
                .filter(|ms| (100..=max).contains(ms))
                .map(Duration::from_millis)
        };
        let work = match name {
            "connect_device" => requested(120_000).map(|wait| CONNECTION_QUEUE + wait),
            // One handshake, one status lookup and a zero-wait output page.
            "recover_processes" => {
                requested(30_000).map(|wait| CONNECTION_QUEUE + wait + DEFAULT_TIMEOUT * 3)
            }
            "wait_for_process"
                if args
                    .get("timeout_ms")
                    .map_or(true, |v| v.as_u64().is_some_and(|ms| ms <= 60_000)) =>
            {
                Some(DEFAULT_TIMEOUT + timeout(name, args))
            }
            _ => None,
        };
        if let Some(work) = work {
            self.deadline = self.deadline.max(start + work + Duration::from_secs(1));
        }
    }

    pub fn check(&self) -> Result<(), String> {
        self.check_at(Instant::now())
    }

    pub fn check_authorization(&self) -> Result<(), String> {
        if self.authorized.as_ref().is_some_and(|valid| !valid()) {
            return Err("MCP authorization changed before dispatch".into());
        }
        Ok(())
    }

    fn check_at(&self, now: Instant) -> Result<(), String> {
        if self.cancelled.load(Ordering::SeqCst) || now >= self.deadline {
            Err("Request cancelled or expired; observe before retrying an uncertain action".into())
        } else {
            Ok(())
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

impl CallContext {
    pub fn new(principal: String, credential: String, local: bool) -> Self {
        Self {
            principal,
            credential,
            local,
            budget: RequestBudget::default(),
        }
    }

    pub(crate) fn bind_remote_token(&mut self, backend: &Arc<dyn crate::Backend>, token: String) {
        let backend = Arc::downgrade(backend);
        self.budget.authorized = Some(Arc::new(move || {
            backend
                .upgrade()
                .and_then(|backend| backend.token())
                .is_some_and(|current| crate::http::token_equal(&current, &token))
        }));
    }

    pub fn budget(&self) -> &RequestBudget {
        &self.budget
    }

    pub fn check(&self) -> Result<(), String> {
        self.budget.check()
    }

    pub fn cancel(&self) {
        self.budget.cancel();
    }

    pub fn remaining(&self) -> Duration {
        self.budget.remaining()
    }

    pub(crate) fn http_deadline(&mut self, start: Instant, message: &serde_json::Value) -> Instant {
        let params = &message["params"];
        if message["method"] == "tools/call" {
            if let (Some(name), Some(args)) =
                (params["name"].as_str(), params["arguments"].as_object())
            {
                self.budget.configure(start, name, args);
            }
        }
        (start + Duration::from_secs(65)).max(self.budget.deadline + Duration::from_secs(1))
    }
}

pub(crate) struct CancelOnDrop(pub CallContext);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_limits_include_queue_handshake_and_return_time() {
        for (name, ms, http) in [
            ("connect_device", 120000, 152),
            ("connect_device", 12000, 65),
            ("recover_processes", 30000, 107),
            ("recover_processes", 12000, 89),
            ("wait_for_process", 60000, 80),
            ("wait_for_process", 0, 65),
            ("run_process", 86400000, 65),
            ("connect_device", u64::MAX, 65),
            ("recover_processes", 30001, 65),
            ("wait_for_process", 60001, 65),
        ] {
            let mut context = CallContext::new("test".into(), String::new(), false);
            let start = Instant::now();
            let request =
                json!({"method":"tools/call","params":{"name":name,"arguments":{"timeout_ms":ms}}});
            let deadline = context.http_deadline(start, &request);
            assert_eq!(deadline - start, Duration::from_secs(http), "{name}");
            assert!(context.budget.deadline < deadline);
            let cutoff = context.budget.deadline;
            assert!(context
                .budget
                .check_at(cutoff - Duration::from_millis(1))
                .is_ok());
            assert!(context.budget.check_at(cutoff).is_err());
            if http > 65 {
                assert!(context
                    .budget
                    .check_at(start + Duration::from_secs(65))
                    .is_ok());
            }
            let forwarded = context.budget().clone();
            context.cancel();
            assert!(forwarded.check().is_err());
        }
    }
}
