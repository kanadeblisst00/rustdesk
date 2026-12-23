use serde_json::{json, Map, Value};
use std::time::Duration;

const PREFIX: &str = "RustDesk process RPC: ";

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

pub fn timeout(operation: &str, args: &Map<String, Value>) -> Duration {
    match operation {
        "wait_for_process" => Duration::from_millis(
            args.get("timeout_ms").and_then(Value::as_u64).unwrap_or(1000).min(60000) + 3000,
        ).max(DEFAULT_TIMEOUT),
        "run_process" | "run_workspace_process" | "run_workspace_bundle" | "write_workspace_file"
        | "seal_workspace" | "get_artifact_manifest" | "publish_artifact"
        | "reconcile_process" | "probe_environment" | "begin_workspace_download"
        | "finish_workspace_download" => Duration::from_secs(30),
        _ => DEFAULT_TIMEOUT,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    NotSent,
    Queued,
    RemoteReceived,
}

impl Delivery {
    fn label(self) -> &'static str {
        match self {
            Self::NotSent => "not_sent",
            Self::Queued => "queued",
            Self::RemoteReceived => "remote_received",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum FailureKind {
    AuthRequired,
    PermissionDenied,
    Disconnected,
    Capacity,
    InvalidRequest,
    CapabilityMismatch,
    RemoteError,
    Timeout,
}

impl FailureKind {
    fn label(self) -> &'static str {
        match self {
            Self::AuthRequired => "session_auth_required",
            Self::PermissionDenied => "permission_denied",
            Self::Disconnected => "session_disconnected",
            Self::Capacity => "local_request_capacity",
            Self::InvalidRequest => "invalid_request",
            Self::CapabilityMismatch => "remote_capability_mismatch",
            Self::RemoteError => "remote_operation_error",
            Self::Timeout => "remote_request_timeout",
        }
    }
}

pub fn failure(
    operation: &str,
    request_id: &str,
    args: &Map<String, Value>,
    delivery: Delivery,
    kind: FailureKind,
    message: &str,
) -> String {
    let recovery = match operation {
        "run_process" | "run_workspace_process" | "run_workspace_bundle" => "Reconnect to the SAME device and OS identity and query the SAME job_id. Never submit a replacement job automatically.",
        "write_workspace_file" => "Query get_workspace_upload with the SAME workspace_id, path, total_bytes and sha256. Confirm next_offset or the final hash before resending the identical chunk. Never change the destination or replacement hash automatically.",
        "probe_environment" => "Query the version jobs using the SAME probe_id and executable order. Repeating the identical probe request returns the original jobs; do not create replacement IDs automatically.",
        "begin_workspace_download" | "finish_workspace_download" => "Query get_workspace_download with the SAME workspace_id and transfer_id. A served final chunk is not proof of client receipt. Keep the original source and checksum.",
        "remove_workspace_download" => "Query the SAME transfer_id. A missing record confirms removal; only an already completed receipt can be removed. The artifact is not deleted.",
        "publish_artifact" => "Inspect the SAME destination and expected hash, or repeat the identical conditional publish. Never bypass the replacement hash check.",
        "cancel_process" | "extend_process_timeout" | "reconcile_process" => "Query the SAME job_id to confirm the requested change; do not infer it from a missing reply.",
        "get_process_status" | "list_processes" | "wait_for_process" | "read_process_output"
        | "read_remote_file" | "get_environment" | "get_process_capabilities" | "get_workspace"
        | "get_workspace_upload" | "read_workspace_file" | "get_artifact_manifest"
        | "get_workspace_download" | "read_workspace_download" => "Reconnect to the SAME device and OS identity and repeat the read-only observation. A missing reply does not cancel a durable job.",
        _ => "Inspect the SAME resource after reconnect. Do not infer that the operation failed or automatically repeat a mutation after a missing reply.",
    };
    format!(
        "{PREFIX}{}",
        json!({"kind":kind.label(),"message":message,"operation":operation,
        "request_id":request_id,"job_id":args.get("job_id"),"workspace_id":args.get("workspace_id"),
        "probe_id":args.get("probe_id"),"transfer_id":args.get("transfer_id"),
        "delivery_state":delivery.label(),"request_dispatched":delivery != Delivery::NotSent,
        "remote_received":if delivery == Delivery::RemoteReceived {json!(true)} else {Value::Null},
        "outcome":if delivery == Delivery::NotSent {"not_started"} else {"unknown"},
        "retryable":false,"request_replayed":false,"recovery":recovery}))
}

pub(crate) fn details(message: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(message.strip_prefix(PREFIX)?).ok()?;
    let object = value.as_object()?;
    let mut result = Map::new();
    for key in ["kind", "message", "operation", "request_id", "job_id", "workspace_id", "probe_id", "transfer_id",
        "delivery_state", "request_dispatched", "remote_received", "outcome", "retryable",
        "request_replayed", "recovery"] {
        result.insert(key.into(), object.get(key)?.clone());
    }
    Some(Value::Object(result))
}

fn operations(peer: &Value) -> Result<&[Value], String> {
    if peer["protocol"] != super::process::WIRE_VERSION || peer["negotiated"] != true {
        return Err("Remote process capability negotiation is unavailable".into());
    }
    peer["operations"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "Missing remote operation definitions".into())
}

fn input_schema(tool: &Value) -> Result<&Value, String> {
    let schema = &tool["inputSchema"];
    let properties = schema["properties"].as_object().ok_or("Missing remote parameter definitions")?;
    if schema["type"] != "object"
        || schema["additionalProperties"] != false
        || !properties.values().all(Value::is_object)
        || schema.get("required").is_some_and(|required| {
            !required.as_array().is_some_and(|keys| {
                keys.iter().all(|key| key.as_str().is_some_and(|k| properties.contains_key(k)))
            })
        })
    {
        return Err("Invalid remote operation schema".into());
    }
    Ok(schema)
}

pub fn validate_capabilities(peer: &Value) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    for tool in operations(peer)? {
        let name = tool["name"].as_str().ok_or("Missing remote operation name")?;
        if name.is_empty() || !names.insert(name) {
            return Err("Empty or duplicate remote operation name".into());
        }
        input_schema(tool)?;
    }
    Ok(())
}

pub fn validate_peer(peer: &Value, operation: &str, args: &Map<String, Value>) -> Result<(), String> {
    let mut tools = operations(peer)?.iter().filter(|tool| tool["name"] == operation);
    let tool = tools.next()
        .ok_or_else(|| format!("Remote peer does not support {operation}; no operation was sent"))?;
    if tools.next().is_some() {
        return Err("Ambiguous remote operation definition".into());
    }
    super::catalog::validate(input_schema(tool)?, &Value::Object(args.clone()), "remote arguments")
        .map_err(|e| format!("{e} for {operation}; inspect the negotiated remote schema; no operation was sent"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipts_distinguish_queue_from_remote_acceptance_without_leaking_arguments() {
        let args = json!({"job_id":"same-job","env":[{"name":"KEY","value":"private"}]});
        for delivery in [
            Delivery::NotSent,
            Delivery::Queued,
            Delivery::RemoteReceived,
        ] {
            let error = failure(
                "run_process",
                "request",
                args.as_object().unwrap(),
                delivery,
                FailureKind::Timeout,
                "Deadline expired",
            );
            assert!(!error.contains("private"));
            let detail = details(&error).unwrap();
            assert_eq!(detail["request_dispatched"], delivery != Delivery::NotSent);
            assert_eq!(
                detail["remote_received"],
                if delivery == Delivery::RemoteReceived {
                    json!(true)
                } else {
                    Value::Null
                }
            );
            assert_eq!(detail["job_id"], "same-job");
            assert_eq!(detail["request_id"], "request");
            assert_eq!(detail["retryable"], false);
        }
    }

    #[test]
    fn malformed_or_ambiguous_remote_definitions_do_not_authorize_a_call() {
        let tool = &crate::catalog::lookup("cancel_process").unwrap().definition;
        let args = json!({"session":"test","job_id":"job"});
        let mut peer = json!({"negotiated":true,"protocol":crate::process::WIRE_VERSION});
        for operations in [
            json!([{"name":"cancel_process"}]),
            json!([{"name":"cancel_process","inputSchema":{}}]),
            json!([tool,tool]),
        ] {
            peer["operations"] = operations;
            assert!(validate_capabilities(&peer).is_err());
            assert!(validate_peer(&peer, "cancel_process", args.as_object().unwrap()).is_err());
        }
    }

    #[test]
    fn remote_schema_rejects_unsupported_parameters_and_limits_before_dispatch() {
        let peer = json!({"negotiated":true,"protocol":super::super::process::WIRE_VERSION,
            "operations":[{"name":"read_remote_file","inputSchema":{"type":"object",
                "properties":{"max_bytes":{"type":"integer","maximum":16}},"additionalProperties":false}}]});
        assert!(validate_peer(&peer, "read_remote_file", json!({"max_bytes":16}).as_object().unwrap()).is_ok());
        for args in [json!({"max_bytes":17}), json!({"include_base64":false})] {
            assert!(validate_peer(&peer, "read_remote_file", args.as_object().unwrap()).is_err());
        }
        assert!(validate_peer(&peer, "run_process", &Map::new()).is_err());
        assert!(validate_peer(&json!({}), "run_process", &Map::new()).is_err());
        assert_eq!(timeout("run_process", &Map::new()).as_secs(), 30);
        assert_eq!(timeout("wait_for_process", json!({"timeout_ms":60000}).as_object().unwrap()).as_secs(), 63);
    }

    #[test]
    fn log_read_options_must_match_the_negotiated_schema() {
        let tool = &crate::catalog::lookup("read_process_output")
            .unwrap()
            .definition;
        let mut peer = json!({
            "protocol":crate::process::WIRE_VERSION,"negotiated":true,"operations":[tool]
        });
        let args = json!({
            "session":"original","job_id":"job","stream":"stdout","offset":123,
            "max_bytes":8,"encoding":"utf-8","include_base64":false
        });
        let args = args.as_object().unwrap();
        validate_peer(&peer, "read_process_output", args).unwrap();
        peer["operations"][0]["inputSchema"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("include_base64");
        let error = validate_peer(&peer, "read_process_output", args).unwrap_err();
        assert!(error.contains("include_base64"));
        assert!(error.contains("no operation was sent"));
    }

    #[test]
    fn log_rejections_keep_the_original_request_and_delivery_state() {
        let args = json!({"job_id":"j","include_base64":false});
        let message = "Unknown arguments.include_base64";
        let error = failure(
            "read_process_output",
            "only-request",
            args.as_object().unwrap(),
            Delivery::RemoteReceived,
            FailureKind::RemoteError,
            message,
        );
        let detail = details(&error).unwrap();
        assert_eq!(detail["message"], message);
        assert_eq!(detail["request_id"], "only-request");
        assert_eq!(detail["remote_received"], true);
        assert_eq!(detail["request_replayed"], false);
        assert_eq!(detail["retryable"], false);
    }
}
