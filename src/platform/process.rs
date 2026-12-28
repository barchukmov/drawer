//! Hidden Windows helpers. Start them on a worker thread.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use windows_sys::Win32::Foundation::{SetLastError, HANDLE};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    pub fn NtResumeProcess(process: HANDLE) -> i32;
}

/// For callers which still manage a raw job handle and check for null.
pub fn new_job() -> HANDLE {
    match Job::new() {
        Ok(job) => job.0.into_raw_handle(),
        Err(e) => {
            unsafe { SetLastError(e.raw_os_error().unwrap_or_default() as u32) };
            std::ptr::null_mut()
        }
    }
}

/// Closing the last handle ends every member, including descendants.
pub struct Job(OwnedHandle);

impl Job {
    pub fn new() -> io::Result<Self> {
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(OwnedHandle::from_raw_handle(handle));
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(handle, JobObjectExtendedLimitInformation, &info as *const _ as _, std::mem::size_of_val(&info) as u32) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    pub fn terminate(&self) {
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }

    /// The optional outer owner (e.g. a task) gets first claim while the
    /// child is suspended. Our job then nests inside it, even for a shim.
    pub fn spawn(&self, command: &mut Command, canceled: &dyn Fn() -> bool, spawned: impl FnOnce(&Child)) -> Result<Child, HelperError> {
        check_cancel(canceled)?;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let pending = Pending(Some(command.spawn()?));
        let child = pending.0.as_ref().unwrap();
        spawned(child);
        check_cancel(canceled)?;
        let process = child.as_raw_handle();
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) } == 0 {
            let error = io::Error::last_os_error();
            check_cancel(canceled)?;
            return Err(error.into());
        }
        check_cancel(canceled)?;
        let status = unsafe { NtResumeProcess(process) };
        // A concurrent stop may have missed assignment, or raced resume.
        if canceled() {
            self.terminate();
            return Err(HelperError::Canceled);
        }
        if status < 0 {
            return Err(io::Error::other(format!("Could not resume helper ({status:#x})")).into());
        }
        Ok(pending.release())
    }
}

/// Until ownership passes to the caller, even a failure before job assignment
/// must reap the child. Dropping a std Child alone only closes its handles.
struct Pending(Option<Child>);

impl Pending {
    fn release(mut self) -> Child {
        self.0.take().unwrap()
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Debug)]
pub enum HelperError {
    Failed(io::Error),
    Canceled,
}

impl From<io::Error> for HelperError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

fn check_cancel(canceled: &dyn Fn() -> bool) -> Result<(), HelperError> {
    if canceled() { Err(HelperError::Canceled) } else { Ok(()) }
}
