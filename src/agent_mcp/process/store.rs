use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) fn read_json(path: &Path) -> Result<Value, String> {
    let file = File::open(path).map_err(|e| format!("Read {}: {e}", path.display()))?;
    if file.metadata().map_err(|e| e.to_string())?.len() > 1024 * 1024 {
        return Err("Job record exceeds 1 MiB".into());
    }
    serde_json::from_reader(file).map_err(|e| format!("Invalid job record: {e}"))
}

enum RecordPolicy {
    Standard,
    JobRecord,
}

pub(super) fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    write_record_atomic(path, value, RecordPolicy::Standard)
        .map_err(super::diagnostics::Failure::into_message)
}

pub(super) fn write_json_detailed(path: &Path, value: &Value) -> Result<(), super::diagnostics::Failure> {
    write_record_atomic(path, value, RecordPolicy::JobRecord)
}

fn write_record_atomic(
    path: &Path,
    value: &Value,
    policy: RecordPolicy,
) -> Result<(), super::diagnostics::Failure> {
    use super::diagnostics::Failure;
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary).map_err(|e| Failure::io("create_job_record", e).target(temporary.display()))?;
    let result = (|| {
        let data = serde_json::to_vec(value).map_err(|e| Failure::message("serialize_job_record", e).target(path.display()))?;
        file.write_all(&data).map_err(|e| Failure::io("write_job_record", e).target(temporary.display()))?;
        file.sync_all().map_err(|e| Failure::io("sync_job_record", e).target(temporary.display()))?;
        drop(file);
        if matches!(policy, RecordPolicy::Standard) {
            return super::platform::replace(&temporary, path)
                .map_err(|e| Failure::message("replace_record", e).target(path.display()));
        }
        #[cfg(windows)]
        return super::platform::replace_job_record(&temporary, path);
        #[cfg(not(windows))]
        std::fs::rename(&temporary, path).map_err(|e| Failure::io("rename_job_record", e).target(path.display()))
    })();
    if result.is_err() {
        if let Err(e) = fs::remove_file(&temporary) {
            hbb_common::log::debug!("Remove incomplete job record: {e}");
        }
    }
    result
}

pub(super) fn private_dir(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|e| e.to_string())?;
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("Job directory must be a real directory".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { hbb_common::libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err("Job directory must be owned by the executing user with mode 0700".into());
        }
    }
    Ok(())
}

pub(super) fn durable_fields(args: &Value) -> Result<Value, String> {
    let mut spec = args.clone();
    let fields = spec.as_object_mut().ok_or("Invalid arguments")?;
    // Transport and observation options cannot change a job or bundle's identity.
    fields.remove("session");
    fields.remove("wait_ms");
    Ok(spec)
}

pub(super) fn terminal(state: &Value) -> bool {
    matches!(
        state["state"].as_str(),
        Some("exited" | "failed" | "cancelled" | "timed_out" | "log_limit")
    )
}

pub(super) struct Store {
    pub root: PathBuf,
}

static TIMEOUT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Store {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        private_dir(&root)?;
        Ok(Self { root })
    }

    pub fn directory(&self, id: &str) -> Result<PathBuf, String> {
        if !rustdesk_agent_mcp::process::valid_id(id) {
            return Err("Invalid job_id".into());
        }
        let mut path = self.root.join(id);
        let missing = match fs::symlink_metadata(&path) {
            Ok(_) => false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => return Err(e.to_string()),
        };
        if missing {
            let archive = super::retention::archive_root(&self.root)?;
            if archive.try_exists().map_err(|e|e.to_string())? {
                private_dir(archive.parent().ok_or("Missing archive parent")?)?;
                private_dir(&archive)?;
                let candidate = archive.join(id);
                if candidate.try_exists().map_err(|e|e.to_string())? { path = candidate; }
            }
        }
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err("Invalid job directory".into());
            }
        }
        Ok(path)
    }

    pub fn status(&self, id: &str) -> Result<Value, String> {
        self.observe(id).map(|(job, _)| job)
    }

    pub(super) fn observe(&self, id: &str) -> Result<(Value, Logs), String> {
        #[cfg(test)]
        super::tests::STATUS_READS.with(|count| count.set(count.get() + 1));
        let dir = self.directory(id)?;
        let archived = dir.parent() != Some(self.root.as_path());
        let mut state = if dir.join("result.json").try_exists().map_err(|e| e.to_string())? {
            let result = read_json(&dir.join("result.json"))?;
            if !terminal(&result) || result["job_id"] != id {
                return Err("Invalid final job record".into());
            }
            result
        } else {
            super::recovery_record::read_state(&dir)?
        };
        if state["job_id"] != id {
            return Err("Unexpected job identity".into());
        }
        state["last_known_state"] = state["state"].clone();
        state["archived"] = json!(archived);
        state["observed_at_ms"] = json!(now());
        state["heartbeat_age_ms"] = json!(now().saturating_sub(state["updated_at_ms"].as_u64().unwrap_or(0)));
        super::worker_record::annotate(&dir,id,&mut state);
        if !terminal(&state)
            && now().saturating_sub(state["updated_at_ms"].as_u64().unwrap_or(0)) > 30_000
        {
            state["state"] = json!("unknown");
            state["error"] = json!("Worker heartbeat is stale; outcome unknown. Inspect the remote machine; do not rerun automatically.");
        }
        let logs = Logs::capture(dir, &state)?;
        let dir = &logs.dir;
        for (stream, log) in STREAMS.into_iter().zip(&logs.streams) {
            state[format!("{stream}_bytes")] = json!(log.file.as_ref().map_or(0, LogMetadata::len));
            if let Some(bounds) = &log.tail {
                state[format!("{stream}_bytes")] = bounds["total_bytes"].clone();
                state[format!("{stream}_retained_ranges")] = json!([[0,bounds["prefix_bytes"]],
                    [bounds["tail_offset"],bounds["total_bytes"]]]);
            }
        }
        state["log_paths"] =
            json!({"stdout":dir.join("stdout.log"),"stderr":dir.join("stderr.log")});
        if dir.join("setup.log").exists() {
            state["log_paths"]["setup"] = json!(dir.join("setup.log"));
        }
        state["poll_after_ms"] = json!(if terminal(&state) { 0 } else { 1000 });
        if let Some(created) = state["created_at_ms"].as_u64() {
            state["total_elapsed_ms"] = json!(state["finished_at_ms"].as_u64().unwrap_or_else(now).saturating_sub(created));
        }
        if let Some(started) = state["started_at_ms"].as_u64() {
            let end = state["finished_at_ms"].as_u64().unwrap_or_else(now);
            let elapsed = end.saturating_sub(started);
            state["elapsed_ms"] = json!(elapsed);
            if let Some(timeout) = state["timeout_ms"].as_u64() {
                state["remaining_timeout_ms"] = json!(if terminal(&state) {
                    0
                } else {
                    timeout.saturating_sub(elapsed)
                });
            }
        }
        Ok((state, logs))
    }

    pub fn list(&self) -> Result<Value, String> {
        let mut jobs = Vec::new();
        for entry in fs::read_dir(&self.root).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_name() == ".workspaces" || entry.file_name() == ".recovery" {
                continue;
            }
            if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                let id = entry.file_name().to_string_lossy().into_owned();
                jobs.push(match self.status(&id) {
                    Ok(state) => state,
                    Err(error) => json!({"job_id":id,"state":"unknown","error":error}),
                });
            }
            if jobs.len() > 256 {
                return Err("Job store exceeds 256 records; remove completed records".into());
            }
        }
        for id in super::recovery_record::missing_jobs(&self.root)? {
            jobs.push(self.status(&id)?);
            if jobs.len() > 256 { return Err("Job store exceeds 256 records; preserve unknown jobs".into()); }
        }
        jobs.sort_by_key(|j| j["job_id"].as_str().unwrap_or("").to_owned());
        Ok(json!({"capacity":super::retention::capacity(&jobs),"jobs":jobs,"storage_path":self.root}))
    }

    pub fn create(
        &self,
        arguments: &Value,
        launch: impl FnOnce(&Path) -> Result<(), super::diagnostics::Failure>,
    ) -> Result<Value, String> {
        let id = arguments["job_id"].as_str().ok_or("Missing job_id")?;
        let dir = self.directory(id)?;
        let spec = durable_fields(arguments)?;
        if dir.exists() {
            if read_json(&dir.join("request.json"))? != spec {
                return Err(
                    "job_id already exists with different parameters; choose a new ID".into(),
                );
            }
            return self.status(id);
        }
        if super::recovery_record::exists(&dir)? {
            return Err("Original job directory is missing; query/reconcile the SAME job ID, never replay it".into());
        }
        let existing = self.list()?;
        let prior = existing["jobs"].as_array().ok_or("Invalid job store")?;
        super::retention::reclaim(self, prior)?;
        let existing = self.list()?;
        let jobs = existing["jobs"].as_array().ok_or("Invalid job store")?;
        if jobs.len() >= 256 || jobs.iter().filter(|j| !terminal(j)).count() >= 16 {
            return Err(format!("Job limit reached: {}; archive confirmed completed jobs older than 24h; preserve unknown jobs and diagnostics. Archive directory: {}",super::retention::capacity(jobs),super::retention::archive_root(&self.root)?.display()));
        }
        // This is also the cross-connection idempotency claim. Never relaunch an existing directory.
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&dir)
            .map_err(|e| format!("Claim job_id: {e}; query the ID before retrying"))?;
        write_json(&dir.join("request.json"), &spec)?;
        let mut state = json!({"job_id":id,"state":"starting","created_at_ms":now(),"updated_at_ms":now(),"exit_code":null,"success":null});
        state["timeout_ms"] = json!(arguments["timeout_ms"].as_u64().unwrap_or(3_600_000));
        state["timeout_policy"] = json!("terminate_process_tree");
        state["log_limit_policy"] = json!(arguments["log_limit_policy"].as_str().unwrap_or("truncate"));
        state["logs_truncated"] = json!(false);
        state["logs_retained"] = json!(arguments["retain_logs"].as_bool().unwrap_or(true));
        state["producer_encoding_hint"] = json!(arguments["producer_encoding_hint"].as_str().unwrap_or("unknown"));
        write_json(&dir.join("state.json"), &state)?;
        #[cfg(windows)]
        super::recovery_record::checkpoint(&dir, &state)?;
        if let Err(error) = launch(&dir) {
            let error = error.record(&mut state);
            state["failure_stage"] = json!("worker_launch");
            state["termination_reason"] = json!("launch_failure");
            state["termination_requested"] = json!(false);
            state["state"] = json!("failed");
            state["error"] = json!(error);
            state["success"] = json!(false);
            state["finished_at_ms"] = json!(now());
            write_json(&dir.join("state.json"), &state)?;
        }
        self.status(id)
    }

    pub fn call(&self, operation: &str, args: &Value) -> Result<Value, String> {
        if operation == "list_processes" {
            return self.list();
        }
        if operation == "reconcile_process" {
            return super::reconcile::call(self, args);
        }
        if operation == "wait_for_process" {
            return super::wait::call(self, args);
        }
        if operation == "remove_processes" {
            let ids = args["job_ids"].as_array().ok_or("Missing job_ids")?;
            let mut results = Vec::new();
            for id in ids {
                results.push(match self.call("remove_process", &json!({"job_id":id})) {
                    Ok(result) => result,
                    Err(error) => json!({"job_id":id,"removed":false,"error":error}),
                });
            }
            return Ok(json!({"results":results}));
        }
        let id = args["job_id"].as_str().ok_or("Missing job_id")?;
        let (state, logs) = self.observe(id)?;
        let dir = &logs.dir;
        match operation {
            "get_process_status" => Ok(state),
            "extend_process_timeout" => {
                let _lock = TIMEOUT_LOCK.lock().unwrap();
                let state = self.status(id)?;
                if !matches!(state["state"].as_str(), Some("starting" | "running")) {
                    return Err("Only starting/running jobs can be extended; a timed_out job has already been terminated".into());
                }
                let requested = args["timeout_ms"].as_u64().ok_or("Missing timeout_ms")?;
                let previous = if dir.join("timeout.json").exists() {
                    read_json(&dir.join("timeout.json"))?["timeout_ms"]
                        .as_u64()
                        .unwrap_or(0)
                } else {
                    0
                };
                if !(100..=86_400_000).contains(&requested)
                    || requested < previous.max(state["timeout_ms"].as_u64().unwrap_or(3_600_000))
                {
                    return Err("Timeout extension cannot shorten the current/requested timeout and must be at most 24 hours".into());
                }
                write_json(&dir.join("timeout.json"), &json!({"timeout_ms":requested}))?;
                let current = self.status(id)?;
                let applied = current["timeout_ms"]
                    .as_u64()
                    .is_some_and(|effective| effective >= requested);
                Ok(
                    json!({"job":current,"requested_timeout_ms":requested,"applied":applied,"note":"Query timeout_ms to confirm the worker applied the extension; a job may finish before the request is observed"}),
                )
            }
            "cancel_process" => {
                if !terminal(&state) {
                    write_json(&dir.join("cancel.json"), &json!({"requested_at_ms":now()}))?;
                }
                Ok(json!({"job":state,"cancel_requested":!terminal(&state)}))
            }
            "remove_process" => {
                if !terminal(&state) {
                    return Err("Only completed jobs can be removed".into());
                }
                fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
                Ok(json!({"job_id":id,"removed":true}))
            }
            "read_process_output" => read_log_page(&logs, &state, args),
            _ => Err("Unknown process operation".into()),
        }
    }
}

const STREAMS: [&str; 3] = ["stdout", "stderr", "setup"];

#[cfg(not(windows))]
pub(super) type LogMetadata = fs::Metadata;
#[cfg(not(windows))]
use fs::metadata as log_metadata;

// NTFS can reuse the creation time when a log is renamed and replaced.
#[cfg(windows)]
pub(super) struct LogMetadata {
    identity: (u32, u32, u32),
    size: u64,
}

#[cfg(windows)]
impl LogMetadata {
    fn from_file(file: &File) -> std::io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(std::io::Error::other)?;
        Ok(Self {
            identity: (
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
            ),
            size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        })
    }

    fn len(&self) -> u64 {
        self.size
    }
}

#[cfg(windows)]
fn log_metadata(path: impl AsRef<Path>) -> std::io::Result<LogMetadata> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .open(path)?;
    LogMetadata::from_file(&file)
}

#[derive(Default)]
struct Log {
    file: Option<LogMetadata>,
    tail: Option<Value>,
}

pub(super) struct Logs {
    dir: PathBuf,
    streams: [Log; 3],
}

impl Logs {
    pub(super) fn capture(dir: PathBuf, state: &Value) -> Result<Self, String> {
        let mut streams: [Log; 3] = Default::default();
        for (stream, log) in STREAMS.into_iter().zip(&mut streams) {
            log.file = match log_metadata(dir.join(format!("{stream}.log"))) {
                Ok(meta) => Some(meta),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.to_string()),
            };
            let tail = dir.join(format!("{stream}.tail"));
            if state["log_limit_policy"] == "head_tail"
                && tail.try_exists().map_err(|e| e.to_string())?
            {
                log.tail = Some(super::head_tail::bounds(&tail)?);
            }
        }
        Ok(Self { dir, streams })
    }
}

pub(super) fn read_log_page(logs: &Logs, state: &Value, args: &Value) -> Result<Value, String> {
    let id = args["job_id"].as_str().ok_or("Missing job_id")?;
    let stream = args["stream"].as_str().ok_or("Missing stream")?;
    let index = STREAMS
        .iter()
        .position(|&s| s == stream)
        .ok_or("Invalid stream")?;
    let log = &logs.streams[index];
    if state["job_id"] != id {
        return Err("Unexpected job identity".into());
    }
    if let Some(header) = &log.tail {
        return super::head_tail::read(&logs.dir, state, args, header, log.file.as_ref());
    }
    if state[format!("{stream}_retained_ranges")].is_array() {
        return Err("Missing log tail snapshot".into());
    }
    let size = args["max_bytes"].as_u64().unwrap_or(65536).clamp(1, 65536);
    let total = state[format!("{stream}_bytes")]
        .as_u64()
        .ok_or("Missing log size")?;
    let offset = if args["tail_lines"].is_u64() {
        total.saturating_sub(size)
    } else {
        args["offset"].as_u64().unwrap_or(0)
    };
    if offset > total {
        return Err("Offset is beyond current output".into());
    }
    // A growing stream belongs to the next observation beyond this bound.
    let path = logs.dir.join(format!("{stream}.log"));
    let data = read_bytes(
        &path,
        log.file.as_ref(),
        total,
        offset,
        size.min(total - offset),
        terminal(state),
    )?;
    let (data, offset, truncated_start) =
        super::output::tail_window(&data, offset, args["tail_lines"].as_u64());
    let next = offset + data.len() as u64;
    let mut result = super::output::decode(data, args["encoding"].as_str().unwrap_or("auto"));
    super::output::provenance(&mut result, args, &state["producer_encoding_hint"]);
    super::presentation::log_page(&mut result, args, data);
    result["truncated_start"] = json!(truncated_start);
    result["logs_truncated"] = state["logs_truncated"].clone();
    result["retained_ranges"] = json!([[0,state[format!("{stream}_bytes")]]]);
    result["total_bytes"] = state[format!("{stream}_bytes")].clone();
    result["total_bytes_scope"] = json!("retained_log_file; bytes discarded by truncate or retain_logs:false are not counted");
    let fields = result.as_object_mut().ok_or("Invalid output metadata")?;
    fields.extend(json!({"job_id":id,"stream":stream,"offset":offset,"next_offset":next,"complete":terminal(state),"eof":terminal(state) && next == total}).as_object().ok_or("Invalid log metadata")?.clone());
    Ok(result)
}

pub(super) fn read_bytes(
    path: &Path,
    expected: Option<&LogMetadata>,
    total: u64,
    offset: u64,
    count: u64,
    complete: bool,
) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    match File::open(path) {
        Ok(mut file) => {
            #[cfg(windows)]
            let meta = LogMetadata::from_file(&file).map_err(|e| e.to_string())?;
            #[cfg(not(windows))]
            let meta = file.metadata().map_err(|e| e.to_string())?;
            if expected.is_some_and(|previous| !same_file(previous, &meta) || previous.len() > meta.len())
                || (expected.is_none() && total > 0)
            {
                return Err("Log changed since observation".into());
            }
            file.seek(SeekFrom::Start(offset))
                .map_err(|e| e.to_string())?;
            file.take(count)
                .read_to_end(&mut data)
                .map_err(|e| e.to_string())?;
            let current = log_metadata(path).map_err(|e| e.to_string())?;
            if !same_file(&meta, &current)
                || meta.len() < total
                || current.len() < meta.len()
                || data.len() as u64 != count
                || (complete && current.len() != total)
            {
                return Err("Log changed while reading output".into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && total == 0 && expected.is_none() => {}
        Err(e) => return Err(e.to_string()),
    }
    Ok(data)
}

fn same_file(a: &LogMetadata, b: &LogMetadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (a.dev(), a.ino()) == (b.dev(), b.ino())
    }
    #[cfg(windows)]
    {
        a.identity == b.identity
    }
    #[cfg(not(any(unix, windows)))]
    {
        matches!((a.created(), b.created()), (Ok(first), Ok(second)) if first == second)
    }
}
