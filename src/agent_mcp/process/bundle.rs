use super::{
    diagnostics::Failure,
    store::{self, Store},
    workspace,
};
use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs, path::Path};

fn access(store: &Store, name: &str, args: &Value) -> Result<Value, String> {
    workspace::call(store, name, args, |_| {
        Err(Failure::message("bundle", "Unexpected launch"))
    })
}

fn filename(path: &Value, folder: &str) -> Result<String, String> {
    let path = path.as_str().ok_or("Missing bundle path")?;
    let name = path
        .strip_prefix(folder)
        .ok_or("Invalid bundle directory")?;
    if name.is_empty()
        || name.starts_with('.')
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    {
        return Err("Bundle paths require a single ordinary file name".into());
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit())
    {
        return Err("Reserved Windows device name".into());
    }
    Ok(path.to_ascii_lowercase())
}

fn digest(args: &Value) -> Result<String, String> {
    let mut spec = args.clone();
    let fields = spec.as_object_mut().ok_or("Invalid bundle")?;
    fields.remove("session");
    fields.remove("wait_ms");
    Ok(format!("{:x}", Sha256::digest(spec.to_string())))
}

pub(super) fn start(
    store: &Store,
    args: &Value,
    launch: impl FnOnce(&Path) -> Result<(), Failure>,
) -> Result<Value, String> {
    rustdesk_agent_mcp::process::validate("run_workspace_bundle", args)?;
    let id = args["workspace_id"]
        .as_str()
        .ok_or("Missing workspace ID")?;
    let job = store.directory(args["job_id"].as_str().ok_or("Missing job ID")?)?;
    let hash = digest(args)?;
    if job.try_exists().map_err(|e| e.to_string())? {
        let receipt = store::read_json(&job.join("bundle.json"))?;
        if receipt["digest"] != hash {
            return Err("Bundle job ID already exists with different parameters".into());
        }
        return store.status(args["job_id"].as_str().ok_or("Missing job ID")?);
    }
    if super::recovery_record::exists(&job)? {
        return Err("Missing original job directory; query the same job ID".into());
    }
    let root = store.root.join(workspace::DIRECTORY).join(id);
    if fs::symlink_metadata(&root)
        .err()
        .map_or(true, |e| e.kind() != std::io::ErrorKind::NotFound)
    {
        return Err("A bundle requires a new, unused workspace ID".into());
    }
    let files = args["files"].as_array().ok_or("Missing files")?;
    let mut paths = HashSet::new();
    let mut total = 0;
    for file in files {
        if !paths.insert(filename(&file["path"], "source/")?) {
            return Err("Duplicate source file".into());
        }
        let n = file["text"].as_str().ok_or("Missing text")?.len();
        total += n;
        if n > 16384 || total > 65536 {
            return Err("Bundle exceeds 16 KiB per file or 64 KiB total".into());
        }
    }
    for path in args["artifacts"].as_array().into_iter().flatten() {
        if !paths.insert(filename(path, "artifacts/")?) {
            return Err("Duplicate artifact".into());
        }
    }
    let mut command = args.clone();
    let fields = command.as_object_mut().ok_or("Missing command")?;
    for field in ["files", "artifacts", "cleanup"] {
        fields.remove(field);
    }
    command["cwd"] = json!("source");
    let mut preflight = command.clone();
    preflight
        .as_object_mut()
        .ok_or("Missing command")?
        .remove("workspace_id");
    preflight["cwd"] = json!(root.join("source"));
    rustdesk_agent_mcp::process::validate("run_process", &preflight)?;
    let revision = format!("bundle-{}", uuid::Uuid::new_v4());
    let create = json!({"workspace_id":id,"source_revision":revision});
    access(store, "create_workspace", &create)?;
    for file in files {
        let bytes = file["text"].as_str().ok_or("Missing text")?.as_bytes();
        access(
            store,
            "write_workspace_file",
            &json!({"workspace_id":id,"path":file["path"],"total_bytes":bytes.len(),"offset":0,
            "sha256":format!("{:x}",Sha256::digest(bytes)),"data_base64":STANDARD.encode(bytes)}),
        )?;
    }
    access(store, "seal_workspace", &create)?;
    workspace::call(store, "run_workspace_process", &command, |dir| {
        store::write_json(
            &dir.join("bundle.json"),
            &json!({"digest":hash,"revision":revision}),
        )
        .map_err(|e| Failure::message("save_bundle_identity", e))?;
        launch(dir)
    })
}

fn collect(store: &Store, args: &Value, job: &Value) -> Result<Value, String> {
    let id = args["workspace_id"].as_str().ok_or("Missing workspace")?;
    let job_dir = store.directory(args["job_id"].as_str().ok_or("Missing job")?)?;
    let receipt = store::read_json(&job_dir.join("bundle.json"))?;
    if receipt["digest"] != digest(args)? {
        return Err("Bundle identity changed".into());
    }
    let saved = job_dir.join("bundle-result.json");
    if saved.try_exists().map_err(|e| e.to_string())? {
        return store::read_json(&saved);
    }
    let root = store.root.join(workspace::DIRECTORY).join(id);
    let info = access(store, "get_workspace", args)?;
    if info["lease"] != Value::Null
        || info["source_revision"] != receipt["revision"]
        || info["latest_job_id"] != args["job_id"]
        || info["paths"]["root"] != json!(root)
        || info["source"]["sha256"] != job["source_sha256"]
    {
        return Err("Workspace is busy or identity changed; inspect before collecting".into());
    }
    let mut artifacts = Vec::new();
    for path in args["artifacts"].as_array().into_iter().flatten() {
        let page = access(
            store,
            "read_workspace_file",
            &json!({"workspace_id":id,"path":path,"offset":0,"max_bytes":16384}),
        )?;
        if page["eof"] != true {
            return Err("Artifact exceeds 16 KiB; use read_workspace_file".into());
        }
        let manifest = access(
            store,
            "get_artifact_manifest",
            &json!({"workspace_id":id,"job_id":args["job_id"],"paths":[path]}),
        )?;
        let entry = &manifest["files"][0];
        if page["total_bytes"] != entry["bytes"] || page["chunk_sha256"] != entry["sha256"] {
            return Err("Artifact changed during collection".into());
        }
        artifacts.push(json!({"path":path,"bytes":entry["bytes"],"sha256":entry["sha256"],"data_base64":page["data_base64"]}));
    }
    let mut result = json!({"artifacts":artifacts,"workspace_id":id,"cleanup":"retained"});
    if args["cleanup"] == true {
        // A lost reply must remain recoverable even after the workspace is removed.
        result["cleanup"] = json!("pending");
        store::write_json(&saved, &result)?;
        match cleanup(store, args, &root, &artifacts, &info) {
            Ok(()) => result["cleanup"] = json!("removed"),
            Err(e) => {
                result["cleanup"] = json!("not_confirmed");
                result["cleanup_error"] = json!(e);
            }
        }
    }
    store::write_json(&saved, &result)?;
    Ok(result)
}

fn cleanup(
    store: &Store,
    args: &Value,
    root: &Path,
    artifacts: &[Value],
    info: &Value,
) -> Result<(), String> {
    let mut expected = std::collections::HashMap::new();
    for f in args["files"].as_array().ok_or("Missing files")? {
        expected.insert(
            f["path"].as_str().ok_or("Missing path")?,
            format!(
                "{:x}",
                Sha256::digest(f["text"].as_str().ok_or("Missing text")?)
            ),
        );
    }
    for f in artifacts {
        expected.insert(
            f["path"].as_str().ok_or("Missing path")?,
            f["sha256"].as_str().ok_or("Missing hash")?.to_owned(),
        );
    }
    let mut verified = Vec::new();
    let mut dirs = Vec::new();
    let mut budget = workspace::Budget::new(256 * 1024);
    let inspect =
        || -> Result<_, std::io::Error> { fs::read_dir(root)?.collect::<Result<Vec<_>, _>>() };
    for entry in inspect().map_err(|e| e.to_string())? {
        let name = entry.file_name();
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if name == "workspace.json" && kind.is_file() {
            continue;
        }
        if !kind.is_dir()
            || !matches!(
                name.to_str(),
                Some("source" | "build" | "reports" | "artifacts" | ".uploads")
            )
        {
            return Err("Unexpected workspace entry; retained".into());
        }
        dirs.push(entry.path());
        for child in fs::read_dir(entry.path()).map_err(|e| e.to_string())? {
            let child = child.map_err(|e| e.to_string())?;
            let key = format!(
                "{}/{}",
                name.to_string_lossy(),
                child.file_name().to_string_lossy()
            );
            let hash = expected
                .remove(key.as_str())
                .ok_or("Uncollected files present; retained")?;
            if !child.file_type().map_err(|e| e.to_string())?.is_file()
                || workspace::hash_file(&child.path(), &mut budget)?.1 != hash
            {
                return Err("Workspace file changed; retained".into());
            }
            verified.push((key, hash));
        }
    }
    if !expected.is_empty() || access(store, "get_workspace", args)? != *info {
        return Err("Workspace changed; retained".into());
    }
    // Never recursively delete new files that appeared after the inventory.
    let mut budget = workspace::Budget::new(256 * 1024);
    for (name, hash) in verified {
        let path = workspace::relative(root, &name)?;
        if workspace::hash_file(&path, &mut budget)?.1 != hash {
            return Err("File changed during cleanup".into());
        }
        fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    for path in dirs {
        fs::remove_dir(path).map_err(|e| e.to_string())?;
    }
    fs::remove_file(root.join("workspace.json")).map_err(|e| e.to_string())?;
    fs::remove_dir(root).map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn finish(store: &Store, args: &Value, mut job: Value) -> Value {
    if job["success"] == true && job["source_unchanged"] == true && store::terminal(&job) {
        match collect(store, args, &job) {
            Ok(result) => job["bundle"] = result,
            Err(e) => job["bundle_error"] = json!(e),
        }
    }
    job
}
