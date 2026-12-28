//! For the tests: a program that does as a test says, in place of ffmpeg and
//! the like. It's a batch file that runs this test executable again, for one
//! "test" that is no test: so, as with a package manager's shim, the work is
//! done by a program the shim started.

use super::Job;
use std::io::{self, Write as _};
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::JobObjects::*;

/// How long one that hangs does. Nothing should ever wait for its end.
const LIFE: Duration = Duration::from_secs(120);
/// Only a failing test waits this long, so it leaves room for a busy machine.
pub const LIMIT: Duration = Duration::from_secs(40);

const FOLDER: &str = "DRAWER_FAKE_TOOL";
const ARGS: &str = "DRAWER_FAKE_ARGS";

/// The program, in a folder of its own that goes with it.
pub struct Tool(PathBuf);

impl Tool {
    /// `test` has the full path of the function that plays it.
    pub fn new(name: &str, test: &str) -> Tool {
        let dir = std::env::temp_dir().join(format!("drawer-fake-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = std::env::current_exe().unwrap();
        let text = format!("@echo off\r\nset \"{FOLDER}=%~dp0.\"\r\nset {ARGS}=%*\r\n\"{}\" --exact {test} --quiet --nocapture\r\nexit /b %errorlevel%\r\n", exe.display());
        std::fs::write(dir.join("tool.cmd"), text).unwrap();
        Tool(dir)
    }

    pub fn exe(&self) -> PathBuf {
        self.0.join("tool.cmd")
    }

    /// The nth run, from 1, hangs once it did its part.
    pub fn hang_at(&self, n: usize) {
        std::fs::write(self.0.join("hang"), n.to_string()).unwrap();
    }

    /// Whether it hangs now.
    pub fn hangs(&self) -> bool {
        self.0.join("hangs").exists()
    }

    /// The arguments of each time it was started.
    pub fn runs(&self) -> Vec<String> {
        (1..).map_while(|n| std::fs::read_to_string(run(&self.0, n)).ok()).collect()
    }
}

impl Drop for Tool {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(dir: &Path, n: usize) -> PathBuf {
    dir.join(format!("run-{n}"))
}

/// The program's own side.
pub struct Playing {
    dir: PathBuf,
    pub args: String,
    n: usize,
}

/// None when it's the test run itself that called.
pub fn playing() -> Option<Playing> {
    let dir = PathBuf::from(std::env::var_os(FOLDER)?);
    let args = std::env::var(ARGS).unwrap_or_default();
    let n = (1..).find(|n| match std::fs::File::create_new(run(&dir, *n)) {
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
        Err(e) => panic!("{e}"), // no number may be left out
    }).unwrap();
    std::fs::write(run(&dir, n), &args).unwrap();
    // After the test harness's own words.
    println!();
    Some(Playing { dir, args, n })
}

impl Playing {
    pub fn is_to_hang(&self) -> bool {
        std::fs::read_to_string(self.dir.join("hang")).is_ok_and(|n| n == self.n.to_string())
    }

    /// Writes the file, and if it's to hang, does so with it still open.
    pub fn write(&self, file: &Path, bytes: &[u8]) {
        // As strict as can be: nobody else may touch it till this ends.
        let mut f = std::fs::File::options().write(true).create(true).truncate(true).share_mode(0).open(file).unwrap();
        f.write_all(bytes).unwrap();
        self.maybe_hang();
    }

    pub fn maybe_hang(&self) {
        if self.is_to_hang() {
            io::stdout().flush().unwrap();
            std::fs::write(self.dir.join("hangs"), "").unwrap();
            std::thread::sleep(LIFE);
        }
    }

    pub fn end(self, code: i32) -> ! {
        io::stdout().flush().unwrap();
        std::process::exit(code)
    }
}

/// A job like a task's, to see what became of a program and all it started.
pub struct Owner(Job);

impl Owner {
    pub fn new() -> Owner {
        Owner(Job::new().unwrap())
    }

    pub fn take(&self, child: &Child) {
        assert_ne!(unsafe { AssignProcessToJobObject(self.0 .0.as_raw_handle(), child.as_raw_handle()) }, 0, "{}", io::Error::last_os_error());
    }

    /// How many programs it has had, and how many run.
    pub fn count(&self) -> (u32, u32) {
        let mut i: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { QueryInformationJobObject(self.0 .0.as_raw_handle(), JobObjectBasicAccountingInformation, &mut i as *mut _ as _, std::mem::size_of_val(&i) as u32, std::ptr::null_mut()) };
        assert_ne!(ok, 0);
        (i.TotalProcesses, i.ActiveProcesses)
    }

    /// Well before any of them would have ended by itself.
    pub fn all_gone(&self) -> bool {
        until(|| self.count().1 == 0)
    }
}

/// Waits for it, though not forever.
pub fn until(is: impl Fn() -> bool) -> bool {
    let end = Instant::now() + LIMIT;
    while !is() {
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}
