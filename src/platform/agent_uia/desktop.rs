use rustdesk_agent_mcp::automation::{same_window, validate_window};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use windows::{
    core::{BOOL, PWSTR},
    Win32::{
        Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, RECT},
        System::{RemoteDesktop::ProcessIdToSessionId, StationsAndDesktops::*, Threading::*},
        UI::WindowsAndMessaging::*,
    },
};

fn is_default(handle: HDESK) -> bool {
    let mut name = [0u16; 256];
    let mut size = 0;
    unsafe {
        GetUserObjectInformationW(
            HANDLE(handle.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            std::mem::size_of_val(&name) as u32,
            Some(&mut size),
        )
        .is_ok()
            && name.starts_with(windows::core::w!("Default").as_wide())
            && name[7] == 0
    }
}

pub(super) fn check() -> Result<(), String> {
    unsafe {
        let mut session = 0;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session).map_err(|e| e.to_string())?;
        if session == 0 {
            return Err("UIA is unavailable in service session 0".into());
        }
        let input = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
            .map_err(|_| "Input desktop is unavailable")?;
        let allowed = is_default(input);
        CloseDesktop(input).map_err(|e| e.to_string())?;
        if !allowed || !GetThreadDesktop(GetCurrentThreadId()).is_ok_and(is_default) {
            return Err("UIA is unavailable on a locked or secure desktop".into());
        }
    }
    Ok(())
}

pub(super) fn foreground() -> Result<HWND, String> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        Err("No foreground window".into())
    } else {
        Ok(hwnd)
    }
}

fn class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n as usize])
}

pub(super) fn enumerate(taskbars: bool) -> Result<Vec<HWND>, String> {
    struct List {
        taskbars: bool,
        limit: usize,
        windows: Vec<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
        // EnumWindows calls synchronously on the enumerating thread.
        let list = &mut *(param.0 as *mut List);
        if IsWindowVisible(hwnd).as_bool()
            && (!list.taskbars
                || matches!(
                    class(hwnd).as_str(),
                    "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
                ))
        {
            list.windows.push(hwnd);
        }
        (list.windows.len() < list.limit).into()
    }
    let mut list = List {
        taskbars,
        limit: if taskbars { 64 } else { 129 },
        windows: Vec::new(),
    };
    let status = unsafe { EnumWindows(Some(visit), LPARAM((&mut list as *mut List) as isize)) };
    if list.windows.len() < list.limit {
        status.map_err(|e| e.to_string())?;
    }
    Ok(list.windows)
}

fn process(pid: u32) -> (Option<String>, Option<String>) {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (None, None);
        };
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let name = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )
        .ok()
        .and_then(|_| {
            std::path::Path::new(&String::from_utf16_lossy(&path[..len as usize]))
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        });
        let mut time = FILETIME::default();
        let started = GetProcessTimes(
            handle,
            &mut time,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        )
        .ok()
        .map(|_| {
            // Match DateTime.UtcTicks returned by the PowerShell provider.
            let ticks = ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64;
            (ticks + 504911232000000000).to_string()
        });
        if let Err(e) = CloseHandle(handle) {
            hbb_common::log::warn!("Closing window process: {e}");
        }
        (name, started)
    }
}

pub(super) fn info(hwnd: HWND) -> Value {
    unsafe {
        let mut title = [0u16; 1024];
        let n = GetWindowTextW(hwnd, &mut title);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let (name, started) = process(pid);
        let mut r = RECT::default();
        let bounds = GetWindowRect(hwnd, &mut r)
            .ok()
            .map(|_| json!({"x":r.left,"y":r.top,"width":r.right-r.left,"height":r.bottom-r.top}));
        json!({"handle":(hwnd.0 as usize).to_string(),"process_id":pid.to_string(),"process_name":name,"process_started":started,
            "title":String::from_utf16_lossy(&title[..n as usize]),"class_name":class(hwnd),
            "minimized":IsIconic(hwnd).as_bool(),"foreground":hwnd==GetForegroundWindow(),"bounds":bounds})
    }
}

pub(super) fn call(request: &Value) -> Result<Value, String> {
    match request["operation"].as_str() {
        Some("foreground") => Ok(json!({"active_window":foreground().ok().map(info)})),
        Some("windows") => {
            let windows = enumerate(false)?;
            let truncated = windows.len() > 128;
            let windows: Vec<_> = windows.into_iter().take(128).map(info).collect();
            Ok(json!({"windows":windows,"truncated":truncated}))
        }
        Some("focus_window") => unsafe {
            let target = &request["element"];
            validate_window(target)?;
            let hwnd = HWND(
                target["handle"]
                    .as_str()
                    .and_then(|s| s.parse::<usize>().ok())
                    .ok_or("Bad handle")? as _,
            );
            let current = info(hwnd);
            if !IsWindowVisible(hwnd).as_bool()
                || !same_window(target, &current)
                || target["title"] != current["title"]
            {
                return Err("STALE_TARGET: window identity changed".into());
            }
            check()?;
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
            let start = Instant::now();
            while GetForegroundWindow() != hwnd && start.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(20));
            }
            check()?;
            let observed = foreground().ok();
            Ok(
                json!({"focused":observed==Some(hwnd)&&!IsIconic(hwnd).as_bool(),"active_window":observed.map(info)}),
            )
        },
        _ => Err("Unknown window operation".into()),
    }
}
