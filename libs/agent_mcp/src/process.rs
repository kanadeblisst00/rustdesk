use crate::catalog::{Access, Definition, Route};
use serde_json::{json, Map, Value};

pub const WIRE_FIELD: u32 = 50002;
pub const WIRE_VERSION: &str = "rustdesk-process/1";
pub const MAX_WIRE_BYTES: usize = 1024 * 1024;

pub fn dependency_policy() -> Value {
    json!({
        "project_libraries":"agent_may_install_for_authorized_task",
        "virtual_environments":"agent_may_create_using_existing_tools",
        "conda_environment_python":"allowed_using_existing_conda",
        "missing_software":"notify_user_to_install_or_explicitly_authorize_agent",
        "software_examples":["standalone Python","Conda","Git","compiler","SDK","browser"],
        "preferred_scope":"isolated_project_environment",
        "verify_before_installing":true,
        "verify_after_installing":true,
        "enforcement":"agent_guidance_not_command_sandbox"
    })
}

pub(crate) fn id_schema() -> Value {
    json!({"type":"string","minLength":1,"maxLength":64})
}

pub(crate) fn session_tool(
    name: &str,
    description: &str,
    read: bool,
    mut properties: Map<String, Value>,
    mut required: Vec<&str>,
) -> Definition {
    properties.insert(
        "session".into(),
        json!({"type":"string","minLength":1,"maxLength":36}),
    );
    if !required.contains(&"session") {
        required.push("session");
    }
    Definition::new(
        name,
        description,
        read,
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
    )
}

pub(crate) fn command_properties() -> Map<String, Value> {
    let mut properties = command_spec_properties();
    properties.insert("wait_ms".into(),json!({"type":"integer","minimum":0,"maximum":15000,"default":0,"description":"Wait after launch for completion. Returns the same job_id on expiry without cancellation. A completed job includes up to 16 KiB per stream. Changing wait_ms never starts a second command."}));
    properties
}

fn command_spec_properties() -> Map<String, Value> {
    let id = id_schema();
    let mut properties = json!({"job_id":id,"executable":{"type":"string","minLength":1,"maxLength":32768},"args":{"type":"array","maxItems":256,"items":{"type":"string","maxLength":32768}},"cwd":{"type":"string","minLength":1,"maxLength":32768},"env":{"type":"array","maxItems":128,"items":{"type":"object","properties":{"name":{"type":"string","minLength":1,"maxLength":256},"value":{"type":"string","maxLength":32768}},"required":["name","value"],"additionalProperties":false}},"timeout_ms":{"type":"integer","minimum":100,"maximum":86400000},"max_log_bytes":{"type":"integer","minimum":1024,"maximum":268435456}})
        .as_object().cloned().unwrap_or_default();
    properties.insert("producer_encoding_hint".into(),json!({"type":"string","enum":["unknown","utf-8","oem","cp936","base64"],"description":"Caller-declared producer encoding recorded for diagnosis. Does not change producer bytes or force the read-side decoder; it is not automatic encoding detection."}));
    properties.insert("retain_logs".into(), json!({"type":"boolean","default":true,"description":"False drains stdout/stderr/setup without storing their content. State and request metadata (including args/env) remain for idempotency; remove completed jobs to delete those too. Existing output byte limits and termination policy still apply."}));
    properties.insert("log_limit_policy".into(), json!({"type":"string","enum":["truncate","terminate","head_tail"],"default":"truncate","description":"At max_log_bytes per stream, default truncate keeps the captured prefix and drains/discards further output while the command continues. Status reports logs_truncated independently of exit_code/success. Select head_tail to keep a bounded prefix and rotating tail with original byte offsets, explicit gap/ranges and eof. Explicit terminate kills the process tree and reports log_limit only if the limit triggered termination. Does not change environment_script's separate safety limit."}));
    properties.insert("environment_script".into(), json!({"type":"object","properties":{"path":{"type":"string","minLength":1,"maxLength":4096},"args":{"type":"array","maxItems":32,"items":{"type":"string","maxLength":4096}},"timeout_ms":{"type":"integer","minimum":100,"maximum":120000}},"required":["path"],"additionalProperties":false,"description":"Windows only: run an absolute .bat/.cmd setup script (e.g. vcvars64.bat), capture its Unicode environment in memory, then launch executable/args normally. Setup inherits the authorized user environment; env/unset_env apply after capture. Setup has a separate timeout (default 120 seconds) and the main command keeps timeout_ms. Setup failure/cancellation never launches the command. Quotes, %, !, ^ and control characters in setup path/args are rejected rather than reinterpreted by CALL. Read setup output with stream:setup."}));
    properties.insert("unset_env".into(), json!({"type":"array","maxItems":128,"items":{"type":"string","minLength":1,"maxLength":256},"description":"Remove inherited variables. env values may be empty strings; empty and absent are different."}));
    properties.insert("shell".into(), json!({"type":"string","enum":["none","cmd","powershell"],"description":"Default none preserves direct argv. Windows cmd/powershell require executable to name that shell and exactly one args entry containing the script, without /c or -Command wrappers. PowerShell defaults to NoProfile/NonInteractive, ProgressPreference=SilentlyContinue and ErrorActionPreference=Stop. Unless the script exits explicitly, the last native exit code is propagated. Use exit 0 after intentionally handling a nonzero native result."}));
    properties
}

pub(crate) fn definitions() -> Vec<Definition> {
    let id = id_schema();
    let mut result = vec![session_tool(
        "run_process",
        "Start a durable command on an authenticated terminal session. Both peers need an mcp build. shell defaults to none: executable/args are passed directly using OS argv conventions. Select shell cmd/powershell explicitly for Windows script syntax. Default timeout is one hour; maximum 24 hours. Supply a unique job_id and reuse it after uncertain replies; conflicting reuse fails. Returns durable job state. Optional wait_ms can also return completion and bounded output. Logs and environment overrides are stored on the remote machine. Jobs survive connection closure. When the main command exits, all descendants are cleaned up, including Start-Process children; run the long-lived command directly.",
        false,
        command_properties(),
        vec!["job_id", "executable", "cwd"],
    )];
    for (name, description, read, properties, required) in [
        ("get_process_status", "Read durable command state, exit code, timestamps, log sizes, execution identity, failure_stage, API/OS failure details and termination_requested/reason. Startup failures have no command exit code; Windows exit_code_hex preserves the unsigned bit pattern. Use read_process_output tail_lines or recover_processes for recent logs. A stale worker reports unknown, never success; no PID-based automatic rerun or kill.", true, json!({"job_id":id}), vec!["job_id"]),
        ("reconcile_process", "Reconcile one unknown Windows job using the recorded worker/command creation identities and named job objects. Requires proof the worker and contained trees ended; stale time, PID absence alone, legacy/missing evidence or access denied never release capacity. Preserves original state and logs, records failed/failure_stage:worker_lost with execution_outcome:unknown and success:null when the exit result is lost. Never kills or replays a command. Query the same ID after an uncertain reply.", false, json!({"job_id":id}), vec!["job_id"]),
        ("wait_for_process", "Wait up to 60 seconds for job completion, state/phase change or new log bytes. Returns the durable job and bounded incremental stdout/stderr/setup pages; reuse each next_offset. A wait timeout does not terminate the job. Completed jobs can still have unread log pages (check eof). Survives session replacement when queried with the same job_id.", true, json!({"job_id":id,"timeout_ms":{"type":"integer","minimum":0,"maximum":60000},"stdout_offset":{"type":"integer","minimum":0,"maximum":9007199254740991i64},"stderr_offset":{"type":"integer","minimum":0,"maximum":9007199254740991i64},"setup_offset":{"type":"integer","minimum":0,"maximum":9007199254740991i64},"after_state":{"type":"string","maxLength":64},"after_phase":{"type":"string","maxLength":64},"max_bytes":{"type":"integer","minimum":1,"maximum":32768},"encoding":{"type":"string","enum":["auto","utf-8","oem","cp936","base64"]}}), vec!["job_id"]),
        ("extend_process_timeout", "Extend a starting/running durable job's total timeout from its start (maximum 24 hours). Does not rerun or resume a terminated job. Query timeout_ms until the worker applies the request; an uncertain/late reply is not proof of extension. Default jobs already allow one hour. Expiry terminates the process tree; partial artifacts do not imply command success.", false, json!({"job_id":id,"timeout_ms":{"type":"integer","minimum":100,"maximum":86400000}}), vec!["job_id","timeout_ms"]),
        ("list_processes", "List this remote OS user's retained command jobs after reconnect. Does not return command arguments or environment secrets.", true, json!({}), vec![]),
        ("read_process_output", "Read stdout or stderr from disk by byte offset. data_base64 is authoritative for split/non-UTF-8 bytes. Original text is preserved; presentation.text adds a bounded ANSI-cleaned/CLIXML view, separating PowerShell streams and filtering progress. If presentation.error is present use original bytes; partial CLIXML requires joining adjacent chunks. Output may still grow until the job is terminal.", true,
            json!({"job_id":id,"stream":{"type":"string","enum":["stdout","stderr"]},"offset":{"type":"integer","minimum":0,"maximum":9007199254740991i64},"max_bytes":{"type":"integer","minimum":1,"maximum":65536}}), vec!["job_id","stream"]),
        ("cancel_process", "Request cancellation of a command and its process group/job object. Query status until terminal; requesting cancellation is not confirmation. Does not use a possibly recycled PID.", false, json!({"job_id":id}), vec!["job_id"]),
        ("remove_process", "Remove one completed command's retained state and logs. Active or unknown jobs cannot be removed through this tool.", false, json!({"job_id":id}), vec!["job_id"]),
        ("remove_processes", "Remove an explicit batch of completed jobs and their retained logs. Returns a result per job; active/unknown/missing jobs are preserved and reported individually. Use list_processes to select job IDs before deletion.", false, json!({"job_ids":{"type":"array","minItems":1,"maxItems":64,"items":id}}), vec!["job_ids"]),
        ("read_remote_file", "Read a bounded regular file on the authenticated terminal peer under its OS identity. No shell execution or retained job. Absolute path, byte offset or tail_lines; max 64 KiB. File can change between reads. Filter/redact sensitive logs on the remote machine before retrieving them.", true, json!({"path":{"type":"string","minLength":1,"maxLength":32768},"offset":{"type":"integer","minimum":0,"maximum":9007199254740991i64},"max_bytes":{"type":"integer","minimum":1,"maximum":65536}}), vec!["path"]),
        ("get_environment", "Inspect the authenticated terminal user's remote OS/architecture, CPU count, selected environment variables, disk space and executable paths. Does not execute version/import checks or install dependencies. Windows uses the authenticated terminal identity: its logon-token environment when available, otherwise the authorized terminal process environment. Standard Windows system tool directories are appended to PATH before explicit command overrides. Windows user.privileges.elevated reports the authorized token elevation, or null with an error if unobservable. No automatic elevation. GUI environment variables do not prove a usable interactive desktop.", true, json!({"path":{"type":"string","minLength":1,"maxLength":32768},"executables":{"type":"array","maxItems":32,"items":{"type":"string","minLength":1,"maxLength":64}}}), vec![]),
        ("probe_environment", "Start up to four explicit, durable version probes under the SAME authorized terminal OS identity. Fixed version argv only; no imports, installation, source builds or arbitrary command arguments. Each probe has a stable job_id derived from probe_id, a 5-second process-tree timeout and bounded retained logs. Query those jobs for actual exit codes and output; a discovered path alone is not a usable toolchain. Reuse probe_id after an uncertain reply. Unsupported/bootstrap-prone wrappers require an explicit project-specific run_process probe.", false, json!({"probe_id":{"type":"string","minLength":1,"maxLength":40},"executables":{"type":"array","minItems":1,"maxItems":4,"items":{"type":"string","minLength":1,"maxLength":32}}}), vec!["probe_id","executables"]),
    ] {
        let mut properties = properties.as_object().cloned().unwrap_or_default();
        if matches!(name, "read_process_output" | "wait_for_process" | "read_remote_file") {
            properties.insert("include_base64".into(), json!({"type":"boolean","default":name=="read_remote_file","description":"Set true for raw bytes alongside decoded output. Defaults false for process logs and true for file reads. Undecodable, ambiguous, split or explicitly base64 output always preserves raw bytes."}));
        }
        if matches!(name, "read_process_output" | "wait_for_process") {
            properties.insert("compact".into(),json!({"type":"boolean","default":false,"description":"For complete CLIXML omit duplicate XML and records when presentation.text is lossless within the preview limit. Raw logs remain readable at the same offsets."}));
        }
        if name == "wait_for_process" {
            properties.insert("tail_lines".into(), json!({"type":"integer","minimum":1,"maximum":1000,"description":"Return only the last N lines per stream within max_bytes. Stream offsets still control the wait condition; returned next_offset remains a byte cursor. Older output is intentionally omitted."}));
        }
        if name == "read_process_output" {
            properties.insert("stream".into(), json!({"type":"string","enum":["stdout","stderr","setup"]}));
            properties.insert("encoding".into(), json!({"type":"string","enum":["auto","utf-8","oem","cp936","base64"],"description":"Default auto compares strict UTF-8 and Windows OEM; ambiguous bytes return text:null instead of guessing. Explicit cp936 selects GBK. Failed decoding returns text:null; byte offsets and data_base64 remain authoritative. A chunk may split a multibyte character."}));
            properties.insert("tail_lines".into(), json!({"type":"integer","minimum":1,"maximum":1000,"description":"Read the last N LF-delimited lines within max_bytes (default 64 KiB). Mutually exclusive with offset. truncated_start means the byte limit cut the requested tail; continue using byte offsets for full logs."}));
        }
        if name == "read_remote_file" {
            properties.insert("missing_ok".into(), json!({"type":"boolean","default":false,"description":"Only for optional files: NotFound returns exists:false without content. Default missing files remain errors with path, operation stage and OS error kind. Permission, type and other errors are never suppressed."}));
            properties.insert("encoding".into(), json!({"type":"string","enum":["auto","utf-8","oem","cp936","base64"]}));
            properties.insert("tail_lines".into(), json!({"type":"integer","minimum":1,"maximum":1000}));
        }
        if name == "get_environment" {
            properties.insert("required_paths".into(),json!({"type":"array","maxItems":32,"items":{"type":"object","properties":{
                "id":{"type":"string","minLength":1,"maxLength":64},"path":{"type":"string","minLength":1,"maxLength":32768},
                "kind":{"type":"string","enum":["file","directory"]}},"required":["id","path","kind"],"additionalProperties":false},
                "description":"Report existence/type by id only; never read contents of deployment configurations."}));
        }
        result.push(session_tool(name, description, read, properties, required));
    }
    result
}

pub(crate) fn recovery_tool() -> Definition {
    let id = id_schema();
    Definition {
        access: Access::Write,
        public: json!({"name":"recover_processes","description":"Find retained jobs by device_id, using its authenticated terminal OS identity. By default opens a headless terminal connection or reconnects a disconnected transport once; authentication/2FA/approval is never bypassed. Does not submit/replay/cancel commands. Optional job_id returns its status and recent bounded logs. reconnect:false only uses an existing session. Returns connection and observation separately; unavailable remote state is never reported as job failure.","inputSchema":{"type":"object","properties":{"device_id":{"type":"string","minLength":1,"maxLength":256},"job_id":id,"reconnect":{"type":"boolean"},"force_relay":{"type":"boolean"},"timeout_ms":{"type":"integer","minimum":100,"maximum":30000}},"required":["device_id"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":false,"openWorldHint":true}}),
    }
}

pub fn tools() -> Vec<Value> {
    crate::catalog::definitions()
        .iter()
        .filter(|t| matches!(t.route, Route::Process | Route::Recovery))
        .map(|t| t.definition.clone())
        .collect()
}

pub fn is_tool(name: &str) -> bool {
    crate::catalog::lookup(name)
        .is_some_and(|t| matches!(t.route, Route::Process | Route::Workspace))
}

pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn validate_command_spec(spec: &Value) -> Result<(), String> {
    static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    let schema = SCHEMA.get_or_init(|| {
        json!({
            "type":"object","properties":command_spec_properties(),
            "required":["job_id","executable","cwd"],"additionalProperties":false
        })
    });
    crate::catalog::validate(schema, spec, "arguments")?;
    validate_semantics("run_process", spec)
}

pub fn validate_peer_operation(operation: &str, arguments: &Value) -> Result<(), String> {
    if operation != "get_process_capabilities"
        && (!is_tool(operation) || (!cfg!(windows) && operation == "reconcile_process"))
    {
        return Err("Unknown process operation".into());
    }
    validate(operation, arguments)
}

pub fn validate(operation: &str, arguments: &Value) -> Result<(), String> {
    if operation == "get_process_capabilities" {
        return crate::catalog::validate(&json!({"type":"object","properties":{
            "session":{"type":"string","minLength":1,"maxLength":36}},
            "required":["session"],"additionalProperties":false}), arguments, "arguments");
    }
    let tool = crate::catalog::lookup(operation)
        .filter(|t| matches!(t.route, Route::Process | Route::Workspace | Route::Recovery))
        .ok_or("Unknown process operation")?;
    crate::catalog::validate(&tool.definition["inputSchema"], arguments, "arguments")?;
    validate_semantics(operation, arguments)
}

fn validate_semantics(operation: &str, arguments: &Value) -> Result<(), String> {
    if matches!(operation, "read_process_output" | "read_remote_file")
        && arguments.get("tail_lines").is_some()
        && arguments.get("offset").is_some()
    {
        return Err("tail_lines and offset are mutually exclusive".into());
    }
    if operation == "remove_processes" {
        for id in arguments["job_ids"].as_array().ok_or("Missing job_ids")? {
            if !id.as_str().is_some_and(valid_id) {
                return Err("Invalid job_id in job_ids".into());
            }
        }
    }
    if let Some(id) = arguments.get("workspace_id").and_then(Value::as_str) {
        if !valid_id(id) {
            return Err("Invalid workspace_id".into());
        }
    }
    if let Some(id) = arguments.get("job_id").and_then(Value::as_str) {
        if !valid_id(id) {
            return Err("job_id must contain only ASCII letters, digits, _ and -".into());
        }
    }
    if operation == "run_process" {
        if let Some(setup) = arguments.get("environment_script") {
            let path = setup["path"]
                .as_str()
                .ok_or("Missing environment_script.path")?;
            let lower = path.to_ascii_lowercase();
            if !(lower.ends_with(".bat") || lower.ends_with(".cmd")) {
                return Err("environment_script.path must name a .bat or .cmd file".into());
            }
            for value in std::iter::once(path).chain(
                setup["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            ) {
                if value
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '"' | '%' | '!' | '^'))
                {
                    return Err("environment_script path/args cannot contain quotes, %, !, ^ or control characters; use direct argv for literal program arguments".into());
                }
            }
        }
        for key in ["executable", "cwd"] {
            if arguments[key].as_str().is_some_and(|v| v.contains('\0')) {
                return Err(format!("{key} contains NUL"));
            }
        }
        if !std::path::Path::new(arguments["cwd"].as_str().unwrap_or("")).is_absolute() {
            return Err("cwd must be an absolute remote path".into());
        }
        if let Some(args) = arguments["args"].as_array() {
            if args
                .iter()
                .any(|a| a.as_str().is_some_and(|s| s.contains('\0')))
            {
                return Err("Argument contains NUL".into());
            }
        }
        let mut names = std::collections::HashSet::new();
        if let Some(env) = arguments["env"].as_array() {
            for entry in env {
                let name = entry["name"].as_str().ok_or("Invalid environment name")?;
                if name.contains(['=', '\0'])
                    || !names.insert(name.to_ascii_uppercase())
                    || entry["value"].as_str().is_some_and(|v| v.contains('\0'))
                {
                    return Err("Invalid or duplicate environment override".into());
                }
            }
        }
        if let Some(unset) = arguments["unset_env"].as_array() {
            for name in unset {
                let name = name.as_str().ok_or("Invalid environment name")?;
                if name.contains(['=', '\0']) || !names.insert(name.to_ascii_uppercase()) {
                    return Err("Invalid, duplicate or conflicting unset_env name".into());
                }
            }
        }
        if matches!(arguments["shell"].as_str(), Some("cmd" | "powershell")) {
            let shell = arguments["shell"].as_str().unwrap_or("");
            let executable = arguments["executable"].as_str().unwrap_or("");
            let basename = executable
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if basename != shell && basename != format!("{shell}.exe") {
                return Err(
                    "executable must name the selected cmd.exe or powershell.exe shell".into(),
                );
            }
            if arguments["args"]
                .as_array()
                .map_or(true, |args| args.len() != 1)
            {
                return Err("shell requires exactly one args entry containing the script".into());
            }
        }
    }
    Ok(())
}
