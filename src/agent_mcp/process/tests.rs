use super::*;

#[cfg(feature = "mcp")]
#[test]
fn process_receipts_and_pre_dispatch_rejections_are_distinct() {
    let mut pending = Pending::default();
    pending.accept(&json!({"received":true}));
    assert!(pending.received);
    assert!(pending.result.is_none());
    pending.accept(&json!({"result":{"state":"starting"}}));
    assert_eq!(pending.result.take().unwrap().unwrap()["state"], "starting");
    let mut rejected = Pending::default();
    rejected.accept(&json!({"error":"Unknown process operation"}));
    assert!(rejected.received);
    assert_eq!(
        rejected.result.take().unwrap().unwrap_err(),
        "Unknown process operation"
    );
}

#[cfg(feature = "mcp")]
#[test]
fn process_schema_is_cached_only_for_the_negotiated_connection() {
    let state = State::default();
    let args = json!({"session":"s","job_id":"j","stream":"stdout","include_base64":false});
    let args = args.as_object().unwrap();
    let name = "read_process_output";
    assert!(state.peer(0).is_none());
    let mut report = capabilities::observe();
    *state.capabilities.lock().unwrap() = Some((0, Arc::new(report.clone())));
    capabilities::summarize(&mut report);
    assert!(report.get("operations").is_none());
    assert!(state.negotiated(0));
    rustdesk_agent_mcp::process_rpc::validate_peer(&state.peer(0).unwrap(), name, args).unwrap();
    assert!(!state.negotiated(1));
    assert!(state.peer(1).is_none());
    let unsupported = json!({"protocol":model::WIRE_VERSION,"negotiated":true,"operations":[]});
    *state.capabilities.lock().unwrap() = Some((1, Arc::new(unsupported)));
    assert!(
        rustdesk_agent_mcp::process_rpc::validate_peer(&state.peer(1).unwrap(), name, args)
            .is_err()
    );
}
use std::path::PathBuf;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("mcp-job-test-{}", uuid::Uuid::new_v4())))
    }
    fn store(&self) -> store::Store {
        store::Store::new(self.0.clone()).unwrap()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if self.0.exists() {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn spec(id: &str) -> Value {
    json!({"session":"test","job_id":id,"executable":"test-command","cwd":std::env::temp_dir()})
}

thread_local! {
    pub(super) static STATUS_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn durable_command_has_no_session_or_wait_and_keeps_validation() {
    let mut request = spec("durable");
    request["wait_ms"] = json!(500);
    let mut command = store::durable_fields(&request).unwrap();
    model::validate_command_spec(&command).unwrap();
    for field in ["wait_ms", "session"] {
        command[field] = request[field].clone();
        assert!(model::validate_command_spec(&command).is_err());
        command.as_object_mut().unwrap().remove(field);
    }
    command["job_id"] = json!("../outside");
    assert!(model::validate_command_spec(&command).is_err());
}

#[test]
fn observed_log_rejects_a_different_job_in_the_state_record() {
    let temp = Temp::new();
    let store = temp.store();
    let mut job = store.create(&spec("first"), |_| Ok(())).unwrap();
    store.create(&spec("other"), |_| Ok(())).unwrap();
    for id in ["first", "other"] {
        std::fs::write(store.directory(id).unwrap().join("stdout.log"), id).unwrap();
    }
    job["job_id"] = json!("other");
    store::write_json(&store.directory("first").unwrap().join("state.json"), &job).unwrap();
    let result = wait::call(&store, &json!({"job_id":"first","timeout_ms":0}));
    assert_eq!(result.unwrap_err(), "Unexpected job identity");
}

#[test]
fn observed_log_rejects_replacement_before_open() {
    let temp = Temp::new();
    let store = temp.store();
    store.create(&spec("replace"), |_| Ok(())).unwrap();
    let dir = store.directory("replace").unwrap();
    let path = dir.join("stdout.log");
    std::fs::write(&path, b"one").unwrap();
    let (job, logs) = store.observe("replace").unwrap();
    std::fs::rename(&path, dir.join("old.log")).unwrap();
    std::fs::write(&path, b"two").unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTimesExt;
        let created = std::fs::metadata(dir.join("old.log"))
            .unwrap()
            .created()
            .unwrap();
        let replacement = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        replacement
            .set_times(std::fs::FileTimes::new().set_created(created))
            .unwrap();
    }
    let args = json!({"job_id":"replace","stream":"stdout"});
    let page = store::read_log_page(&logs, &job, &args);
    assert_eq!(page.unwrap_err(), "Log changed since observation");
    assert_eq!(store.call("read_process_output", &args).unwrap()["text"], "two");
}

#[test]
fn observed_log_rejects_a_replaced_tail_with_identical_ranges() {
    use sha2::{Digest, Sha256};
    let temp = Temp::new();
    let store = temp.store();
    let mut request = spec("snapshot");
    request["log_limit_policy"] = json!("head_tail");
    store.create(&request, |_| Ok(())).unwrap();
    let dir = store.directory("snapshot").unwrap();
    let snapshot = |text: &str| {
        let header = json!({"version":1,"total_bytes":3,"prefix_bytes":0,"tail_offset":0,
            "tail_bytes":3,"sha256":format!("{:x}", Sha256::digest(text.as_bytes()))});
        std::fs::write(dir.join("stdout.tail"), format!("{header}\n{text}")).unwrap();
    };
    snapshot("one");
    let (job, logs) = store.observe("snapshot").unwrap();
    let query = json!({"job_id":"snapshot","stream":"stdout"});
    snapshot("two");
    assert!(store::read_log_page(&logs, &job, &query).is_err());
    assert_eq!(store.call("read_process_output", &query).unwrap()["text"], "two");
}

#[test]
fn observed_log_limits_growth_and_rejects_shrinking_files() {
    let temp = Temp::new();
    let store = temp.store();
    store.create(&spec("growing"), |_| Ok(())).unwrap();
    let dir = store.directory("growing").unwrap();
    let path = dir.join("stdout.log");
    std::fs::write(&path, b"abc").unwrap();
    let (job, logs) = store.observe("growing").unwrap();
    let query = json!({"job_id":"growing","stream":"stdout"});
    std::fs::write(&path, b"abcdef").unwrap();
    let page = store::read_log_page(&logs, &job, &query).unwrap();
    assert_eq!(page["text"], "abc");
    assert_eq!(page["next_offset"], 3);
    assert_eq!(page["eof"], false);
    assert_eq!(
        store.call("read_process_output", &query).unwrap()["text"],
        "abcdef"
    );
    std::fs::write(&path, b"a").unwrap();
    assert!(store::read_log_page(&logs, &job, &query).is_err());
}

#[test]
fn atomic_record_replacement_cleans_only_its_temporary() {
    let temp = Temp::new();
    let store = temp.store();
    let target = store.root.join("occupied");
    std::fs::create_dir(&target).unwrap();
    let other = store.root.join("other.tmp");
    std::fs::write(&other, b"keep").unwrap();
    assert!(store::write_json(&target, &json!({})).is_err());
    assert!(store::write_json_detailed(&target, &json!({})).is_err());
    assert_eq!(std::fs::read_dir(&store.root).unwrap().count(), 2);
    assert_eq!(std::fs::read(&other).unwrap(), b"keep");
    assert!(target.is_dir());
}

#[test]
fn head_tail_keeps_final_errors_and_reports_the_missing_byte_range() {
    use std::{io::Cursor, sync::{Arc, atomic::AtomicBool}};
    let temp = Temp::new();
    let store = temp.store();
    let mut request = spec("head-tail");
    request["log_limit_policy"] = json!("head_tail");
    let mut state = store.create(&request, |_|Ok(())).unwrap();
    let dir = store.directory("head-tail").unwrap();
    let bytes = [b"first line\n".as_slice(), &vec![b'x';4096], b"\nfinal compiler error\n"].concat();
    let exceeded = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(AtomicBool::new(false));
    head_tail::capture(Cursor::new(bytes.clone()),std::fs::File::create(dir.join("stdout.log")).unwrap(),
        dir.join("stdout.tail"),1024,Arc::new(AtomicBool::new(false)),exceeded.clone(),failed.clone())
        .unwrap().join().unwrap().unwrap();
    state["state"] = json!("exited");
    store::write_json(&dir.join("state.json"),&state).unwrap();
    assert!(exceeded.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!failed.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(store.status("head-tail").unwrap()["stdout_bytes"],bytes.len());
    let first = store.call("read_process_output",&json!({"job_id":"head-tail","stream":"stdout","encoding":"utf-8"})).unwrap();
    assert!(first["text"].as_str().unwrap().starts_with("first line\n"));
    assert_eq!(first["eof"],false);
    let tail = store.call("read_process_output",&json!({"job_id":"head-tail","stream":"stdout","offset":first["next_offset"],"encoding":"utf-8"})).unwrap();
    assert!(tail["gap"].is_object());
    assert_eq!(tail["next_offset"],bytes.len());
    assert_eq!(tail["eof"],true);
    let last = store.call("read_process_output",&json!({"job_id":"head-tail","stream":"stdout","tail_lines":1,"encoding":"utf-8","include_base64":false})).unwrap();
    assert_eq!(last["text"],"final compiler error\n");
    assert!(last.get("data_base64").is_none());
    assert!(std::fs::metadata(dir.join("stdout.log")).unwrap().len() <= 512);
}

#[test]
fn head_tail_reads_a_contiguous_tail_window_before_truncation() {
    use std::{io::Cursor, sync::{Arc, atomic::AtomicBool}};
    let temp = Temp::new();
    let store = temp.store();
    let mut request = spec("small-tail");
    request["log_limit_policy"] = json!("head_tail");
    let mut state = store.create(&request, |_|Ok(())).unwrap();
    let dir = store.directory("small-tail").unwrap();
    let bytes = [b"first line\n".as_slice(), &vec![b'x';600], b"\nfinal\n"].concat();
    head_tail::capture(Cursor::new(bytes.clone()),std::fs::File::create(dir.join("stdout.log")).unwrap(),
        dir.join("stdout.tail"),1024,Arc::new(AtomicBool::new(false)),Arc::new(AtomicBool::new(false)),Arc::new(AtomicBool::new(false)))
        .unwrap().join().unwrap().unwrap();
    state["state"] = json!("exited");
    store::write_json(&dir.join("state.json"),&state).unwrap();
    let last = store.call("read_process_output",&json!({"job_id":"small-tail","stream":"stdout","tail_lines":2,"encoding":"utf-8"})).unwrap();
    assert_eq!(last["text"],std::str::from_utf8(&bytes[b"first line\n".len()..]).unwrap());
    assert_eq!(last["logs_truncated"],false);
    assert_eq!(last["eof"],true);
}

#[test]
fn concurrent_clients_cannot_launch_the_same_job_twice() {
    use std::sync::{Arc, Barrier, atomic::{AtomicUsize,Ordering}};
    let temp = Temp::new();
    let barrier = Arc::new(Barrier::new(3));
    let launches = Arc::new(AtomicUsize::new(0));
    let mut clients = Vec::new();
    for _ in 0..2 {
        let root = temp.0.clone();
        let barrier = barrier.clone();
        let launches = launches.clone();
        clients.push(std::thread::spawn(move || {
            let store = store::Store::new(root).unwrap();
            barrier.wait();
            store.create(&spec("same-job"), |_| { launches.fetch_add(1,Ordering::SeqCst); Ok(()) })
        }));
    }
    barrier.wait();
    let results:Vec<_> = clients.into_iter().map(|client|client.join().unwrap()).collect();
    assert!(results.iter().any(Result::is_ok));
    assert_eq!(launches.load(Ordering::SeqCst),1);
    temp.store().create(&spec("same-job"), |_|panic!("lost receipt must not replay")).unwrap();
}

#[test]
fn durable_download_resumes_and_requires_a_matching_client_receipt() {
    use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha2::{Digest,Sha256};
    let temp = Temp::new();
    let store = temp.store();
    let workspace = workspace::call(&store,"create_workspace",&json!({"workspace_id":"download","source_revision":"r"}),|_|panic!()).unwrap();
    workspace::call(&store,"seal_workspace",&json!({"workspace_id":"download"}),|_|panic!()).unwrap();
    workspace::call(&store,"run_workspace_process",&json!({"session":"s","workspace_id":"download","job_id":"artifact-job","executable":"test-command"}),|_|Ok(())).unwrap();
    let job = store.directory("artifact-job").unwrap();
    let mut state = store::read_json(&job.join("state.json")).unwrap();
    state["state"] = json!("exited");
    store::write_json(&job.join("state.json"),&state).unwrap();
    workspace::release(&job).unwrap();
    let data = vec![0x85u8;5*1024*1024+17];
    let path = std::path::PathBuf::from(workspace["paths"]["artifacts"].as_str().unwrap()).join("large.bin");
    std::fs::write(&path,&data).unwrap();
    let begin = json!({"workspace_id":"download","transfer_id":"transfer","job_id":"artifact-job","path":"artifacts/large.bin"});
    let retained = workspace::call(&store,"begin_workspace_download",&begin,|_|panic!()).unwrap();
    assert_eq!(retained["sha256"],format!("{:x}",Sha256::digest(&data)));
    let mut query = json!({"workspace_id":"download","transfer_id":"transfer","offset":0,"max_bytes":262144});
    let first = workspace::call(&store,"read_workspace_download",&query,|_|panic!()).unwrap();
    assert_eq!(workspace::call(&temp.store(),"read_workspace_download",&query,|_|panic!()).unwrap()["data_base64"],first["data_base64"]);
    let status = workspace::call(&temp.store(),"get_workspace_download",&query,|_|panic!()).unwrap();
    assert_eq!(status["completed"],false);
    assert!(workspace::call(&store,"remove_workspace_download",&query,|_|panic!()).is_err());
    let mut assembled = STANDARD.decode(first["data_base64"].as_str().unwrap()).unwrap();
    query["offset"] = first["next_offset"].clone();
    query["prefix_sha256"] = json!("0".repeat(64));
    assert!(workspace::call(&store,"read_workspace_download",&query,|_|panic!()).is_err());
    while assembled.len() < data.len() {
        query["offset"] = json!(assembled.len());
        if assembled.len() == 262144 { query["prefix_sha256"] = json!(format!("{:x}",Sha256::digest(&assembled))); }
        else { query.as_object_mut().unwrap().remove("prefix_sha256"); }
        let chunk = workspace::call(&temp.store(),"read_workspace_download",&query,|_|panic!()).unwrap();
        let bytes = STANDARD.decode(chunk["data_base64"].as_str().unwrap()).unwrap();
        assert!(!bytes.is_empty());
        assert_eq!(chunk["chunk_sha256"],format!("{:x}",Sha256::digest(&bytes)));
        assembled.extend(bytes);
    }
    assert_eq!(assembled,data);
    let receipt = json!({"workspace_id":"download","transfer_id":"transfer","received_bytes":assembled.len(),"received_sha256":format!("{:x}",Sha256::digest(&assembled))});
    assert_eq!(workspace::call(&store,"get_workspace_download",&query,|_|panic!()).unwrap()["completed"],false);
    assert_eq!(workspace::call(&store,"finish_workspace_download",&receipt,|_|panic!()).unwrap()["completed"],true);
    assert_eq!(workspace::call(&temp.store(),"finish_workspace_download",&receipt,|_|panic!()).unwrap()["completed"],true);
    let mut conflict = begin.clone(); conflict["path"] = json!("artifacts/other.bin");
    assert!(workspace::call(&store,"begin_workspace_download",&conflict,|_|panic!()).is_err());
    assert_eq!(workspace::call(&store,"remove_workspace_download",&receipt,|_|panic!()).unwrap()["removed"],true);
    assert_eq!(workspace::call(&temp.store(),"remove_workspace_download",&receipt,|_|panic!()).unwrap()["removed"],false);
    assert!(path.exists());
}

#[test]
fn failed_heartbeat_does_not_change_command_state_or_request_termination() {
    let temp = Temp::new();
    let store = temp.store();
    let dir = store.directory("heartbeat").unwrap();
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(dir.join("state.json")).unwrap();
    let mut state = json!({"state":"running","phase":"command","termination_requested":false});
    worker::heartbeat(&dir, &mut state);
    assert_eq!(state["state"], "running");
    assert_eq!(state["termination_requested"], false);
    assert_eq!(state["monitor_warning"]["stage"], "heartbeat_write");
    assert_eq!(state["monitor_warning"]["target"], dir.join("state.json").to_str().unwrap());
    assert!(state["monitor_warning"]["operation"].is_string());
    std::fs::remove_dir(dir.join("state.json")).unwrap();
    worker::heartbeat(&dir, &mut state);
    let saved = store::read_json(&dir.join("state.json")).unwrap();
    assert_eq!(saved["state"], "running");
    assert_eq!(saved["monitor_warning_count"], 1);
}

#[test]
#[cfg(unix)]
fn final_result_survives_an_unreplaceable_state_and_is_never_replayed() {
    let temp = Temp::new();
    let store = temp.store();
    let mut request = shell_spec("blocked-state", "while ! mkdir state.json 2>/dev/null; do rm -f state.json; done; printf complete; exit 7");
    request["cwd"] = json!(store.directory("blocked-state").unwrap());
    store.create(&request, |_| Ok(())).unwrap();
    let dir = store.directory("blocked-state").unwrap();
    worker::run(&dir).unwrap();
    assert!(dir.join("state.json").is_dir());
    assert!(dir.join("result.json").is_file());
    let restored = temp.store();
    let result = restored.create(&request, |_| panic!("must not replay")).unwrap();
    assert_eq!(result["state"], "exited");
    assert_eq!(result["exit_code"], 7);
    assert_eq!(result["success"], false);
    assert_eq!(result["termination_requested"], false);
    assert_eq!(result["monitor_warning"]["stage"], "completion_write");
    let wait = restored.call("wait_for_process", &json!({"job_id":"blocked-state","timeout_ms":0})).unwrap();
    assert_eq!(wait["event"], "completed");
    assert_eq!(wait["output"]["stdout"]["text"], "complete");
    assert_eq!(wait["output"]["stdout"]["eof"], true);
    assert_eq!(restored.list().unwrap()["jobs"][0]["exit_code"], 7);
    restored.call("remove_process", &json!({"job_id":"blocked-state"})).unwrap();
    assert!(!dir.exists());
}

#[test]
fn invalid_final_record_never_claims_a_successful_exit() {
    let temp = Temp::new();
    let store = temp.store();
    store.create(&spec("final"), |_| Ok(())).unwrap();
    for result in [json!({"job_id":"other","state":"exited","exit_code":0}),
                   json!({"job_id":"final","state":"running"})] {
        store::write_json(&store.directory("final").unwrap().join("result.json"), &result).unwrap();
        assert!(store.status("final").unwrap_err().contains("Invalid final job record"));
    }
}

#[test]
#[cfg(unix)]
fn silent_command_keeps_heartbeat_then_recovers_exit_after_store_recreation() {
    let temp = Temp::new();
    let store = temp.store();
    store.create(&shell_spec("silent", "sleep 32; exit 0"), |_| Ok(())).unwrap();
    let dir = store.directory("silent").unwrap();
    let worker = std::thread::spawn(move || worker::run(&dir));
    let restored = temp.store();
    let start = Instant::now();
    let mut heartbeats = std::collections::HashSet::new();
    loop {
        let state = restored.status("silent").unwrap();
        assert_ne!(state["state"], "unknown", "{state}");
        assert_eq!(state["stdout_bytes"], 0);
        heartbeats.insert(state["updated_at_ms"].as_u64().unwrap());
        if store::terminal(&state) {
            assert_eq!(state["exit_code"], 0);
            assert_eq!(state["success"], true);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(45));
        std::thread::sleep(Duration::from_millis(500));
    }
    worker.join().unwrap().unwrap();
    assert!(heartbeats.len() > 20);
}

#[test]
fn chinese_log_byte_pages_round_trip_without_loss() {
    use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
    let temp = Temp::new();
    let store = temp.store();
    store.create(&spec("chinese"), |_| Ok(())).unwrap();
    let original = "编译完成：中文日志\n".as_bytes();
    std::fs::write(store.directory("chinese").unwrap().join("stdout.log"), original).unwrap();
    let mut offset = 0;
    let mut bytes = Vec::new();
    while offset < original.len() as u64 {
        let page = store.call("read_process_output", &json!({"job_id":"chinese","stream":"stdout","offset":offset,"max_bytes":2,"encoding":"utf-8","include_base64":false})).unwrap();
        assert!(page["text"].is_null());
        assert!(page["decoding_error"].is_string());
        bytes.extend(STANDARD.decode(page["data_base64"].as_str().unwrap()).unwrap());
        offset = page["next_offset"].as_u64().unwrap();
    }
    assert_eq!(bytes, original);
}

#[test]
#[cfg(unix)]
fn corrupt_timeout_update_does_not_kill_the_command() {
    let temp = Temp::new();
    let store = temp.store();
    store.create(&shell_spec("timeout-update", "sleep 0.1; printf survived"), |_| Ok(())).unwrap();
    let dir = store.directory("timeout-update").unwrap();
    std::fs::write(dir.join("timeout.json"), b"invalid json").unwrap();
    worker::run(&dir).unwrap();
    let state = store.status("timeout-update").unwrap();
    assert_eq!(state["success"], true);
    assert_eq!(state["termination_requested"], false);
    assert_eq!(state["monitor_warning"]["operation"], "read_timeout_update");
    assert_eq!(std::fs::read(dir.join("stdout.log")).unwrap(), b"survived");
}

#[test]
fn compact_wait_tail_keeps_cursors_and_undecodable_bytes() {
    let temp = Temp::new();
    let store = temp.store();
    store.create(&spec("compact"), |_| Ok(())).unwrap();
    let dir = store.directory("compact").unwrap();
    std::fs::write(dir.join("stdout.log"), b"old\nlast\n").unwrap();
    std::fs::write(dir.join("stderr.log"), [0xff]).unwrap();
    let result = store.call("wait_for_process", &json!({"job_id":"compact","timeout_ms":0,"tail_lines":1,"encoding":"utf-8"})).unwrap();
    assert_eq!(result["output"]["stdout"]["text"], "last\n");
    assert_eq!(result["output"]["stdout"]["offset"], 4);
    assert_eq!(result["output"]["stdout"]["next_offset"], 9);
    assert!(result["output"]["stdout"].get("data_base64").is_none());
    assert_eq!(result["output"]["stderr"]["data_base64"], "/w==");
}

#[test]
fn quiet_process_wait_can_exceed_ten_seconds() {
    let temp = Temp::new();
    let store = temp.store();
    store.create(&spec("quiet"), |_| Ok(())).unwrap();
    let result = store.call("wait_for_process", &json!({"job_id":"quiet","timeout_ms":10500})).unwrap();
    assert_eq!(result["event"], "timeout");
    assert!(result["waited_ms"].as_u64().unwrap() >= 10500);
    assert_eq!(store.status("quiet").unwrap()["state"], "starting");
}

#[test]
fn batch_removal_preserves_running_and_unknown_jobs() {
    let temp = Temp::new();
    let store = temp.store();
    for (id, state) in [("done", "exited"), ("active", "running"), ("stale", "unknown")] {
        let mut job = store.create(&spec(id), |_| Ok(())).unwrap();
        job["state"] = json!(state);
        store::write_json(&store.directory(id).unwrap().join("state.json"), &job).unwrap();
    }
    let result = store.call("remove_processes", &json!({"job_ids":["done","active","stale","missing"]})).unwrap();
    assert_eq!(result["results"][0]["removed"], true);
    for i in 1..4 { assert_eq!(result["results"][i]["removed"], false); }
    assert!(!store.directory("done").unwrap().exists());
    assert!(store.directory("active").unwrap().exists());
    assert!(store.directory("stale").unwrap().exists());
}

#[test]
fn upload_status_recovers_lost_chunk_and_final_receipts_without_rewriting() {
    use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha2::{Digest, Sha256};
    let temp = Temp::new();
    let store = temp.store();
    workspace::call(&store, "create_workspace", &json!({"workspace_id":"receipt","source_revision":"r"}), |_| panic!()).unwrap();
    let bytes = b"first chunk; last chunk";
    let mut query = json!({"workspace_id":"receipt","path":"source/file","total_bytes":bytes.len(),"sha256":format!("{:x}", Sha256::digest(bytes))});
    assert_eq!(workspace::call(&store, "get_workspace_upload", &query, |_| panic!()).unwrap()["state"], "not_started");
    let mut nested = query.clone(); nested["path"] = json!("source/absent/parent/file");
    assert_eq!(workspace::call(&store,"get_workspace_upload",&nested,|_|panic!()).unwrap()["state"],"not_started");
    let root = super::workspace_location::resolve(&store.root.join(".workspaces").join("receipt")).unwrap();
    assert!(!root.join("source/absent").exists());
    let mut upload = query.clone();
    upload["offset"] = json!(0);
    upload["data_base64"] = json!(STANDARD.encode(&bytes[..5]));
    upload["chunk_sha256"] = json!("0".repeat(64));
    assert!(workspace::call(&store,"write_workspace_file",&upload,|_|panic!()).unwrap_err().contains("chunk SHA-256 mismatch"));
    assert_eq!(workspace::call(&store,"get_workspace_upload",&query,|_|panic!()).unwrap()["state"],"not_started");
    upload["chunk_sha256"] = json!(format!("{:x}",Sha256::digest(&bytes[..5])));
    workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap();
    let status = workspace::call(&store, "get_workspace_upload", &query, |_| panic!()).unwrap();
    assert_eq!(status["next_offset"], 5);
    assert_eq!(status["staged_sha256"], format!("{:x}", Sha256::digest(&bytes[..5])));
    let mut conflict = query.clone();
    conflict["sha256"] = json!("0".repeat(64));
    assert!(workspace::call(&store, "get_workspace_upload", &conflict, |_| panic!()).unwrap_err().contains("identity conflicts"));
    upload["offset"] = json!(5);
    upload["data_base64"] = json!(STANDARD.encode(&bytes[5..]));
    upload["chunk_sha256"] = json!(format!("{:x}",Sha256::digest(&bytes[5..])));
    workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap();
    let recovered = workspace::call(&temp.store(), "get_workspace_upload", &query, |_| panic!()).unwrap();
    assert_eq!(recovered["complete"], true);
    assert_eq!(recovered["verified"], true);
    assert_eq!(recovered["next_offset"], bytes.len());
    query["sha256"] = json!("0".repeat(64));
    assert_ne!(workspace::call(&store, "get_workspace_upload", &query, |_| panic!()).unwrap()["complete"], true);
}

#[test]
fn durable_idempotency_and_conflicting_retries() {
    let temp = Temp::new();
    let store = temp.store();
    let first = store.create(&spec("build-a"), |_| Ok(())).unwrap();
    assert_eq!(first["state"], "starting");
    let restored = temp.store();
    restored
        .create(&spec("build-a"), |_| panic!("must not launch twice"))
        .unwrap();
    let mut conflicting = spec("build-a");
    conflicting["args"] = json!(["changed"]);
    assert!(restored.create(&conflicting, |_| panic!()).is_err());
    assert_eq!(
        restored.list().unwrap()["jobs"].as_array().unwrap().len(),
        1
    );
    assert!(restored.directory("../escape").is_err());
    assert!(restored
        .call("remove_process", &json!({"job_id":"build-a"}))
        .is_err());
    assert!(restored
        .call("cancel_process", &json!({"job_id":"build-a"}))
        .unwrap()["cancel_requested"]
        .as_bool()
        .unwrap());
    let mut stale = first;
    stale["updated_at_ms"] = json!(0);
    store::write_json(
        &store.directory("build-a").unwrap().join("state.json"),
        &stale,
    )
    .unwrap();
    assert_eq!(restored.status("build-a").unwrap()["state"], "unknown");
}

#[test]
fn log_presentation_keeps_byte_cursors_and_fits_wait_wire_budget() {
    use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
    let temp = Temp::new();
    let store = temp.store();
    store.create(&spec("xml"), |_| Ok(())).unwrap();
    let dir = store.directory("xml").unwrap();
    let bytes = b"#< CLIXML\n<Objs xmlns=\"http://schemas.microsoft.com/powershell/2004/04\"><S S=\"Error\">bad_x000D__x000A_</S></Objs>";
    std::fs::write(dir.join("stderr.log"), bytes).unwrap();
    let compact = store.call("read_process_output", &json!({"job_id":"xml","stream":"stderr","compact":true})).unwrap();
    assert_eq!(compact["presentation"]["text"], "bad\r\n");
    assert!(compact["presentation"].get("records").is_none());
    assert!(compact.get("text").is_none() && compact.get("data_base64").is_none());
    assert_eq!(compact["next_offset"], bytes.len());
    let result = store.call("read_process_output", &json!({"job_id":"xml","stream":"stderr","include_base64":true})).unwrap();
    assert_eq!(STANDARD.decode(result["data_base64"].as_str().unwrap()).unwrap(), bytes);
    assert_eq!(result["next_offset"], bytes.len());
    assert_eq!(result["presentation"]["text"], "bad\r\n");
    let page = store.call("read_process_output", &json!({"job_id":"xml","stream":"stderr","max_bytes":20})).unwrap();
    assert_eq!(page["next_offset"], 20);
    assert!(page["presentation"]["text"].is_null());
    let mut worst_case = vec![1u8; 32768];
    worst_case[0] = 0x1b;
    for stream in ["stdout", "stderr", "setup"] {
        std::fs::write(dir.join(format!("{stream}.log")), &worst_case).unwrap();
    }
    let wait = store.call("wait_for_process", &json!({"job_id":"xml","timeout_ms":0,"max_bytes":32768})).unwrap();
    assert!(serde_json::to_vec(&wait).unwrap().len() < model::MAX_WIRE_BYTES);
}

#[test]
fn validates_paths_nul_and_environment() {
    for id in ["../x", "x/y", "x\\y", "点", ".", ""] {
        assert!(model::validate("run_process", &spec(id)).is_err());
    }
    let mut request = spec("valid");
    request["args"] = json!(["a\0b"]);
    assert!(model::validate("run_process", &request).is_err());
    request["args"] = json!(["$(not-a-shell)"]);
    request["env"] = json!([{"name":"Path","value":"one"},{"name":"PATH","value":"two"}]);
    assert!(model::validate("run_process", &request).is_err());
    request["env"] = json!([{"name":"HTTP_PROXY","value":""},{"name":"HTTPS_PROXY","value":""}]);
    assert!(model::validate("run_process", &request).is_ok());
    request["unset_env"] = json!(["http_proxy"]);
    assert!(model::validate("run_process", &request).is_err());
    request["unset_env"] = json!(["ALL_PROXY"]);
    assert!(model::validate("run_process", &request).is_ok());
    request["shell"] = json!("cmd");
    assert!(model::validate("run_process", &request).is_err());
    request["executable"] = json!("cmd.exe");
    request["args"] = json!(["call \"C:\\Program Files\\build.cmd\""]);
    assert!(model::validate("run_process", &request).is_ok());
    request["args"] = json!(["/c", "echo wrong wrapper"]);
    assert!(model::validate("run_process", &request).is_err());
    assert!(model::validate(
        "read_process_output",
        &json!({"session":"test","job_id":"valid","stream":"stdout","offset":0,"tail_lines":2})
    )
    .is_err());
}

#[test]
fn validates_environment_scripts_without_interpreting_batch_metacharacters() {
    let mut request = spec("setup");
    request["environment_script"] =
        json!({"path":"C:\\Program Files\\VS\\vcvars64.bat","args":["x64"]});
    model::validate("run_process", &request).unwrap();
    for arg in ["x\" & echo bad", "%PATH%", "!PATH!", "x\r\necho bad", "x^y"] {
        request["environment_script"]["args"] = json!([arg]);
        assert!(model::validate("run_process", &request).is_err());
    }
    request["environment_script"] = json!({"path":"C:\\script.exe"});
    assert!(model::validate("run_process", &request).is_err());
    request["environment_script"] = json!({"path":"C:\\setup.cmd","unexpected":true});
    assert!(model::validate("run_process", &request).is_err());
}

#[test]
#[cfg(unix)]
fn environment_scripts_fail_explicitly_on_non_windows_peers() {
    let temp = Temp::new();
    let store = temp.store();
    let mut request = shell_spec("setup", "printf must-not-start");
    request["environment_script"] = json!({"path":"C:\\setup.cmd"});
    store.create(&request, |_| Ok(())).unwrap();
    worker::run(&store.directory("setup").unwrap()).unwrap();
    let state = store.status("setup").unwrap();
    assert_eq!(state["state"], "failed");
    assert!(state["error"]
        .as_str()
        .unwrap()
        .contains("requires a Windows peer"));
    assert_eq!(state["stdout_bytes"], 0);
}

#[test]
#[cfg(unix)]
fn empty_environment_values_and_unset_are_distinct_in_real_commands() {
    let temp = Temp::new();
    let store = temp.store();
    let mut request = shell_spec(
        "env",
        "printf '%s:%s' \"${MCP_EMPTY_VALUE+x}\" \"$MCP_EMPTY_VALUE\"; /usr/bin/env",
    );
    request["env"] = json!([{"name":"MCP_EMPTY_VALUE","value":""}]);
    request["unset_env"] = json!(["HOME"]);
    model::validate("run_process", &request).unwrap();
    store.create(&request, |_| Ok(())).unwrap();
    worker::run(&store.directory("env").unwrap()).unwrap();
    let state = store.status("env").unwrap();
    assert_eq!(state["success"], true);
    assert_eq!(state["timeout_ms"], 3_600_000);
    assert_eq!(state["remaining_timeout_ms"], 0);
    assert!(state["log_paths"]["stdout"].is_string());
    let result = store
        .call(
            "read_process_output",
            &json!({"job_id":"env","stream":"stdout"}),
        )
        .unwrap();
    let text = result["text"].as_str().unwrap();
    assert!(text.starts_with("x:"));
    assert!(!text.lines().any(|line| line.starts_with("HOME=")));
}

#[test]
fn raw_log_bytes_survive_failed_decoding_and_offset_reads() {
    let temp = Temp::new();
    let store = temp.store();
    store.create(&spec("binary"), |_| Ok(())).unwrap();
    std::fs::write(
        store.directory("binary").unwrap().join("stdout.log"),
        [0xcf, 0xb5, 0xcd, 0xb3],
    )
    .unwrap();
    let first = store
        .call(
            "read_process_output",
            &json!({"job_id":"binary","stream":"stdout","max_bytes":1,"encoding":"utf-8"}),
        )
        .unwrap();
    assert!(first["text"].is_null());
    assert_eq!(first["data_base64"], "zw==");
    assert_eq!(first["next_offset"], 1);
    let rest = store
        .call(
            "read_process_output",
            &json!({"job_id":"binary","stream":"stdout","offset":1,"encoding":"base64"}),
        )
        .unwrap();
    assert_eq!(rest["data_base64"], "tc2z");
    assert_eq!(rest["next_offset"], 4);
    std::fs::write(
        store.directory("binary").unwrap().join("stdout.log"),
        b"first\nsecond\nthird\n",
    )
    .unwrap();
    let tail = store
        .call(
            "read_process_output",
            &json!({"job_id":"binary","stream":"stdout","tail_lines":2}),
        )
        .unwrap();
    assert_eq!(tail["text"], "second\nthird\n");
    assert_eq!(tail["offset"], 6);
    assert_eq!(tail["next_offset"], 19);
    let bounded = store
        .call(
            "read_process_output",
            &json!({"job_id":"binary","stream":"stdout","tail_lines":2,"max_bytes":3}),
        )
        .unwrap();
    assert_eq!(bounded["text"], "rd\n");
    assert_eq!(bounded["truncated_start"], true);
}

#[test]
#[cfg(unix)]
fn timeout_extension_is_durable_and_does_not_resume_completed_jobs() {
    let temp = Temp::new();
    let store = temp.store();
    let mut request = shell_spec("extend", "sleep 0.3; printf completed");
    request["timeout_ms"] = json!(100);
    store.create(&request, |_| Ok(())).unwrap();
    let restored = temp.store();
    let update = json!({"job_id":"extend","timeout_ms":2000});
    assert_eq!(
        restored.call("extend_process_timeout", &update).unwrap()["requested_timeout_ms"],
        2000
    );
    assert!(restored
        .call(
            "extend_process_timeout",
            &json!({"job_id":"extend","timeout_ms":500})
        )
        .is_err());
    worker::run(&restored.directory("extend").unwrap()).unwrap();
    let state = restored.status("extend").unwrap();
    assert_eq!(state["success"], true);
    assert_eq!(state["timeout_ms"], 2000);
    assert!(restored.call("extend_process_timeout", &update).is_err());
}

#[test]
fn workspace_replacement_preserves_old_content_until_verified_and_keeps_backup() {
    use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha2::{Digest, Sha256};
    let temp = Temp::new();
    let store = temp.store();
    let args = json!({"workspace_id":"replace","source_revision":"test"});
    let created = workspace::call(&store, "create_workspace", &args, |_| panic!()).unwrap();
    let root = PathBuf::from(created["paths"]["root"].as_str().unwrap());
    let path = root.join("source/input.bin");
    std::fs::write(&path, b"original").unwrap();
    let old_hash = format!("{:x}", Sha256::digest(b"original"));
    let data = vec![42; 20000];
    let mut upload = json!({"session":"s","workspace_id":"replace","path":"source/input.bin","offset":0,
        "total_bytes":data.len(),"sha256":format!("{:x}",Sha256::digest(&data)),"data_base64":STANDARD.encode(&data[..16384]),
        "replace":{"expected_sha256":old_hash}});
    model::validate("write_workspace_file", &upload).unwrap();
    let first = workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap();
    assert_eq!(first["complete"], false);
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_eq!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap(), first);
    upload["offset"] = json!(16384);
    upload["data_base64"] = json!(STANDARD.encode(&data[16384..]));
    std::fs::write(&path, b"external change").unwrap();
    assert!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap_err().contains("checksum conflict"));
    assert_eq!(std::fs::read(&path).unwrap(), b"external change");
    std::fs::write(&path, b"original").unwrap();
    let completed = workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap();
    assert_eq!(completed["complete"], true);
    assert_eq!(std::fs::read(&path).unwrap(), data);
    let backup = root.join(completed["replacement"]["backup_path"].as_str().unwrap());
    assert_eq!(std::fs::read(&backup).unwrap(), b"original");
    assert_eq!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap(), completed);
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(backup).unwrap();
}

#[test]
fn workspace_replacement_rejects_stale_checksums_and_conflicting_uploads() {
    use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha2::{Digest, Sha256};
    let temp = Temp::new();
    let store = temp.store();
    let created = workspace::call(&store, "create_workspace", &json!({"workspace_id":"replace","source_revision":"test"}), |_| panic!()).unwrap();
    let root = PathBuf::from(created["paths"]["root"].as_str().unwrap());
    let path = root.join("source/input.bin");
    std::fs::write(&path, b"old").unwrap();
    let hash = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    let mut upload = json!({"workspace_id":"replace","path":"source/input.bin","offset":0,
        "total_bytes":3,"sha256":hash(b"new"),"data_base64":STANDARD.encode(b"ne"),
        "replace":{"expected_sha256":hash(b"stale")}});
    assert!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap_err().contains("checksum conflict"));
    upload["replace"]["expected_sha256"] = json!(hash(b"old"));
    workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap();
    std::fs::write(&path, b"changed").unwrap();
    upload["replace"]["expected_sha256"] = json!(hash(b"changed"));
    assert!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap_err().contains("parameters conflict"));
    std::fs::write(&path, b"old").unwrap();
    upload["replace"]["expected_sha256"] = json!(hash(b"old"));
    upload["offset"] = json!(2);
    upload["data_base64"] = json!(STANDARD.encode(b"x"));
    assert!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap_err().contains("SHA-256 mismatch"));
    assert_eq!(std::fs::read(&path).unwrap(), b"old");
    upload["path"] = json!("source/missing.bin");
    assert!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap_err().contains("existing file"));
}

#[test]
fn workspace_replacement_never_overwrites_a_conflicting_backup() {
    use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha2::{Digest, Sha256};
    let temp = Temp::new();
    let store = temp.store();
    let created = workspace::call(&store, "create_workspace", &json!({"workspace_id":"replace","source_revision":"test"}), |_| panic!()).unwrap();
    let root = PathBuf::from(created["paths"]["root"].as_str().unwrap());
    let old_hash = format!("{:x}", Sha256::digest(b"old"));
    let relative = "source/input.bin";
    let path = root.join(relative);
    std::fs::write(&path, b"old").unwrap();
    let backup = root.join(format!("reports/.mcp-backups/{:x}/{old_hash}.bak", Sha256::digest(relative.as_bytes())));
    std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
    std::fs::write(&backup, b"unrelated backup").unwrap();
    let upload = json!({"workspace_id":"replace","path":relative,"offset":0,"total_bytes":0,
        "sha256":format!("{:x}",Sha256::digest(b"")),"data_base64":STANDARD.encode(b""),
        "replace":{"expected_sha256":old_hash}});
    assert!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap_err().contains("backup checksum conflict"));
    assert_eq!(std::fs::read(&path).unwrap(), b"old");
    assert_eq!(std::fs::read(&backup).unwrap(), b"unrelated backup");
    std::fs::remove_file(&backup).unwrap();
    workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"");
    assert_eq!(std::fs::read(&backup).unwrap(), b"old");
}

#[test]
fn workspace_bytes_upload_resume_checksum_download_and_reseal() {
    use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha2::{Digest, Sha256};
    let temp = Temp::new();
    let store = temp.store();
    let request = json!({"session":"test","workspace_id":"bytes","source_revision":"test"});
    let workspace = workspace::call(&store, "create_workspace", &request, |_| panic!()).unwrap();
    let root = PathBuf::from(workspace["paths"]["root"].as_str().unwrap());
    let data: Vec<_> = (0..40000).map(|i| (i % 256) as u8).collect();
    let hash = format!("{:x}", Sha256::digest(&data));
    let mut upload = json!({"session":"test","workspace_id":"bytes","path":"source/nested/input.bin","offset":0,"total_bytes":data.len(),"sha256":hash,"data_base64":STANDARD.encode(&data[..16384])});
    model::validate("write_workspace_file", &upload).unwrap();
    let first = workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap();
    assert_eq!(first["next_offset"], 16384);
    assert!(!root.join("source/nested/input.bin").exists());
    assert_eq!(
        workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap(),
        first
    );
    upload["data_base64"] = json!(STANDARD.encode(b"conflict"));
    assert!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).is_err());
    for offset in [16384, 32768] {
        upload["offset"] = json!(offset);
        upload["data_base64"] =
            json!(STANDARD.encode(&data[offset..data.len().min(offset + 16384)]));
        workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap();
    }
    assert_eq!(
        workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap()["complete"],
        true
    );
    assert_eq!(
        std::fs::read(root.join("source/nested/input.bin")).unwrap(),
        data
    );
    let mut received = Vec::new();
    loop {
        let part = workspace::call(&store,"read_workspace_file",&json!({"workspace_id":"bytes","path":"source/nested/input.bin","offset":received.len()}), |_| panic!()).unwrap();
        let bytes = STANDARD
            .decode(part["data_base64"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            part["chunk_sha256"],
            format!("{:x}", Sha256::digest(&bytes))
        );
        received.extend(bytes);
        if part["eof"] == true {
            break;
        }
    }
    assert_eq!(received, data);
    let seal = workspace::call(&store, "seal_workspace", &request, |_| panic!()).unwrap();
    std::fs::write(root.join("source/resources_rc.py"), "generated").unwrap();
    let reseal = workspace::call(&store, "seal_workspace", &request, |_| panic!()).unwrap();
    assert_ne!(seal["source"]["sha256"], reseal["source"]["sha256"]);
    for path in [
        "source/../escape",
        "source/nested/../../escape",
        "source/file:stream",
        "../escape",
        "workspace.json",
    ] {
        upload["path"] = json!(path);
        assert!(workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).is_err());
    }
    upload["path"] = json!("artifacts/bad.bin");
    upload["offset"] = json!(0);
    upload["total_bytes"] = json!(3);
    upload["data_base64"] = json!(STANDARD.encode(b"bad"));
    assert!(
        workspace::call(&store, "write_workspace_file", &upload, |_| panic!())
            .unwrap_err()
            .contains("SHA-256 mismatch")
    );
    assert!(!root.join("artifacts/bad.bin").exists());
    upload["sha256"] = json!(format!("{:x}", Sha256::digest(b"bad")));
    workspace::call(&store, "write_workspace_file", &upload, |_| panic!()).unwrap();
    std::fs::write(root.join("busy.json"), "{}").unwrap();
    assert!(
        workspace::call(&store, "write_workspace_file", &upload, |_| panic!())
            .unwrap_err()
            .contains("leased")
    );
    assert!(
        workspace::call(&store, "read_workspace_file", &upload, |_| panic!())
            .unwrap_err()
            .contains("leased")
    );
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn rejects_non_terminal_authorization_before_execution() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let request = encode(&json!({"protocol":model::WIRE_VERSION,"id":"test","operation":"run_process","arguments":spec("unauthorized")})).unwrap();
    assert!(dispatch(&request, false, None, &Some(tx)));
    let (_, reply) = rx.recv().await.unwrap();
    assert!(decode(&reply).unwrap().unwrap()["error"]
        .as_str()
        .unwrap()
        .contains("authorized terminal"));
    let mut mixed = request;
    mixed.set_key_event(Default::default());
    assert!(!is_message(&mixed));
    assert!(decode(&mixed).unwrap().is_err());
}

#[cfg(unix)]
fn shell_spec(id: &str, script: &str) -> Value {
    let mut request = spec(id);
    request["executable"] = json!("/bin/sh");
    request["args"] = json!(["-c", script]);
    request
}

#[test]
#[cfg(unix)]
fn separates_streams_preserves_exit_code_and_removes_only_completed_jobs() {
    let temp = Temp::new();
    let store = temp.store();
    let mut request = shell_spec(
        "build",
        "printf '%s' \"$MCP_TEST_VALUE\"; printf 'failure' >&2; exit 7",
    );
    request["env"] = json!([{"name":"MCP_TEST_VALUE","value":"中文 $(literal)"}]);
    store.create(&request, |_| Ok(())).unwrap();
    worker::run(&store.directory("build").unwrap()).unwrap();
    let restarted = temp.store();
    let state = restarted.status("build").unwrap();
    assert_eq!(state["state"], "exited");
    assert_eq!(state["exit_code"], 7);
    assert_eq!(state["success"], false);
    assert_eq!(
        restarted
            .call(
                "read_process_output",
                &json!({"job_id":"build","stream":"stdout"})
            )
            .unwrap()["text"],
        "中文 $(literal)"
    );
    let err = restarted
        .call(
            "read_process_output",
            &json!({"job_id":"build","stream":"stderr","offset":2,"max_bytes":3}),
        )
        .unwrap();
    assert_eq!(err["text"], "ilu");
    assert_eq!(err["next_offset"], 5);
    assert_eq!(err["eof"], false);
    assert!(worker::run(&store.directory("build").unwrap()).is_err());
    restarted
        .call("remove_process", &json!({"job_id":"build"}))
        .unwrap();
    assert!(restarted.status("build").is_err());
}

#[test]
#[cfg(unix)]
fn timeout_cancel_and_log_limit_are_distinct() {
    for (id, script, limit, timeout, cancel, expected) in [
        ("timeout", "sleep 30", 1024, 100, false, "timed_out"),
        ("cancel", "sleep 30", 1024, 30000, true, "cancelled"),
        (
            "limit",
            "while true; do printf '0123456789'; done",
            1024,
            30000,
            false,
            "log_limit",
        ),
    ] {
        let temp = Temp::new();
        let store = temp.store();
        let mut request = shell_spec(id, script);
        request["timeout_ms"] = json!(timeout);
        request["max_log_bytes"] = json!(limit);
        request["log_limit_policy"] = json!("terminate");
        store.create(&request, |_| Ok(())).unwrap();
        let dir = store.directory(id).unwrap();
        let worker = std::thread::spawn(move || worker::run(&dir));
        let started = Instant::now();
        if cancel {
            while store.status(id).unwrap()["state"] == "starting" {
                assert!(started.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(10));
            }
            store.call("cancel_process", &json!({"job_id":id})).unwrap();
        }
        worker.join().unwrap().unwrap();
        let state = store.status(id).unwrap();
        assert_eq!(state["state"], expected, "{state}");
        assert_eq!(state["termination_requested"], true);
        assert_eq!(state["termination_reason"], expected);
        assert!(state["signal"].as_i64().is_some());
        assert_eq!(state["process_tree_cleanup"], "succeeded");
        assert!(state["stdout_bytes"].as_u64().unwrap() <= limit);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

#[test]
#[cfg(unix)]
fn truncated_logs_preserve_real_exit_status_and_report_while_running() {
    for code in [0, 7] {
        let temp = Temp::new();
        let store = temp.store();
        let mut request = shell_spec("noisy", &format!(
            "head -c 65536 /dev/zero; head -c 65536 /dev/zero >&2; sleep 2; exit {code}"
        ));
        request["max_log_bytes"] = json!(1024);
        store.create(&request, |_| Ok(())).unwrap();
        let dir = store.directory("noisy").unwrap();
        let worker = std::thread::spawn(move || worker::run(&dir));
        let started = Instant::now();
        loop {
            let state = store.status("noisy").unwrap();
            if state["logs_truncated"] == true {
                assert_eq!(state["state"], "running", "{state}");
                assert!(state["exit_code"].is_null());
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(20));
        }
        worker.join().unwrap().unwrap();
        let state = store.status("noisy").unwrap();
        assert_eq!(state["state"], "exited", "{state}");
        assert_eq!(state["exit_code"], code);
        assert_eq!(state["success"], code == 0);
        assert_eq!(state["log_limit_policy"], "truncate");
        assert_eq!(state["logs_truncated"], true);
        assert_eq!(state["stdout_bytes"], 1024);
        assert_eq!(state["stderr_bytes"], 1024);
    }
}

#[test]
#[cfg(unix)]
fn cancelling_kills_grandchildren_before_they_write() {
    let temp = Temp::new();
    let store = temp.store();
    let request = shell_spec("tree", "(sleep 1; echo leaked > marker) & wait");
    let mut request = request;
    request["cwd"] = json!(temp.0);
    request["timeout_ms"] = json!(100);
    store.create(&request, |_| Ok(())).unwrap();
    worker::run(&store.directory("tree").unwrap()).unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    assert!(!temp.0.join("marker").exists());
}

#[test]
fn workspace_seals_sources_and_rejects_conflicts_and_path_escapes() {
    let temp = Temp::new();
    let store = temp.store();
    let request = json!({"workspace_id":"project","source_revision":"commit-123"});
    let created = workspace::call(&store, "create_workspace", &request, |_| panic!()).unwrap();
    let source = PathBuf::from(created["paths"]["source"].as_str().unwrap());
    std::fs::write(source.join("main.txt"), "source version one").unwrap();
    let sealed = workspace::call(&store, "seal_workspace", &request, |_| panic!()).unwrap();
    assert_eq!(sealed["source"]["entries"], 1);
    assert_eq!(store.list().unwrap()["jobs"].as_array().unwrap().len(), 0);
    assert!(workspace::call(
        &store,
        "create_workspace",
        &json!({"workspace_id":"project","source_revision":"other"}),
        |_| panic!()
    )
    .is_err());
    let run = json!({"workspace_id":"project","job_id":"build","session":"test","executable":"test","cwd":"../escape"});
    assert!(workspace::call(&store, "run_workspace_process", &run, |_| panic!()).is_err());
    let mut run = run;
    run["cwd"] = json!("build");
    std::fs::write(source.join("main.txt"), "changed").unwrap();
    assert!(workspace::call(&store, "run_workspace_process", &run, |_| panic!()).is_err());
    assert!(!store.directory("build").unwrap().exists());
    workspace::call(&store, "seal_workspace", &request, |_| panic!()).unwrap();
    workspace::call(&store, "run_workspace_process", &run, |_| Ok(())).unwrap();
    assert!(workspace::call(&store, "seal_workspace", &request, |_| panic!()).is_err());
    assert!(workspace::call(&store, "remove_workspace", &request, |_| panic!()).is_err());
    let mut second = run.clone();
    second["job_id"] = json!("second");
    assert!(workspace::call(&store, "run_workspace_process", &second, |_| panic!()).is_err());
    assert!(!store.directory("second").unwrap().exists());
    workspace::call(&store, "run_workspace_process", &run, |_| {
        panic!("idempotent retry launched")
    })
    .unwrap();
}

#[test]
#[cfg(unix)]
fn workspace_commands_release_lease_and_artifacts_are_bound_to_latest_job() {
    use sha2::{Digest, Sha256};
    let temp = Temp::new();
    let store = temp.store();
    let workspace_args = json!({"workspace_id":"project","source_revision":"commit-123"});
    let created =
        workspace::call(&store, "create_workspace", &workspace_args, |_| panic!()).unwrap();
    let source = PathBuf::from(created["paths"]["source"].as_str().unwrap());
    std::fs::write(source.join("main.txt"), "source").unwrap();
    workspace::call(&store, "seal_workspace", &workspace_args, |_| panic!()).unwrap();
    let mut run = shell_spec("build", "printf artifact > ../artifacts/app.bin");
    run["workspace_id"] = json!("project");
    run["cwd"] = json!("build");
    workspace::call(&store, "run_workspace_process", &run, |_| Ok(())).unwrap();
    worker::run(&store.directory("build").unwrap()).unwrap();
    assert_eq!(store.status("build").unwrap()["source_unchanged"], true);
    let args = json!({"workspace_id":"project","job_id":"build","paths":["artifacts/app.bin"]});
    let manifest = workspace::call(&store, "get_artifact_manifest", &args, |_| panic!()).unwrap();
    assert_eq!(
        manifest["files"][0]["sha256"],
        format!("{:x}", Sha256::digest(b"artifact"))
    );
    let mut escaped = args.clone();
    escaped["paths"] = json!(["artifacts/../../outside"]);
    assert!(workspace::call(&store, "get_artifact_manifest", &escaped, |_| panic!()).is_err());
    std::os::unix::fs::symlink("/etc/passwd", source.join("link")).unwrap();
    assert!(workspace::call(&store, "seal_workspace", &workspace_args, |_| panic!()).is_err());
    std::fs::remove_file(source.join("link")).unwrap();
    run["job_id"] = json!("second");
    run["args"] = json!(["-c", "printf changed > ../source/main.txt"]);
    workspace::call(&store, "run_workspace_process", &run, |_| Ok(())).unwrap();
    worker::run(&store.directory("second").unwrap()).unwrap();
    assert_eq!(store.status("second").unwrap()["source_unchanged"], false);
    assert!(workspace::call(&store, "get_artifact_manifest", &args, |_| panic!()).is_err());
    workspace::call(&store, "remove_workspace", &workspace_args, |_| panic!()).unwrap();
    assert_eq!(store.status("build").unwrap()["state"], "exited");
}

#[test]
#[cfg(unix)]
fn generated_outputs_are_excluded_but_source_changes_are_still_detected() {
    let temp = Temp::new();
    let store = temp.store();
    let request = json!({"workspace_id":"generated","source_revision":"test","source_excludes":["dist",".cache"]});
    let created = workspace::call(&store, "create_workspace", &request, |_| panic!()).unwrap();
    let source = PathBuf::from(created["paths"]["source"].as_str().unwrap());
    std::fs::write(source.join("main.txt"), "original").unwrap();
    let seal = workspace::call(&store, "seal_workspace", &request, |_| panic!()).unwrap();
    std::fs::create_dir(source.join("dist")).unwrap();
    for index in 0..4100 {
        std::fs::write(source.join("dist").join(index.to_string()), "output").unwrap();
    }
    let mut run = shell_spec("generated", "printf finished");
    run["workspace_id"] = json!("generated");
    run["cwd"] = json!("build");
    workspace::call(&store, "run_workspace_process", &run, |_| Ok(())).unwrap();
    worker::run(&store.directory("generated").unwrap()).unwrap();
    let state = store.status("generated").unwrap();
    assert_eq!(state["success"], true);
    assert_eq!(state["source_verification"]["state"], "passed");
    let retained = workspace::call(
        &store,
        "seal_workspace",
        &json!({"workspace_id":"generated"}),
        |_| panic!(),
    )
    .unwrap();
    assert_eq!(retained["source"]["sha256"], seal["source"]["sha256"]);
    std::fs::write(source.join("main.txt"), "modified").unwrap();
    run["job_id"] = json!("changed");
    assert!(
        workspace::call(&store, "run_workspace_process", &run, |_| panic!())
            .unwrap_err()
            .contains("Source changed")
    );
    for path in ["../dist", "dist/", "dist/*", "C:dist", "", "dist\\cache"] {
        let invalid = json!({"workspace_id":"generated","source_excludes":[path]});
        assert!(workspace::call(&store, "seal_workspace", &invalid, |_| panic!()).is_err());
    }
}

#[test]
#[cfg(unix)]
fn failed_post_build_scan_preserves_command_success_and_releases_workspace() {
    let temp = Temp::new();
    let store = temp.store();
    let request = json!({"workspace_id":"overflow","source_revision":"test"});
    let created = workspace::call(&store, "create_workspace", &request, |_| panic!()).unwrap();
    workspace::call(&store, "seal_workspace", &request, |_| panic!()).unwrap();
    let mut run = shell_spec("overflow", "printf finished");
    run["workspace_id"] = json!("overflow");
    run["cwd"] = json!("build");
    workspace::call(&store, "run_workspace_process", &run, |_| Ok(())).unwrap();
    let source = PathBuf::from(created["paths"]["source"].as_str().unwrap());
    for index in 0..4100 {
        std::fs::write(source.join(index.to_string()), "generated").unwrap();
    }
    worker::run(&store.directory("overflow").unwrap()).unwrap();
    let state = store.status("overflow").unwrap();
    assert_eq!(state["state"], "exited");
    assert_eq!(state["exit_code"], 0);
    assert_eq!(state["success"], true);
    assert!(state["source_unchanged"].is_null());
    assert_eq!(state["source_verification"]["state"], "error");
    assert!(state["workspace_error"]
        .as_str()
        .unwrap()
        .contains("4096 entries"));
    let workspace = workspace::call(&store, "get_workspace", &request, |_| panic!()).unwrap();
    assert!(workspace["lease"].is_null());
}

#[test]
fn process_wait_reports_timeout_incremental_output_phase_and_stale_worker() {
    let temp = Temp::new();
    let store = temp.store();
    store.create(&spec("wait"), |_| Ok(())).unwrap();
    let args = json!({"job_id":"wait","timeout_ms":0,"max_bytes":3});
    let first = store.call("wait_for_process", &args).unwrap();
    assert_eq!(first["event"], "timeout");
    assert_eq!(first["job"]["state"], "starting");
    let dir = store.directory("wait").unwrap();
    std::fs::write(dir.join("stdout.log"), b"abcdef").unwrap();
    let output = store.call("wait_for_process", &args).unwrap();
    assert_eq!(output["event"], "output");
    assert_eq!(output["output"]["stdout"]["text"], "abc");
    assert_eq!(output["output"]["stdout"]["next_offset"], 3);
    let mut args = args;
    args["stdout_offset"] = json!(3);
    assert_eq!(
        store.call("wait_for_process", &args).unwrap()["output"]["stdout"]["text"],
        "def"
    );
    args["stdout_offset"] = json!(6);
    let mut state = store::read_json(&dir.join("state.json")).unwrap();
    state["phase"] = json!("environment_setup");
    store::write_json(&dir.join("state.json"), &state).unwrap();
    args["after_phase"] = json!("command");
    assert_eq!(
        store.call("wait_for_process", &args).unwrap()["event"],
        "phase_changed"
    );
    state["updated_at_ms"] = json!(0);
    store::write_json(&dir.join("state.json"), &state).unwrap();
    let unknown = store.call("wait_for_process", &args).unwrap();
    assert_eq!(unknown["event"], "unknown");
    assert_eq!(unknown["job"]["last_known_state"], "starting");
    assert!(unknown["job"]["heartbeat_age_ms"].as_u64().unwrap() > 30000);
}

#[test]
#[cfg(unix)]
fn process_wait_observes_completion_after_store_recreation() {
    let temp = Temp::new();
    let store = temp.store();
    store
        .create(&shell_spec("wait", "sleep 0.15; printf complete"), |_| {
            Ok(())
        })
        .unwrap();
    let dir = store.directory("wait").unwrap();
    let running = std::thread::spawn(move || worker::run(&dir));
    let restored = temp.store();
    let start = Instant::now();
    let mut args = json!({"job_id":"wait","timeout_ms":1000});
    loop {
        let result = restored.call("wait_for_process", &args).unwrap();
        args["after_state"] = result["job"]["state"].clone();
        args["stdout_offset"] = result["output"]["stdout"]["next_offset"].clone();
        if result["event"] == "completed" {
            assert_eq!(result["job"]["success"], true);
            assert_eq!(args["stdout_offset"], 8);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    running.join().unwrap().unwrap();
}

#[test]
fn worker_launch_failure_is_durable_and_never_replayed() {
    let temp = Temp::new();
    let store = temp.store();
    let result = store.create(&spec("denied"), |_| {
        Err(super::diagnostics::Failure::io("spawn_worker", std::io::Error::from_raw_os_error(13)))
    }).unwrap();
    assert_eq!(result["failure_stage"], "worker_launch");
    assert_eq!(result["failure"]["operation"], "spawn_worker");
    assert_eq!(result["failure"]["os_error"], 13);
    assert_eq!(result["termination_requested"], false);
    assert!(result["exit_code"].is_null());
    let recovered = temp.store().create(&spec("denied"), |_| panic!("must not replay")).unwrap();
    assert_eq!(recovered["failure"], result["failure"]);
}

#[cfg(unix)]
#[test]
fn spawn_failure_keeps_os_code_without_inventing_an_exit_code() {
    let temp = Temp::new();
    let store = temp.store();
    let mut request = shell_spec("missing", "exit 0");
    request["executable"] = json!(temp.0.join("does-not-exist"));
    store.create(&request, |_| Ok(())).unwrap();
    worker::run(&store.directory("missing").unwrap()).unwrap();
    let result = store.status("missing").unwrap();
    assert_eq!(result["state"], "failed");
    assert_eq!(result["failure_stage"], "command_start");
    assert_eq!(result["failure"]["os_error"], hbb_common::libc::ENOENT);
    assert!(result["exit_code"].is_null());
    assert_eq!(result["termination_requested"], false);
}

#[test]
fn wait_on_start_preserves_job_identity_and_never_cancels_or_relaunches() {
    let temp = Temp::new();
    let store = temp.store();
    let mut request = spec("short");
    request["wait_ms"] = json!(15001);
    assert!(model::validate("run_process", &request).is_err());
    request["wait_ms"] = json!(1);
    model::validate("run_process", &request).unwrap();
    let job = store.create(&request, |_| Ok(())).unwrap();
    let pending = wait::after_start(&store, job, 1).unwrap();
    assert_eq!(pending["state"], "starting");
    assert_eq!(pending["job_id"], "short");
    assert!(pending["success"].is_null());
    let dir = store.directory("short").unwrap();
    assert!(!dir.join("cancel.json").exists());
    let mut job = store.status("short").unwrap();
    job["state"] = json!("exited");
    job["exit_code"] = json!(42);
    job["success"] = json!(false);
    std::fs::write(dir.join("stdout.log"), b"short result").unwrap();
    store::write_json(&dir.join("state.json"), &job).unwrap();
    request["wait_ms"] = json!(15000);
    let job = store.create(&request, |_| panic!("job relaunched")).unwrap();
    assert_eq!(wait::after_start(&store, job.clone(), 0).unwrap(), job);
    STATUS_READS.with(|count| count.set(0));
    let completed = wait::after_start(&store, job, 15000).unwrap();
    STATUS_READS.with(|count| assert_eq!(count.get(), 0));
    let page = wait::call(&store, &json!({"job_id":"short","compact":true})).unwrap();
    STATUS_READS.with(|count| assert_eq!(count.get(), 1));
    assert_eq!(page["output"], completed["output"]);
    assert_eq!(completed["exit_code"], 42);
    assert_eq!(completed["success"], false);
    assert_eq!(completed["output"]["stdout"]["text"], "short result");
    assert!(completed["output"]["stdout"].get("data_base64").is_none());
}

#[test]
fn peer_catalog_matches_terminal_routes_and_platform_limits() {
    let report = capabilities::observe();
    let operations = report["operations"].as_array().unwrap();
    let expected: Vec<_> = rustdesk_agent_mcp::catalog::tools()
        .into_iter()
        .filter(|tool| model::is_tool(tool["name"].as_str().unwrap()))
        .filter(|tool| cfg!(windows) || tool["name"] != "reconcile_process")
        .map(|tool| tool["name"].clone())
        .collect();
    assert_eq!(operations.len(), if cfg!(windows) { 29 } else { 28 });
    assert_eq!(
        operations
            .iter()
            .map(|op| op["name"].clone())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(report["receipts"], true);
    for name in [
        "run_process",
        "run_workspace_process",
        "run_workspace_bundle",
    ] {
        let tool = operations.iter().find(|op| op["name"] == name).unwrap();
        let properties = &tool["inputSchema"]["properties"];
        assert_eq!(
            properties.get("environment_script").is_some(),
            cfg!(windows)
        );
        let shells = if cfg!(windows) {
            json!(["none", "cmd", "powershell"])
        } else {
            json!(["none"])
        };
        assert_eq!(properties["shell"]["enum"], shells);
    }
}

#[test]
fn capability_summary_keeps_peer_identity_and_omits_parameter_schemas() {
    let mut report = capabilities::observe();
    let full = report.clone();
    capabilities::summarize(&mut report);
    assert_eq!(report["executable_sha256"], full["executable_sha256"]);
    assert!(report.get("operations").is_none());
    assert_eq!(report["operation_names"].as_array().unwrap().len(), full["operations"].as_array().unwrap().len());
    assert!(report.to_string().len() < full.to_string().len() / 4);
    assert!(report["operation_names"].as_array().unwrap().contains(&json!("run_process")));
}

fn small_bundle() -> Value {
    let (cmd, args) = if cfg!(windows) {
        ("cmd.exe", json!(["/d", "/c", "copy /b input.txt ..\\artifacts\\out.txt"]))
    } else {
        ("/bin/sh", json!(["-c", "cp input.txt ../artifacts/out.txt"]))
    };
    json!({"session":"test","workspace_id":"quick","job_id":"one",
        "files":[{"path":"source/input.txt","text":"hello"}],
        "artifacts":["artifacts/out.txt"],"cleanup":true,"executable":cmd,"args":args})
}

#[test]
fn bundle_reconnect_recovers_artifact_without_relaunching_or_repeating_cleanup() {
    let temp = Temp::new();
    let store = temp.store();
    let mut args = small_bundle();
    let pending = bundle::start(&store, &args, |_| Ok(())).unwrap();
    assert!(bundle::finish(&store, &args, pending).get("bundle").is_none());
    worker::run(&store.directory("one").unwrap()).unwrap();
    args["session"] = json!("reconnected");
    args["wait_ms"] = json!(0);
    let status = bundle::start(&store, &args, |_| panic!()).unwrap();
    let done = bundle::finish(&store, &args, status);
    assert_eq!(done["bundle"]["artifacts"][0]["data_base64"], "aGVsbG8=", "{done}");
    assert_eq!(done["bundle"]["cleanup"], "removed", "{done}");
    let root = store.root.join(workspace::DIRECTORY).join("quick");
    assert!(!root.exists());
    std::fs::create_dir(&root).unwrap();
    let retry = bundle::start(&store, &args, |_| panic!()).unwrap();
    assert_eq!(bundle::finish(&store, &args, retry)["bundle"], done["bundle"]);
    assert!(root.exists());
    args["files"][0]["text"] = json!("different");
    assert!(bundle::start(&store, &args, |_| panic!()).is_err());
}

#[test]
fn bundle_preflight_rejects_aliases_bad_paths_and_existing_workspaces() {
    let temp = Temp::new();
    let store = temp.store();
    let root = store.root.join(workspace::DIRECTORY).join("quick");
    for path in ["source/../x", "source/aux.txt", "source/INPUT.TXT", "source/x:y"] {
        let mut args = small_bundle();
        args["files"].as_array_mut().unwrap().push(json!({"path":path,"text":"x"}));
        assert!(bundle::start(&store, &args, |_| panic!()).is_err());
        assert!(!root.exists());
    }
    let mut args = small_bundle();
    args["files"][0]["text"] = json!("测".repeat(6000));
    assert!(bundle::start(&store, &args, |_| panic!()).is_err());
    assert!(!root.exists());
    workspace::call(&store,"create_workspace",
        &json!({"workspace_id":"quick","source_revision":"mine"}), |_| panic!()).unwrap();
    assert!(bundle::start(&store, &small_bundle(), |_| panic!()).is_err());
    assert!(root.exists());
}

#[test]
fn bundle_retains_missing_extra_and_failed_outputs() {
    for case in ["missing","extra","failure"] {
        let temp = Temp::new();
        let store = temp.store();
        let mut args = small_bundle();
        if case == "missing" {
            args["artifacts"][0] = json!("artifacts/missing.txt");
        } else if case == "failure" {
            args["args"] = if cfg!(windows) { json!(["/d","/c","exit 7"]) } else { json!(["-c","exit 7"]) };
        }
        bundle::start(&store, &args, |_| Ok(())).unwrap();
        let root = store.root.join(workspace::DIRECTORY).join("quick");
        worker::run(&store.directory("one").unwrap()).unwrap();
        if case == "extra" {
            std::fs::write(root.join("reports/keep.txt"), b"mine").unwrap();
        }
        let done = bundle::finish(&store, &args, store.status("one").unwrap());
        match case {
            "extra" => {
                assert_eq!(done["bundle"]["cleanup"], "not_confirmed", "{done}");
                assert!(root.join("reports/keep.txt").exists());
            }
            "missing" => assert!(done["bundle_error"].is_string(), "{done}"),
            _ => assert_eq!(done["exit_code"], 7, "{done}"),
        }
        assert!(root.join("source/input.txt").exists());
    }
}

#[test]
#[ignore = "opt-in timing comparison, starts real local child processes"]
fn benchmark_workspace_bundle() {
    use sha2::{Digest, Sha256};
    let mut separate = Vec::new();
    let mut bundled = Vec::new();
    for round in 0..5 {
        for fast in [round % 2 == 0, round % 2 != 0] {
            let temp = Temp::new();
            let store = temp.store();
            let mut args = small_bundle();
            args["wait_ms"] = json!(3000);
            let start = std::time::Instant::now();
            let ready = json!({"workspace_id":"quick","source_revision":"example"});
            let invoke =
                |name, params: &Value| workspace::call(&store, name, params, |_| Ok(())).unwrap();
            if fast {
                bundle::start(&store, &args, |_| Ok(())).unwrap();
            } else {
                invoke("create_workspace", &ready);
                invoke(
                    "write_workspace_file",
                    &json!({
                        "workspace_id":"quick","path":"source/input.txt","total_bytes":5,
                        "sha256":format!("{:x}", Sha256::digest(b"hello")),
                        "offset":0,"data_base64":"aGVsbG8="
                    }),
                );
                invoke("seal_workspace", &ready);
                let mut run = args.clone();
                for key in ["files", "artifacts", "cleanup"] {
                    run.as_object_mut().unwrap().remove(key);
                }
                run["cwd"] = json!("source");
                invoke("run_workspace_process", &run);
            }
            worker::run(&store.directory("one").unwrap()).unwrap();
            let job = wait::after_start(&store, store.status("one").unwrap(), 3000).unwrap();
            assert_eq!(job["success"], true);
            if fast {
                let done = bundle::finish(&store, &args, job);
                assert_eq!(done["bundle"]["cleanup"], "removed");
                assert_eq!(done["bundle"]["artifacts"][0]["data_base64"], "aGVsbG8=");
                bundled.push(start.elapsed().as_micros());
            } else {
                let manifest = invoke(
                    "get_artifact_manifest",
                    &json!({
                        "workspace_id":"quick","job_id":"one","paths":["artifacts/out.txt"]
                    }),
                );
                let page = invoke(
                    "read_workspace_file",
                    &json!({
                        "workspace_id":"quick","path":"artifacts/out.txt","offset":0,"max_bytes":16384
                    }),
                );
                assert_eq!(page["chunk_sha256"], manifest["files"][0]["sha256"]);
                assert_eq!(page["data_base64"], "aGVsbG8=");
                invoke("remove_workspace", &json!({"workspace_id":"quick"}));
                separate.push(start.elapsed().as_micros());
            }
        }
    }
    println!("{}", json!({"separate_us":separate,"bundle_us":bundled}));
}
