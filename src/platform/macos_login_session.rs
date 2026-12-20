#[cfg(target_os = "macos")]
use std::{ffi::c_void, ptr};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CgSessionState {
    pub on_console: Option<bool>,
    pub login_done: Option<bool>,
}

pub(super) fn should_run_server_for_session(
    euid: u32,
    session: CgSessionState,
    active_console_uid: Option<u32>,
) -> bool {
    if euid != 0 {
        return true;
    }
    if session.on_console == Some(false) {
        return false;
    }
    if session.login_done == Some(true) {
        return false;
    }
    if active_console_uid.is_some_and(|uid| uid != 0) {
        return false;
    }
    true
}

#[cfg(target_os = "macos")]
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
// CGSession.h defines kCGSessionOnConsoleKey as "kCGSSessionOnConsoleKey" (two 'S's)
// and kCGSessionLoginDoneKey as "kCGSessionLoginDoneKey" (one 'S').
#[cfg(target_os = "macos")]
const CG_SESSION_ON_CONSOLE_KEY: &str = "kCGSSessionOnConsoleKey";
#[cfg(target_os = "macos")]
const CG_SESSION_LOGIN_DONE_KEY: &str = "kCGSessionLoginDoneKey";

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *const c_void;
}

#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> *const c_void;
    fn CFDictionaryGetValueIfPresent(
        the_dict: *const c_void,
        key: *const c_void,
        value: *mut *const c_void,
    ) -> u8;
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(boolean: *const c_void) -> u8;
    fn CFRelease(cf: *const c_void);
}

#[cfg(target_os = "macos")]
struct CfGuard(*const c_void);

#[cfg(target_os = "macos")]
impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

#[cfg(target_os = "macos")]
fn dict_bool(dict: *const c_void, key: &str) -> Option<bool> {
    let cf_key = unsafe {
        CFStringCreateWithBytes(
            ptr::null(),
            key.as_ptr(),
            key.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    if cf_key.is_null() {
        return None;
    }
    let _cf_key_guard = CfGuard(cf_key);
    let mut value: *const c_void = ptr::null();
    let present = unsafe { CFDictionaryGetValueIfPresent(dict, cf_key, &mut value) };
    if present == 0 || value.is_null() {
        return None;
    }
    let is_bool = unsafe { CFGetTypeID(value) == CFBooleanGetTypeID() };
    if !is_bool {
        return None;
    }
    Some(unsafe { CFBooleanGetValue(value) != 0 })
}

#[cfg(target_os = "macos")]
pub(super) fn current_cg_session() -> CgSessionState {
    let dict = unsafe { CGSessionCopyCurrentDictionary() };
    if dict.is_null() {
        return CgSessionState {
            on_console: None,
            login_done: None,
        };
    }
    let _dict_guard = CfGuard(dict);
    CgSessionState {
        on_console: dict_bool(dict, CG_SESSION_ON_CONSOLE_KEY),
        login_done: dict_bool(dict, CG_SESSION_LOGIN_DONE_KEY),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_root_server_is_always_allowed() {
        assert!(should_run_server_for_session(
            501,
            CgSessionState {
                on_console: Some(false),
                login_done: Some(true),
            },
            Some(502),
        ));
    }

    #[test]
    fn offscreen_root_loginwindow_is_rejected() {
        assert!(!should_run_server_for_session(
            0,
            CgSessionState {
                on_console: Some(false),
                login_done: Some(false),
            },
            Some(501),
        ));
        assert!(!should_run_server_for_session(
            0,
            CgSessionState {
                on_console: Some(false),
                login_done: Some(false),
            },
            Some(0),
        ));
    }

    #[test]
    fn root_server_is_rejected_when_console_belongs_to_logged_in_user() {
        assert!(!should_run_server_for_session(
            0,
            CgSessionState {
                on_console: Some(true),
                login_done: Some(false),
            },
            Some(501),
        ));
        assert!(!should_run_server_for_session(
            0,
            CgSessionState {
                on_console: None,
                login_done: None,
            },
            Some(501),
        ));
    }

    #[test]
    fn root_server_is_rejected_in_post_login_session() {
        assert!(!should_run_server_for_session(
            0,
            CgSessionState {
                on_console: Some(true),
                login_done: Some(true),
            },
            Some(0),
        ));
    }

    #[test]
    fn console_prelogin_root_server_is_allowed() {
        assert!(should_run_server_for_session(
            0,
            CgSessionState {
                on_console: Some(true),
                login_done: Some(false),
            },
            Some(0),
        ));
        assert!(should_run_server_for_session(
            0,
            CgSessionState {
                on_console: None,
                login_done: None,
            },
            None,
        ));
    }
}
