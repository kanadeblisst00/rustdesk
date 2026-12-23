use rustdesk_agent_mcp::{automation, catalog, process, workspace};
use serde_json::json;

const SESSION: &str = "get_capabilities wait_for_session_ready list_connections connect_device
    get_connection_info disconnect_device input_password submit_2fa list_displays select_display
    screenshot start_recording get_recording_status stop_recording mouse_move mouse_click
    mouse_drag mouse_scroll keyboard_input keyboard_hotkey clipboard_get clipboard_set
    terminal_open terminal_input terminal_output terminal_resize terminal_close file_list
    file_directory file_transfer file_create_directory file_rename file_remove file_cancel_job
    file_confirm_override get_recent_events wait_for_event execute_actions";
const UIA: &str = "run_ui_steps list_windows get_foreground_window focus_window get_ui_tree
    get_ui_state find_ui_element find_element click_text invoke_ui_element set_ui_value";
const PROCESS: &str = "run_process get_process_status reconcile_process wait_for_process
    extend_process_timeout list_processes read_process_output cancel_process remove_process
    remove_processes read_remote_file get_environment probe_environment";
const WORKSPACE: &str = "create_workspace get_workspace begin_workspace_download
    get_workspace_download remove_workspace_download read_workspace_download finish_workspace_download
    get_workspace_upload write_workspace_file read_workspace_file seal_workspace get_artifact_manifest
    publish_artifact remove_workspace run_workspace_process run_workspace_bundle";
const LOCAL: &str = "get_local_status connect_local disconnect_session stop_local";
const READ_ONLY: &str =
    "get_capabilities wait_for_session_ready list_connections get_connection_info
    list_displays screenshot get_recording_status clipboard_get terminal_output file_list
    file_directory get_recent_events wait_for_event list_windows get_foreground_window get_ui_tree
    get_ui_state find_ui_element find_element get_process_status wait_for_process list_processes
    read_process_output read_remote_file get_environment get_workspace get_workspace_download
    read_workspace_download get_workspace_upload read_workspace_file get_artifact_manifest
    get_local_status";

#[test]
fn public_order_routes_and_permissions_are_stable() {
    let tools = catalog::tools();
    let expected = [
        SESSION,
        UIA,
        PROCESS,
        "recover_processes",
        WORKSPACE,
        if cfg!(feature = "local") { LOCAL } else { "" },
    ];
    let names = tools.iter().map(|t| t["name"].as_str().unwrap());
    assert_eq!(
        names.collect::<Vec<_>>(),
        expected
            .into_iter()
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>()
    );
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        let in_group = |group: &str| group.split_whitespace().any(|item| item == name);
        assert_eq!(automation::is_tool(name), in_group(UIA), "{name}");
        assert_eq!(workspace::is_tool(name), in_group(WORKSPACE), "{name}");
        assert_eq!(
            process::is_tool(name),
            in_group(PROCESS) || in_group(WORKSPACE),
            "{name}"
        );
        let read = in_group(READ_ONLY);
        let registered = catalog::lookup(name).unwrap();
        assert_eq!(registered.access == catalog::Access::Read, read, "{name}");
        assert_eq!(&registered.definition, tool, "{name}");
        assert_eq!(
            tool["annotations"],
            json!({
                "readOnlyHint": read, "destructiveHint": !read && name != "recover_processes",
                "openWorldHint": true
            }),
            "{name}"
        );
        let schema = &tool["inputSchema"];
        let session = !matches!(
            name,
            "get_capabilities"
                | "list_connections"
                | "connect_device"
                | "recover_processes"
                | "get_local_status"
                | "connect_local"
                | "stop_local"
        );
        assert_eq!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("session")),
            session,
            "{name}"
        );
        assert_eq!(
            schema["properties"].get("session").is_some(),
            session || name == "get_capabilities",
            "{name}"
        );
    }
}

#[test]
fn command_variants_share_options_but_keep_their_own_paths_and_defaults() {
    let tools = catalog::tools();
    let schema = |name: &str| &tools.iter().find(|t| t["name"] == name).unwrap()["inputSchema"];
    let direct = schema("run_process");
    let workspace = schema("run_workspace_process");
    let bundle = schema("run_workspace_bundle");
    assert_eq!(
        direct["required"],
        json!(["job_id", "executable", "cwd", "session"])
    );
    assert_eq!(
        workspace["required"],
        json!(["session", "workspace_id", "job_id", "executable"])
    );
    assert_eq!(
        bundle["required"],
        json!(["session", "workspace_id", "job_id", "executable", "files"])
    );
    let mut expected = direct["properties"].clone();
    assert_eq!(expected["cwd"]["maxLength"], 32768);
    assert_eq!(expected["wait_ms"]["default"], 0);
    expected["cwd"]["maxLength"] = json!(4096);
    expected["workspace_id"] = expected["job_id"].clone();
    assert_eq!(workspace["properties"], expected);
    expected.as_object_mut().unwrap().remove("cwd");
    expected["wait_ms"]["default"] = json!(3000);
    let mut actual = bundle["properties"].clone();
    for field in ["files", "artifacts", "cleanup"] {
        assert!(actual.as_object_mut().unwrap().remove(field).is_some());
    }
    assert_eq!(actual, expected);
}

#[test]
fn registry_is_shared_but_list_results_are_isolated() {
    let command = catalog::lookup("run_process").unwrap();
    let other = std::thread::spawn(|| catalog::lookup("run_process").unwrap())
        .join()
        .unwrap();
    assert!(std::ptr::eq(command, other));
    let mut public = catalog::tools();
    public[0]["inputSchema"] = json!(null);
    assert!(catalog::lookup("get_capabilities").unwrap().definition["inputSchema"].is_object());
    assert!(catalog::lookup("not_a_tool").is_none());
    assert_eq!(
        catalog::lookup("recover_processes").unwrap().route,
        catalog::Route::Recovery
    );
    let names: Vec<_> = catalog::peer_tools()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        PROCESS
            .split_whitespace()
            .chain(WORKSPACE.split_whitespace())
            .collect::<Vec<_>>()
    );
}

#[test]
fn controller_recovery_cannot_be_dispatched_as_a_peer_operation() {
    let args = json!({"device_id":"example"});
    process::validate("recover_processes", &args).unwrap();
    assert!(process::validate_peer_operation("recover_processes", &args).is_err());
    process::validate_peer_operation("get_process_capabilities", &json!({"session":"s"})).unwrap();
    assert!(process::validate_peer_operation("get_capabilities", &json!({})).is_err());
    assert_eq!(
        process::validate_peer_operation("reconcile_process", &json!({"session":"s","job_id":"j"}))
            .is_ok(),
        cfg!(windows)
    );
}
