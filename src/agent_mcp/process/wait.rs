use super::store::{self, Store};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub(super) fn after_start(store: &Store, mut job: Value, wait_ms: u64) -> Result<Value, String> {
    if wait_ms == 0 {
        return Ok(job);
    }
    let started = Instant::now();
    let limit = Duration::from_millis(wait_ms.min(15000));
    let id = job["job_id"].as_str().ok_or("Missing job_id")?.to_owned();
    let mut observed = None;
    while !store::terminal(&job) && job["state"] != "unknown" && started.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(50).min(limit.saturating_sub(started.elapsed())));
        let (next, logs) = store.observe(&id)?;
        job = next;
        observed = Some(logs);
    }
    if store::terminal(&job) {
        let logs = match observed {
            Some(logs) => Ok(logs),
            None => store.directory(&id).and_then(|dir| store::Logs::capture(dir, &job)),
        };
        match logs.and_then(|logs| collect_output(&logs, &job, &json!({"compact":true}))) {
            Ok(output) => job["output"] = output,
            Err(error) => job["output_error"] = json!(error),
        }
    }
    job["waited_ms"] = json!(started.elapsed().as_millis());
    Ok(job)
}

pub(super) fn call(store: &Store, args: &Value) -> Result<Value, String> {
    let id = args["job_id"].as_str().ok_or("Missing job_id")?;
    let started = Instant::now();
    let timeout = Duration::from_millis(args["timeout_ms"].as_u64().unwrap_or(1000).min(60000));
    let (mut job, mut logs) = store.observe(id)?;
    let after_state = args.get("after_state").unwrap_or(&job["state"]).clone();
    let after_phase = args.get("after_phase").unwrap_or(&job["phase"]).clone();
    let event = loop {
        if store::terminal(&job) {
            break "completed";
        }
        if job["state"] == "unknown" {
            break "unknown";
        }
        if job["state"] != after_state {
            break "state_changed";
        }
        if job["phase"] != after_phase {
            break "phase_changed";
        }
        if ["stdout", "stderr", "setup"].iter().any(|stream| {
            job[format!("{stream}_bytes")].as_u64().unwrap_or(0)
                > args[format!("{stream}_offset")].as_u64().unwrap_or(0)
        }) {
            break "output";
        }
        if started.elapsed() >= timeout {
            break "timeout";
        }
        std::thread::sleep(
            Duration::from_millis(50).min(timeout.saturating_sub(started.elapsed())),
        );
        (job, logs) = store.observe(id)?;
    };
    let output = collect_output(&logs, &job, args)?;
    Ok(
        json!({"job":job,"event":event,"waited_ms":started.elapsed().as_millis() as u64,"output":output}),
    )
}

fn collect_output(logs: &store::Logs, job: &Value, args: &Value) -> Result<Value, String> {
    let id = job["job_id"].as_str().ok_or("Missing job_id")?;
    let mut output = json!({});
    for stream in ["stdout", "stderr", "setup"] {
        let mut query = json!({
                "job_id":id,"stream":stream,
                "offset":args[format!("{stream}_offset")].as_u64().unwrap_or(0),
                "max_bytes":args["max_bytes"].as_u64().unwrap_or(16384).clamp(1,32768),
                "encoding":args["encoding"].as_str().unwrap_or("auto"),
                "include_base64":args["include_base64"] == true,
                "compact":args["compact"] == true
            });
        if let Some(lines) = args.get("tail_lines") {
            query.as_object_mut().ok_or("Invalid output query")?.remove("offset");
            query["tail_lines"] = lines.clone();
        }
        output[stream] = store::read_log_page(logs, job, &query)?;
    }
    Ok(output)
}
