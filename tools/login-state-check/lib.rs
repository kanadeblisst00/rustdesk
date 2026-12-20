//! Tests the production login detection modules without desktop SDK dependencies.
#![allow(dead_code)]

pub use libc;
pub use log;
use std::cell::RefCell;

#[path = "../../src/platform/breakdown.rs"]
mod breakdown;
#[path = "../../src/platform/linux_session_user.rs"]
mod linux_session_user;
#[path = "../../src/platform/macos_login_session.rs"]
mod macos_login_session;
#[path = "../../src/platform/windows/session_user.rs"]
mod windows_session_user;

fn set_breakdown_config_option(_key: &str, _value: &str) {}

fn notify_breakdown_system_message(_sig: i32, _info: &str) {}

const CMD_LOGINCTL: &str = "loginctl";

fn get_values_of_seat0(_: &[usize]) -> Vec<String> {
    vec!["test-session".into()]
}

#[derive(Default)]
struct Session {
    wts_username: Option<Vec<u16>>,
    system: bool,
    process_username: String,
}

thread_local! {
    static SESSION: RefCell<Session> = RefCell::new(Session::default());
}

fn is_root() -> bool {
    SESSION.with(|s| s.borrow().system)
}

fn username() -> String {
    SESSION.with(|s| s.borrow().process_username.clone())
}

// Emulate the existing C++ bridge's byte-count contract, including an empty
// successful response (one UTF-16 NUL) and a failed query (zero bytes).
#[no_mangle]
unsafe extern "C" fn get_session_user_info(buffer: *mut u16, capacity: u32, _: u32) -> u32 {
    SESSION.with(|s| {
        let s = s.borrow();
        let Some(units) = s.wts_username.as_ref() else {
            return 0;
        };
        let bytes = (units.len() * 2).min(capacity as usize);
        std::ptr::copy_nonoverlapping(units.as_ptr().cast::<u8>(), buffer.cast::<u8>(), bytes);
        bytes as u32
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configure(wts: Option<&str>, system: bool, process: &str) {
        SESSION.with(|s| {
            *s.borrow_mut() = Session {
                wts_username: wts.map(|name| name.encode_utf16().chain(Some(0)).collect()),
                system,
                process_username: process.into(),
            }
        });
    }

    #[test]
    fn windows_wts_failure_keeps_logged_in_process_user() {
        configure(None, false, "alice");
        assert_eq!(windows_session_user::get_session_username(1), "alice");
    }

    #[test]
    fn windows_successful_empty_query_does_not_fall_back() {
        configure(Some(""), false, "alice");
        assert_eq!(windows_session_user::get_session_username(1), "");
    }

    #[test]
    fn windows_system_process_does_not_become_a_logged_in_user() {
        configure(None, true, "SYSTEM");
        assert_eq!(windows_session_user::get_session_username(1), "");
    }

    #[test]
    fn windows_service_and_invalid_sessions_do_not_fall_back() {
        configure(None, false, "service-account");
        assert_eq!(windows_session_user::get_session_username(0), "");
        assert_eq!(windows_session_user::get_session_username(u32::MAX), "");
    }

    #[test]
    fn windows_session_owner_takes_precedence_over_process_identity() {
        configure(Some("rdp-user"), true, "SYSTEM");
        assert_eq!(windows_session_user::get_session_username(7), "rdp-user");
        configure(Some("console-user"), false, "run-as-admin");
        assert_eq!(
            windows_session_user::get_session_username(1),
            "console-user"
        );
    }

    #[test]
    fn windows_long_unicode_name_is_not_truncated_at_a_surrogate() {
        let name = format!("{}😀用户", "a".repeat(127));
        configure(Some(&name), false, "wrong-user");
        assert_eq!(windows_session_user::get_session_username(1), name);
    }

    #[test]
    fn windows_invalid_utf16_does_not_fall_back_to_another_account() {
        configure(None, false, "wrong-user");
        SESSION.with(|s| s.borrow_mut().wts_username = Some(vec![0xD800, 0]));
        assert_eq!(windows_session_user::get_session_username(1), "");
    }

    #[test]
    fn linux_no_active_user_is_prelogin_without_enumerating_passwd() {
        assert!(linux_session_user::is_prelogin(""));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_live_cg_session_query_matches_logged_in_guard() {
        let session = macos_login_session::current_cg_session();
        if session.login_done == Some(true) {
            assert!(!macos_login_session::should_run_server_for_session(
                0,
                session,
                Some(0),
            ));
            assert!(macos_login_session::should_run_server_for_session(
                501,
                session,
                Some(501),
            ));
        }
    }

    #[cfg(unix)]
    unsafe fn trigger_unmapped_segv_fault() {
        let len = 16384;
        let page = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        assert_ne!(page, libc::MAP_FAILED);
        assert_eq!(libc::munmap(page, len), 0);
        let _ = std::ptr::read_volatile(page as *const u8);
    }

    #[cfg(unix)]
    #[test]
    fn breakdown_signal_child_entry_point() {
        let Ok(mode) = std::env::var("RUSTDESK_BREAKDOWN_CHILD_MODE") else {
            return;
        };
        let marker = std::env::var("RUSTDESK_BREAKDOWN_MARKER").unwrap();
        match mode.as_str() {
            "software_raise" => {
                breakdown::register_breakdown_handler(move || {
                    std::fs::write(&marker, b"SOFTWARE_CALLBACK_OK").unwrap();
                });
                unsafe {
                    libc::raise(libc::SIGSEGV);
                }
            }
            "hardware_fault" => {
                breakdown::register_breakdown_handler(move || {
                    std::fs::write(&marker, b"HARDWARE_CALLBACK_OK").unwrap();
                });
                unsafe {
                    trigger_unmapped_segv_fault();
                }
            }
            "reentrant_fault" => {
                breakdown::register_breakdown_handler(move || {
                    std::fs::write(&marker, b"REENTRANT_ENTERED").unwrap();
                    unsafe {
                        trigger_unmapped_segv_fault();
                    }
                });
                unsafe {
                    trigger_unmapped_segv_fault();
                }
            }
            other => panic!("unexpected child mode: {other}"),
        }
    }

    #[cfg(unix)]
    fn run_breakdown_child(mode: &str) -> (std::process::ExitStatus, Vec<u8>) {
        let unique = format!(
            "rustdesk-breakdown-test-{}-{}-{}",
            mode,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let marker_path = std::env::temp_dir().join(unique);
        let exe = std::env::current_exe().unwrap();
        let status = std::process::Command::new(exe)
            .args([
                "--exact",
                "tests::breakdown_signal_child_entry_point",
                "--nocapture",
            ])
            .env("RUSTDESK_BREAKDOWN_CHILD_MODE", mode)
            .env("RUSTDESK_BREAKDOWN_MARKER", &marker_path)
            .status()
            .unwrap();
        let marker_bytes = std::fs::read(&marker_path).unwrap_or_default();
        let _ = std::fs::remove_file(&marker_path);
        (status, marker_bytes)
    }

    #[cfg(unix)]
    #[test]
    fn breakdown_handler_propagates_sigsegv_instead_of_exit_zero() {
        use std::os::unix::process::ExitStatusExt;

        let (sw_status, sw_marker) = run_breakdown_child("software_raise");
        assert_eq!(sw_marker, b"SOFTWARE_CALLBACK_OK");
        assert!(!sw_status.success());
        assert_eq!(sw_status.code(), None);
        assert_eq!(sw_status.signal(), Some(libc::SIGSEGV));

        let (hw_status, hw_marker) = run_breakdown_child("hardware_fault");
        assert_eq!(hw_marker, b"HARDWARE_CALLBACK_OK");
        assert!(!hw_status.success());
        assert_eq!(hw_status.code(), None);
        assert_eq!(hw_status.signal(), Some(libc::SIGSEGV));

        let (re_status, re_marker) = run_breakdown_child("reentrant_fault");
        assert_eq!(re_marker, b"REENTRANT_ENTERED");
        assert!(!re_status.success());
        assert_eq!(re_status.code(), None);
        assert_eq!(re_status.signal(), Some(libc::SIGSEGV));
    }
}
