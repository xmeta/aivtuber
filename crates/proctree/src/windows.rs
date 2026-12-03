use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
};

/// An owned Job Object handle. Closing it ends every process still in the job
/// (`KILL_ON_JOB_CLOSE`), which is also what makes an app crash safe.
#[derive(Debug)]
pub(crate) struct Job(HANDLE);

// SAFETY: a Job Object handle is a process-wide kernel handle usable from any
// thread; it is closed exactly once, in Drop.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid handle owned by this value.
        unsafe { CloseHandle(self.0) };
    }
}

/// `None` when the program could not be placed in a job: its descendants are
/// then untracked and a kill can never be confirmed.
#[derive(Debug)]
pub(crate) struct Tracking(Option<Job>);

fn new_kill_on_close_job() -> Option<Job> {
    // SAFETY: null attributes and name are documented as valid.
    let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if handle.is_null() {
        return None;
    }
    let job = Job(handle);
    // SAFETY: an all-zero JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a valid
    // "no limits" value; only the flag below is set.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: `info` outlives the call and the size matches its type.
    let ok = unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&info).cast::<c_void>(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    (ok != 0).then_some(job)
}

/// Resume the single thread of a process created suspended.
fn resume_main_thread(pid: u32) -> bool {
    // SAFETY: a snapshot handle is closed below; the entry is initialised
    // with its size as the API requires.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot.is_null() || snapshot as isize == -1 {
            return false;
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut resumed = false;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    // ResumeThread returns the previous suspend count, or
                    // u32::MAX on failure.
                    resumed = ResumeThread(thread) != u32::MAX;
                    CloseHandle(thread);
                }
                break;
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        resumed
    }
}

pub(crate) fn spawn(command: &mut Command) -> io::Result<(Child, Tracking)> {
    // Created suspended so the program cannot start a descendant before it is
    // in the job (a shim starts the real player within milliseconds).
    command.creation_flags(CREATE_SUSPENDED);
    let mut child = command.spawn()?;
    let job = new_kill_on_close_job().filter(|job| {
        // SAFETY: both handles are valid; the child handle is borrowed from
        // `child`, which outlives the call. Fails if the process is already
        // in a non-nestable job; then tracking is `None`.
        unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) != 0 }
    });
    if !resume_main_thread(child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("could not resume the spawned program"));
    }
    Ok((child, Tracking(job)))
}

pub(crate) fn kill_tree(_child: &mut Child, tracking: &Tracking) -> bool {
    match &tracking.0 {
        // SAFETY: the handle is a valid job owned by `tracking`.
        Some(job) => unsafe { TerminateJobObject(job.0, 1) != 0 },
        None => false,
    }
}

pub(crate) fn tree_is_gone(tracking: &Tracking) -> bool {
    let Some(job) = &tracking.0 else {
        return true;
    };
    // SAFETY: a zeroed accounting struct is a valid out-buffer of the size
    // passed; the handle is valid.
    let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        QueryInformationJobObject(
            job.0,
            JobObjectBasicAccountingInformation,
            std::ptr::from_mut(&mut info).cast::<c_void>(),
            std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    };
    ok != 0 && info.ActiveProcesses == 0
}

pub(crate) fn tracks_descendants(tracking: &Tracking) -> bool {
    tracking.0.is_some()
}
