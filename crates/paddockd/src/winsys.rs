//! The few Win32 calls paddockd needs, declared by hand so no `windows-sys`
//! dependency is pulled in for three functions. Everything here is a no-op off
//! Windows (the module is only compiled there).
//!
//! * [`kill_children_on_exit`] — put paddockd in a Job Object that kills every
//!   process in it when the last handle closes. Children (php-cgi workers, Node
//!   dev servers, tunnel agents) inherit the job, so they die with paddockd however
//!   paddockd dies — including `taskkill /f`. This is the Windows replacement for
//!   the macOS/Linux startup sweeps that `pkill` orphaned masters.
//! * [`detach_for_service`] — when launched by the Scheduled Task (`--service`),
//!   hide the console window and send stdout/stderr to a log file.

use std::ffi::c_void;
use std::os::windows::io::IntoRawHandle;

type Handle = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct BasicLimits {
    per_process_user_time: i64,
    per_job_user_time: i64,
    limit_flags: u32,
    min_working_set: usize,
    max_working_set: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
struct IoCounters {
    counts: [u64; 6],
}

#[repr(C)]
#[derive(Default)]
struct ExtendedLimits {
    basic: BasicLimits,
    io: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}

const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
/// `JobObjectExtendedLimitInformation`.
const EXTENDED_LIMIT_CLASS: i32 = 9;
const SW_HIDE: i32 = 0;
const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
const STD_ERROR_HANDLE: u32 = -12i32 as u32;

#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: i32, info: *mut c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn GetConsoleWindow() -> Handle;
    fn SetStdHandle(which: u32, handle: Handle) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn ShowWindow(hwnd: Handle, cmd: i32) -> i32;
}

/// Kill every child of this process when paddockd exits, for any reason.
/// Best effort: logs and carries on if the job can't be created or joined
/// (e.g. an outer job that forbids nesting on pre-Windows 8).
pub fn kill_children_on_exit() {
    unsafe {
        let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job.is_null() {
            tracing::warn!("CreateJobObjectW failed; child processes may outlive paddockd");
            return;
        }
        let mut info = ExtendedLimits::default();
        info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set = SetInformationJobObject(
            job,
            EXTENDED_LIMIT_CLASS,
            (&mut info as *mut ExtendedLimits).cast(),
            std::mem::size_of::<ExtendedLimits>() as u32,
        );
        if set == 0 || AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
            tracing::warn!(
                "could not join a kill-on-close job; child processes may outlive paddockd"
            );
        }
        // The handle is deliberately leaked: it must stay open for the life of
        // the process, and closing it is exactly what triggers the kill.
    }
}

/// Run headless: hide the console the Scheduled Task gave us (children inherit
/// the hidden console rather than each opening a window) and append
/// stdout/stderr to `log`.
pub fn detach_for_service(log: &std::path::Path) {
    unsafe {
        let console = GetConsoleWindow();
        if !console.is_null() {
            ShowWindow(console, SW_HIDE);
        }
    }
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    else {
        return;
    };
    let handle = file.into_raw_handle();
    unsafe {
        SetStdHandle(STD_OUTPUT_HANDLE, handle);
        SetStdHandle(STD_ERROR_HANDLE, handle);
    }
}
