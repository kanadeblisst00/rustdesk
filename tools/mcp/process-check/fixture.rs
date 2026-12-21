//! Line-oriented benchmark driver. Use the same process and input paths as the peer.
use std::io::BufRead;

pub(super) fn benchmark_requested() -> bool {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--uia-benchmark")) {
        return false;
    }
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let result = serde_json::from_str(&line)
            .map_err(|e| e.to_string())
            .and_then(|request| super::agent_uia::request(&request, || true));
        match result {
            Ok(value) => println!("{value}"),
            Err(error) => println!("{}", serde_json::json!({"error":error})),
        }
    }
    true
}
