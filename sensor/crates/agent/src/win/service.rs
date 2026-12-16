//! The Windows service manager's side: report running, stop on request, and
//! report how the agent ended so the service's recovery actions (set by
//! install.ps1: restart) apply to an update or a crash but not to a removal.

use super::{wide, SERVICE_NAME};
use std::sync::atomic::{AtomicPtr, Ordering};
use windows_sys::Win32::System::Services::*;

static HANDLE: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

fn report(state: u32, exit_code: i32) {
    let handle = HANDLE.load(Ordering::SeqCst);
    if handle.is_null() {
        return;
    }
    // 1066 (ERROR_SERVICE_SPECIFIC_ERROR) with the agent's own code: a
    // failure, so the recovery action runs.
    let (win32, specific) = if exit_code == 0 {
        (0, 0)
    } else {
        (1066, exit_code as u32)
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: win32,
        dwServiceSpecificExitCode: specific,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_RUNNING { 0 } else { 5000 },
    };
    // SAFETY: a handle from RegisterServiceCtrlHandlerExW and a valid status.
    unsafe { SetServiceStatus(handle, &status) };
}

/// Ends the service: a removal (3) and a clean stop are not failures.
fn stop_with(code: i32) {
    let reported = if code == crate::hostctl::EXIT_REMOVED {
        0
    } else {
        code
    };
    report(SERVICE_STOPPED, reported);
}

unsafe extern "system" fn handler(
    control: u32,
    _event: u32,
    _data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING, 0);
            crate::log::info("stopping", &[]);
            report(SERVICE_STOPPED, 0);
            std::process::exit(0);
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => 120, // ERROR_CALL_NOT_IMPLEMENTED
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut windows_sys::core::PWSTR) {
    let name = wide(SERVICE_NAME);
    // SAFETY: a NUL-terminated name and a handler with the right signature.
    let handle =
        unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(handler), std::ptr::null()) };
    if handle.is_null() {
        return;
    }
    HANDLE.store(handle, Ordering::SeqCst);
    let state =
        std::env::var("ARTEMIS_STATE_DIR").unwrap_or_else(|_| r"C:\ProgramData\Artemis\state".into());
    let _ = std::fs::create_dir_all(&state);
    crate::log::to_file(std::path::Path::new(&state).join("agent.log"));
    crate::hostctl::on_exit(stop_with);
    report(SERVICE_RUNNING, 0);
    let code = match super::run() {
        Ok(()) => 0,
        Err(e) => {
            crate::log::warn("stopped", &[("err", &e)]);
            1
        }
    };
    stop_with(code);
    std::process::exit(code);
}

pub fn dispatch() {
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: std::ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: a NULL-terminated table whose name outlives the call.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        eprintln!("not started by the service manager; use `artemis-sensor run` in a console");
        std::process::exit(1);
    }
}
