//! Hidden Windows helpers. Start them on a worker thread.

pub mod others;

use std::ffi::OsStr;
use std::io::{self, Read};
use std::ops::ControlFlow;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{SetLastError, HANDLE};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_SUSPENDED, PROCESS_SYNCHRONIZE};

/// The most a run can go past its deadline or cancellation, waiting for
/// Windows to finish ending the job. Normally takes a few milliseconds.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);

/// How much of a diagnostic or line-by-line stream is kept, and the longest
/// line a callback gets.
const TEXT_LIMIT: usize = 4 * 1024 * 1024;

/// The most stdout taken as data. More fails the run.
const DATA_LIMIT: usize = 256 * 1024 * 1024;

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

    // ActiveProcesses can reach zero before Windows closes the file handles.
    // Take waitable handles before killing the shim and its descendants.
    fn members(&self) -> Vec<OwnedHandle> {
        // JOBOBJECT_BASIC_PROCESS_ID_LIST has a variable-length array. Bound
        // the snapshot and use job accounting below even if it doesn't fit.
        #[repr(C)]
        struct ProcessList {
            assigned: u32,
            count: u32,
            ids: [usize; 64],
        }
        let mut list = ProcessList { assigned: 0, count: 0, ids: [0; 64] };
        unsafe {
            QueryInformationJobObject(self.0.as_raw_handle(), JobObjectBasicProcessIdList,
                &mut list as *mut _ as _, std::mem::size_of_val(&list) as u32, std::ptr::null_mut());
        }
        list.ids.iter().take(list.count as usize).filter_map(|&pid| {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid as u32) };
            (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
        }).collect()
    }

    // Keep this wait off the player's nonblocking terminate path.
    fn terminate_and_wait(&self) {
        let until = Instant::now() + CLEANUP_TIMEOUT;
        let members = self.members();
        self.terminate();
        for member in members {
            let left = until.saturating_duration_since(Instant::now());
            unsafe { WaitForSingleObject(member.as_raw_handle(), left.as_millis() as u32) };
        }
        // Also cover processes created between the snapshot and termination.
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        loop {
            let ok = unsafe {
                QueryInformationJobObject(self.0.as_raw_handle(), JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as _, std::mem::size_of_val(&info) as u32, std::ptr::null_mut())
            };
            let left = until.saturating_duration_since(Instant::now());
            if ok == 0 || info.ActiveProcesses == 0 || left.is_zero() {
                return;
            }
            thread::sleep(left.min(Duration::from_millis(5)));
        }
    }

    /// The optional outer owner (e.g. a task) gets first claim while the
    /// child is suspended. Our job then nests inside it, even for a shim.
    pub fn spawn(&self, command: &mut Command, canceled: &dyn Fn() -> bool, spawned: impl FnOnce(&Child)) -> Result<Child, HelperError> {
        self.spawn_with(command, canceled, spawned, |process| unsafe { NtResumeProcess(process) })
    }

    fn spawn_with(&self, command: &mut Command, canceled: &dyn Fn() -> bool, spawned: impl FnOnce(&Child), resume: impl FnOnce(HANDLE) -> i32) -> Result<Child, HelperError> {
        check_cancel(canceled)?;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED | BELOW_NORMAL_PRIORITY_CLASS).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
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
        let status = resume(process);
        // A concurrent stop may have missed assignment, or raced resume.
        if canceled() {
            self.terminate_and_wait();
            drop(pending.release());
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
            unsafe { WaitForSingleObject(child.as_raw_handle(), CLEANUP_TIMEOUT.as_millis() as u32) };
        }
    }
}

#[derive(Debug)]
pub enum HelperError {
    Failed(io::Error),
    Canceled,
    TooLong,
    /// A line callback asked to stop, e.g. ffmpeg reached a size limit.
    Stopped,
}

impl From<io::Error> for HelperError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

fn check_cancel(canceled: &dyn Fn() -> bool) -> Result<(), HelperError> {
    if canceled() { Err(HelperError::Canceled) } else { Ok(()) }
}

#[derive(Clone, Copy)]
pub enum Stream {
    Stdout,
    Stderr,
}

type OnLine<'a> = Box<dyn FnMut(&str) -> ControlFlow<()> + 'a>;

/// One finite operation, with a private job. Nonzero exits still return
/// Output so callers can interpret status and diagnostics themselves.
pub struct Helper<'a> {
    command: Command,
    timeout: Option<Duration>,
    spawned: Option<&'a dyn Fn(&Child)>,
    lines: [Option<OnLine<'a>>; 2],
}

impl<'a> Helper<'a> {
    pub fn new(exe: impl AsRef<OsStr>) -> Self {
        Self::from_command(Command::new(exe))
    }

    /// Preserve arguments, environment and current directory. The job
    /// supplies the creation flags and all three standard streams.
    pub fn from_command(command: Command) -> Self {
        Self { command, timeout: None, spawned: None, lines: [None, None] }
    }

    pub fn args(mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.command.args(args);
        self
    }

    pub fn timeout(mut self, time: Duration) -> Self {
        self.timeout = Some(time);
        self
    }

    /// Register an additional owner while the child is suspended.
    pub fn on_spawn(mut self, spawned: &'a dyn Fn(&Child)) -> Self {
        self.spawned = Some(spawned);
        self
    }

    /// Called on the thread running the helper. Lines omit LF or CRLF,
    /// replace invalid UTF-8, and include a final unterminated line.
    /// Callbacks get every line, each cut at 4 MiB, but Output keeps only
    /// the end of this stream (see `run`). Keep callbacks short. Break stops
    /// the whole job.
    pub fn on_line(mut self, stream: Stream, f: impl FnMut(&str) -> ControlFlow<()> + 'a) -> Self {
        self.lines[stream as usize] = Some(Box::new(f));
        self
    }

    /// Blocks the calling worker. Both pipes are drained independently,
    /// including when a shim exits before its children finish writing.
    ///
    /// Output is bounded. Stderr, and stdout with a line callback, keep
    /// their last 4 MiB: a failure's reason comes last. Stdout without one
    /// is data, so it's never cut: past 256 MiB the run fails instead.
    ///
    /// A timeout or cancellation returns within `CLEANUP_TIMEOUT`, even if
    /// a process outside the job still holds a pipe open. By then the job's
    /// processes have normally let go of their files.
    pub fn run(mut self, canceled: &dyn Fn() -> bool) -> Result<Output, HelperError> {
        check_cancel(canceled)?;
        let start = Instant::now();
        let job = Job::new()?;
        let child = job.spawn(&mut self.command, canceled, |child| {
            if let Some(take) = self.spawned {
                take(child);
            }
        })?;
        let result = self.collect(child, start, canceled);
        job.terminate_and_wait();
        result
    }

    fn collect(self, mut child: Child, start: Instant, canceled: &dyn Fn() -> bool) -> Result<Output, HelperError> {
        // An unrelated process can inherit a writer, so never join on EOF.
        // Dropping rx on return releases readers blocked on a full channel.
        let (tx, rx) = sync_channel(16);
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let out = tx.clone();
        thread::Builder::new().spawn(move || drain(stdout, Stream::Stdout, out))?;
        thread::Builder::new().spawn(move || drain(stderr, Stream::Stderr, tx))?;

        let [out, err] = self.lines;
        let mut pipes = [Capture::new(Stream::Stdout, out), Capture::new(Stream::Stderr, err)];
        let mut open = 2;
        loop {
            check_cancel(canceled)?;
            let mut wait = Duration::from_millis(5);
            if let Some(timeout) = self.timeout {
                let left = timeout.saturating_sub(start.elapsed());
                if left.is_zero() {
                    return Err(HelperError::TooLong);
                }
                wait = wait.min(left);
            }
            if open == 0 {
                if let Some(status) = child.try_wait()? {
                    check_cancel(canceled)?;
                    let [stdout, stderr] = pipes.map(|p| p.bytes);
                    return Ok(Output { status, stdout, stderr });
                }
                thread::sleep(wait);
                continue;
            }
            match rx.recv_timeout(wait) {
                Ok((stream, chunk)) => {
                    let chunk = chunk?;
                    if chunk.is_empty() {
                        open -= 1;
                    }
                    pipes[stream as usize].push(&chunk)?;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("Helper reader stopped").into()),
            }
        }
    }
}

/// An empty chunk signals EOF on just this pipe.
fn drain(mut pipe: impl Read, stream: Stream, tx: SyncSender<(Stream, io::Result<Vec<u8>>)>) {
    let mut buffer = [0; 16 * 1024];
    loop {
        match pipe.read(&mut buffer) {
            Ok(n) => {
                if tx.send((stream, Ok(buffer[..n].to_vec()))).is_err() || n == 0 {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let _ = tx.send((stream, Err(e)));
                break;
            }
        }
    }
}

struct Capture<'a> {
    bytes: Vec<u8>,
    /// Going over it is an error, instead of dropping what came first.
    whole: bool,
    limit: usize,
    line: Vec<u8>,
    callback: Option<OnLine<'a>>,
}

impl<'a> Capture<'a> {
    fn new(stream: Stream, callback: Option<OnLine<'a>>) -> Self {
        let whole = matches!(stream, Stream::Stdout) && callback.is_none();
        let limit = if whole { DATA_LIMIT } else { TEXT_LIMIT };
        Self { bytes: Vec::new(), whole, limit, line: Vec::new(), callback }
    }

    fn push(&mut self, chunk: &[u8]) -> Result<(), HelperError> {
        self.bytes.extend_from_slice(chunk);
        let over = self.bytes.len().saturating_sub(self.limit);
        if self.whole {
            if over > 0 {
                return Err(io::Error::other("Helper wrote too much output").into());
            }
        } else if over > self.limit || chunk.is_empty() {
            // Trimmed only now and then, as it moves everything kept.
            self.bytes.drain(..over);
        }
        let Some(callback) = &mut self.callback else { return Ok(()) };
        for part in chunk.split_inclusive(|&b| b == b'\n') {
            let data = part.strip_suffix(b"\n").unwrap_or(part);
            self.line.extend_from_slice(&data[..data.len().min(TEXT_LIMIT - self.line.len())]);
            if part.ends_with(b"\n") {
                let line = self.line.as_slice();
                if callback(&String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line))).is_break() {
                    return Err(HelperError::Stopped);
                }
                self.line.clear();
            }
        }
        if chunk.is_empty() && !self.line.is_empty() && callback(&String::from_utf8_lossy(&self.line)).is_break() {
            return Err(HelperError::Stopped);
        }
        Ok(())
    }
}

#[cfg(test)]
pub mod fake;
#[cfg(test)]
mod tests;
