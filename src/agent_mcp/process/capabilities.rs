use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) fn summarize(report: &mut Value) {
    if let Some(fields) = report.as_object_mut() {
        if let Some(Value::Array(tools)) = fields.remove("operations") {
            let names: Vec<_> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
            fields.insert("operation_names".into(), json!(names));
        }
    }
}

fn executable_hash() -> Result<String, String> {
    let mut file = std::fs::File::open(std::env::current_exe().map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut bytes = [0; 65536];
    loop {
        let count = file.read(&mut bytes).map_err(|e| e.to_string())?;
        if count == 0 { break; }
        hash.update(&bytes[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn observe_runtime_identity() -> (Value, Option<String>) {
    let hash = executable_hash();
    let identity = json!({
        "protocol":rustdesk_agent_mcp::process::WIRE_VERSION,
        "package_version":env!("CARGO_PKG_VERSION"),
        "build_commit":option_env!("RUSTDESK_MCP_BUILD_COMMIT"),
        "executable_sha256":hash.as_ref().ok(),
        "executable_hash_scope":"on-disk current_exe file at this observation; loaded image is not attested"
    });
    (identity, hash.err())
}

pub(super) fn observe() -> Value {
    let (mut report, hash_error) = observe_runtime_identity();
    let mut operations: Vec<_> = rustdesk_agent_mcp::catalog::peer_tools().cloned().collect();
    if !cfg!(windows) {
        operations.retain(|tool| tool["name"] != "reconcile_process");
        for tool in &mut operations {
            if let Some(encoding) = tool["inputSchema"]["properties"].get_mut("encoding") {
                encoding["enum"] = json!(["auto","utf-8","base64"]);
            }
            if matches!(tool["name"].as_str(), Some("run_process" | "run_workspace_process" | "run_workspace_bundle")) {
                if let Some(properties) = tool["inputSchema"]["properties"].as_object_mut() {
                    properties.remove("environment_script");
                    if let Some(shell) = properties.get_mut("shell") {
                        shell["enum"] = json!(["none"]);
                    }
                }
            }
        }
    }
    report["negotiated"] = json!(true);
    report["capability_revision"] = json!(1);
    report["os"] = json!(std::env::consts::OS);
    report["arch"] = json!(std::env::consts::ARCH);
    report["executable_hash_error"] = json!(hash_error);
    report["build_commit_source"] =
        json!("optional compile-time RUSTDESK_MCP_BUILD_COMMIT; null means unavailable");
    report["receipts"] = json!(true);
    report["max_wire_bytes"] = json!(rustdesk_agent_mcp::process::MAX_WIRE_BYTES);
    report["operations"] = Value::Array(operations);
    report["unknown_reconciliation"] = json!(if cfg!(windows) {
        "process_identity_and_named_job"
    } else {
        "unavailable"
    });
    report
}
