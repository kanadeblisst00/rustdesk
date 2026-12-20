#![cfg_attr(debug_assertions, allow(dead_code))]

use super::{libc, log, notify_breakdown_system_message, set_breakdown_config_option};
use std::{
    backtrace::Backtrace,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};

static GLOBAL_CALLBACK: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
static HANDLING_SIGNAL: AtomicBool = AtomicBool::new(false);

pub(super) fn detect_crash_mitigations(stack: &str) -> (bool, bool) {
    let lower = stack.to_ascii_lowercase();
    let software_render = stack.contains("nouveau_pushbuf_kick")
        || lower.contains("nvidia")
        || stack.contains("gdk_window_end_draw_frame")
        || stack.contains("glGetString");
    let disable_hwcodec = lower.contains("nvidia")
        || lower.contains("amf")
        || lower.contains("mfx")
        || stack.contains("cuProfilerStop");
    (software_render, disable_hwcodec)
}

fn handle_breakdown(sig: i32) {
    let stack = Backtrace::force_capture().to_string();
    let (software_render, disable_hwcodec) = detect_crash_mitigations(&stack);
    let mut info = String::new();
    if software_render {
        set_breakdown_config_option("allow-always-software-render", "Y");
        info = "Always use software rendering will be set.".to_owned();
        log::info!("{}", info);
    }
    if disable_hwcodec {
        set_breakdown_config_option("enable-hwcodec", "N");
        info = "Perhaps hwcodec causing the crash, disable it first".to_owned();
        log::info!("{}", info);
    }
    log::error!("Got signal {} and exit. stack:\n{}", sig, stack);
    if !info.is_empty() {
        notify_breakdown_system_message(sig, &info);
    }
    if let Some(callback) = GLOBAL_CALLBACK.get() {
        callback();
    }
    log::logger().flush();
}

#[cfg(unix)]
unsafe fn reset_signal_to_default(sig: i32) {
    let mut action: libc::sigaction = std::mem::zeroed();
    action.sa_sigaction = libc::SIG_DFL;
    libc::sigemptyset(&mut action.sa_mask);
    action.sa_flags = 0;
    libc::sigaction(sig, &action, std::ptr::null_mut());
}

#[cfg(unix)]
unsafe fn unblock_signal(sig: i32) {
    let mut set: libc::sigset_t = std::mem::zeroed();
    libc::sigemptyset(&mut set);
    libc::sigaddset(&mut set, sig);
    libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
}

#[cfg(unix)]
unsafe fn reraise_default_signal(sig: i32) -> ! {
    // Re-deliver with SIG_DFL unmasked so macOS ReportCrash / core dumps record the signal
    // crash and launchd KeepAlive (SuccessfulExit=false) restarts the service instead of
    // treating exit(0) as a clean shutdown.
    reset_signal_to_default(sig);
    unblock_signal(sig);
    libc::raise(sig);
    libc::_exit(128 + sig)
}

#[cfg(unix)]
extern "C" fn breakdown_sigaction_handler(
    sig: i32,
    _siginfo: *mut libc::siginfo_t,
    _ucontext: *mut libc::c_void,
) {
    if HANDLING_SIGNAL.swap(true, Ordering::SeqCst) {
        unsafe {
            reraise_default_signal(sig);
        }
    }
    // Reset to SIG_DFL and unmask before heap/backtrace work: on Darwin, a secondary
    // synchronous SIGSEGV while SIGSEGV is still masked spins on the faulting PC.
    unsafe {
        reset_signal_to_default(sig);
        unblock_signal(sig);
    }
    handle_breakdown(sig);
    unsafe {
        reraise_default_signal(sig);
    }
}

#[cfg(windows)]
extern "C" fn breakdown_signal_handler(sig: i32) {
    if HANDLING_SIGNAL.swap(true, Ordering::SeqCst) {
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
        std::process::exit(128 + sig);
    }
    handle_breakdown(sig);
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
    std::process::exit(128 + sig);
}

pub fn register_breakdown_handler<T>(callback: T)
where
    T: Fn() + Send + Sync + 'static,
{
    let _ = GLOBAL_CALLBACK.set(Box::new(callback));
    #[cfg(unix)]
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = (breakdown_sigaction_handler
            as extern "C" fn(i32, *mut libc::siginfo_t, *mut libc::c_void))
            as libc::sighandler_t;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESETHAND | libc::SA_NODEFER;
        libc::sigaction(libc::SIGSEGV, &action, std::ptr::null_mut());
    }
    #[cfg(windows)]
    unsafe {
        libc::signal(
            libc::SIGSEGV,
            (breakdown_signal_handler as extern "C" fn(i32)) as libc::sighandler_t,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_and_hwcodec_frames_trigger_expected_mitigations() {
        assert_eq!(
            detect_crash_mitigations("0: nouveau_pushbuf_kick\n1: main"),
            (true, false)
        );
        assert_eq!(
            detect_crash_mitigations("0: libnvidia-encode.so\n1: main"),
            (true, true)
        );
        assert_eq!(
            detect_crash_mitigations("0: amf_enc_init\n1: main"),
            (false, true)
        );
        assert_eq!(
            detect_crash_mitigations("0: _cg_event_tap_callback_internal\n1: _main"),
            (false, false)
        );
    }
}
