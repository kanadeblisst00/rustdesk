use super::*;
use crate::{client::Data, flutter::FlutterSession};
use hbb_common::message_proto::{FileAction, Message, ReadDir};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};

static NEXT_JOB: AtomicI32 = AtomicI32::new(1_000_000_000);

fn local_path_error(path: &Path, operation: &str, error: std::io::Error) -> Value {
    json!({"code":"local_path_error","side":"local","filesystem":"RustDesk MCP controller process","path":path,"operation":operation,"os_error":error.raw_os_error(),"message":error.to_string()})
}

fn preflight(args: &Map<String, Value>) -> Result<Value, Value> {
    let upload = args.get("direction").and_then(Value::as_str) == Some("upload");
    let key = if upload { "source" } else { "destination" };
    let path = PathBuf::from(args.get(key).and_then(Value::as_str).unwrap_or(""));
    if !path.is_absolute() {
        return Err(
            json!({"code":"local_path_error","side":"local","filesystem":"RustDesk MCP controller process","path":path,"message":format!("{key} must be an absolute path on the machine running RustDesk MCP, not an agent/container path on another machine")}),
        );
    }
    let normalized = if upload {
        let metadata =
            std::fs::metadata(&path).map_err(|e| local_path_error(&path, "metadata", e))?;
        if metadata.is_file() {
            std::fs::File::open(&path).map_err(|e| local_path_error(&path, "open", e))?;
        } else if metadata.is_dir() {
            std::fs::read_dir(&path).map_err(|e| local_path_error(&path, "read_dir", e))?;
        } else {
            return Err(
                json!({"code":"local_path_error","side":"local","path":path,"message":"Transfer source must be a file or directory"}),
            );
        }
        std::fs::canonicalize(&path).map_err(|e| local_path_error(&path, "canonicalize", e))?
    } else {
        // Downloads may create nested directories; do not create them during preflight.
        path
    };
    Ok(
        json!({"direction":if upload {"upload"}else{"download"},"local_path":normalized,"remote_path":args[if upload {"destination"}else{"source"}],"local_filesystem":"RustDesk MCP controller process"}),
    )
}

fn page(directory: &Value, offset: usize, limit: usize) -> Result<Value, String> {
    if let Some(error) = directory["error"].as_str() {
        return Err(error.into());
    }
    let entries = directory["entries"]
        .as_array()
        .ok_or("Invalid directory listing")?;
    if offset > entries.len() {
        return Err("Directory offset is out of range".into());
    }
    let mut end = offset;
    let mut bytes = 0;
    for entry in entries.iter().skip(offset).take(limit) {
        let size = entry.to_string().len();
        if bytes + size > 48 * 1024 {
            if end == offset {
                return Err("One directory entry exceeds the 48 KiB page budget".into());
            }
            break;
        }
        bytes += size;
        end += 1;
    }
    Ok(
        json!({"path":directory["path"],"id":directory["id"],"side":"remote","entries":entries[offset..end],"total":entries.len(),"entry_count":entries.len(),"next_offset":if end < entries.len(){Some(end)}else{None}}),
    )
}

pub(super) fn directory_event(state: &SessionState, data: &Value) -> Value {
    let raw = data["value"].as_str().unwrap_or("");
    let directory = if raw.len() > 4 * 1024 * 1024 {
        json!({"error":"Directory listing exceeds 4 MiB cache limit; list a narrower directory"})
    } else {
        serde_json::from_str(raw).unwrap_or_else(|_| json!({"error":"Invalid directory listing"}))
    };
    let event = if data.to_string().len() <= 65536 {
        data.clone()
    } else {
        let mut event = page(&directory, 0, 100).unwrap_or_else(
            |error| json!({"error":error,"path":directory["path"],"side":"remote"}),
        );
        event["paginated"] = json!(true);
        event["is_local"] = json!("false");
        event
    };
    *state.directory.lock().unwrap() = Some(directory);
    event
}

fn same_path(left: &str, right: &str, windows: bool) -> bool {
    if windows {
        left.replace('\\', "/")
            .trim_end_matches('/')
            .eq_ignore_ascii_case(right.replace('\\', "/").trim_end_matches('/'))
    } else {
        left.trim_end_matches('/') == right.trim_end_matches('/')
    }
}

pub(super) fn call(
    id: SessionID,
    s: &FlutterSession,
    state: &SessionState,
    name: &str,
    args: &Map<String, Value>,
) -> ToolResult {
    check_session(s, name)?;
    match name {
        "file_directory" => {
            let directory = state.directory.lock().unwrap();
            page(
                directory
                    .as_ref()
                    .ok_or("No remote directory listing received; call file_list first")?,
                number(args, "offset", 0) as usize,
                number(args, "limit", 100) as usize,
            )
            .map(success)
        }
        "file_list" => list(id, s, state, args),
        "file_transfer" => {
            let metadata = match preflight(args) {
                Ok(metadata) => metadata,
                Err(error) => {
                    return Ok(
                        json!({"content":[{"type":"text","text":error.to_string()}],"structuredContent":{"error":error},"isError":true}),
                    )
                }
            };
            check_session(s, name)?;
            let mut result = send_job(s, state, name, args)?;
            result["paths"] = metadata;
            Ok(success(result))
        }
        "file_create_directory"
        | "file_rename"
        | "file_remove"
        | "file_cancel_job"
        | "file_confirm_override" => send_job(s, state, name, args).map(success),
        _ => Err("Unknown file operation".into()),
    }
}

fn check_session(s: &FlutterSession, name: &str) -> Result<(), String> {
    session::ready(s)?;
    if !s.is_file_transfer() || !*s.server_file_transfer_enabled.read().unwrap() {
        let message = "An authenticated file-transfer session with file permission is required";
        return Err(
            if matches!(name, "file_list" | "file_directory" | "file_transfer") {
                format!("{message}; file_list always lists the REMOTE machine")
            } else {
                message.into()
            },
        );
    }
    Ok(())
}

fn list(
    id: SessionID,
    s: &FlutterSession,
    state: &SessionState,
    args: &Map<String, Value>,
) -> ToolResult {
    let cursor = state.events.cursor();
    *state.directory.lock().unwrap() = None;
    let mut action = FileAction::new();
    action.set_read_dir(ReadDir {
        path: string(args, "path")?.into(),
        include_hidden: flag(args, "include_hidden"),
        ..Default::default()
    });
    let mut msg = Message::new();
    msg.set_file_action(action);
    session::send(s, Data::Message(msg))?;
    let deadline = Instant::now() + Duration::from_millis(number(args, "timeout_ms", 3000) as u64);
    loop {
        session::get(id)?;
        session::ready(s)?;
        if let Some(directory) = state.directory.lock().unwrap().as_ref() {
            if let Some(error) = directory["error"].as_str() {
                return Err(error.into());
            }
            let path = string(args, "path")?;
            let windows =
                s.lc.read()
                    .unwrap()
                    .peer_info
                    .as_ref()
                    .is_some_and(|p| p.platform == "Windows");
            if !path.is_empty()
                && !same_path(directory["path"].as_str().unwrap_or(""), path, windows)
            {
                return Err(format!("Remote directory changed while listing: requested {path}, received {}; retry file_list", directory["path"]));
            }
            let mut result = page(directory, 0, 100)?;
            result["after_cursor"] = json!(cursor);
            result["event_type"] = json!("file_dir");
            result["queued"] = json!(false);
            return Ok(success(result));
        }
        if Instant::now() >= deadline {
            return Ok(success(json!({
                "queued":true, "after_cursor":cursor, "event_type":"file_dir",
                "side":"remote", "path":args["path"], "pending":true
            })));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn send_job(
    s: &FlutterSession,
    state: &SessionState,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let cursor = state.events.cursor();
    let existing = matches!(name, "file_cancel_job" | "file_confirm_override");
    let job = if existing {
        let job = number(args, "job_id", 0) as i32;
        if !state.jobs.lock().unwrap().contains(&job) {
            return Err("Unknown MCP file job".into());
        }
        job
    } else {
        if state.jobs.lock().unwrap().len() >= 256 {
            return Err(
                "Maximum 256 retained MCP file jobs; reconnect to start a new batch".into(),
            );
        }
        NEXT_JOB
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| "File job IDs exhausted")?
    };
    let path = || string(args, "path").map(str::to_owned);
    let data = match name {
        "file_transfer" => Data::SendFiles((
            job,
            hbb_common::fs::JobType::Generic,
            string(args, "source")?.into(),
            string(args, "destination")?.into(),
            0,
            flag(args, "include_hidden"),
            string(args, "direction")? == "download",
        )),
        "file_create_directory" => Data::CreateDir((job, path()?, true)),
        "file_rename" => {
            let new_name = string(args, "new_name")?;
            if new_name.is_empty()
                || new_name == "."
                || new_name == ".."
                || new_name.contains(['/', '\\', '\0'])
            {
                return Err("new_name must be a basename".into());
            }
            Data::RenameFile((job, path()?, new_name.into(), true))
        }
        "file_remove" => {
            if !flag(args, "confirm") {
                return Err("Explicit confirmation required".into());
            }
            Data::RemoveFile((job, path()?, 0, true))
        }
        "file_cancel_job" => Data::CancelJob(job),
        "file_confirm_override" => {
            let file = number(args, "file_num", 0) as i32;
            if state.overwrites.lock().unwrap().get(&(job, file)) != Some(&flag(args, "is_upload"))
            {
                return Err("No matching pending overwrite prompt for this MCP job".into());
            }
            Data::SetConfirmOverrideFile((
                job,
                file,
                flag(args, "overwrite"),
                false,
                flag(args, "is_upload"),
            ))
        }
        _ => return Err("Unknown file operation".into()),
    };
    state.jobs.lock().unwrap().insert(job);
    if let Err(e) = session::send(s, data) {
        if !existing {
            state.jobs.lock().unwrap().remove(&job);
        }
        return Err(e);
    }
    if name == "file_confirm_override" {
        state
            .overwrites
            .lock()
            .unwrap()
            .remove(&(job, number(args, "file_num", 0) as i32));
    } else if name == "file_cancel_job" {
        state
            .overwrites
            .lock()
            .unwrap()
            .retain(|(id, _), _| *id != job);
    }
    state
        .events
        .push("tool_queued", json!({"tool":name,"job_id":job}));
    Ok(json!({"queued":true,"job_id":job,"after_cursor":cursor}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_pages_preserve_byte_budget_and_end_cursor() {
        let entry = json!({"name":"x".repeat(26000)});
        let directory = json!({"path":"dir", "entries":[entry,entry]});
        let first = page(&directory, 0, 100).unwrap();
        assert_eq!(first["next_offset"], 1);
        assert_eq!(first["entries"].as_array().unwrap().len(), 1);
        assert_eq!(first["total"], 2);
        assert_eq!(first["side"], "remote");
        assert!(page(&directory, 1, 100).unwrap()["next_offset"].is_null());
        assert_eq!(page(&directory, 2, 100).unwrap()["entries"], json!([]));
        assert!(page(&directory, 3, 100).is_err());
        assert!(page(&json!({"entries":["x".repeat(48*1024)]}), 0, 1).is_err());
        assert_eq!(
            page(&json!({"error":"denied"}), 0, 1).unwrap_err(),
            "denied"
        );
    }

    #[test]
    fn missing_upload_identifies_controller_path_and_errno() {
        let path = std::env::temp_dir().join(format!("mcp-missing-{}", SessionID::new_v4()));
        let args = json!({"direction":"upload","source":path,"destination":"C:\\temp\\upload"});
        let error = preflight(args.as_object().unwrap()).unwrap_err();
        assert_eq!(error["side"], "local");
        assert_eq!(error["path"], json!(path));
        assert!(error["os_error"].is_number());
    }

    #[test]
    fn real_local_file_is_accepted_and_large_remote_directory_is_paged() {
        let args = json!({"direction":"upload","source":std::env::current_exe().unwrap(),"destination":"C:\\temp\\upload"});
        assert!(preflight(args.as_object().unwrap()).is_ok());
        let entries: Vec<_> = (0..2000)
            .map(|i| json!({"name":format!("file-{i}-{}", "x".repeat(200))}))
            .collect();
        let directory = json!({"path":"C:\\temp","entries":entries});
        let state = SessionState::default();
        let event = directory_event(&state, &json!({"value":directory.to_string()}));
        assert_eq!(event["entry_count"], 2000);
        assert!(event.to_string().len() < 65536);
        let mut offset = 0;
        while offset < 2000 {
            let result = page(&directory, offset, 500).unwrap();
            let count = result["entries"].as_array().unwrap().len();
            assert!(count > 0);
            assert_eq!(result["entries"][0], entries[offset]);
            offset += count;
            assert!(result.to_string().len() < 65536);
        }
        assert!(same_path("C:\\temp\\", "c:/temp", true));
        assert!(!same_path("/tmp/A", "/tmp/a", false));
    }
}
