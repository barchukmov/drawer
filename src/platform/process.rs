//! Other processes of Drawer: older ones, and ones still ending.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, BOOL, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Threading::{GetProcessId, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};

// windows-sys gates these behind a feature of their own, and turning one on
// rebuilds GPUI.
#[repr(C)]
#[allow(non_snake_case)]
struct PROCESSENTRY32W {
    dwSize: u32,
    cntUsage: u32,
    th32ProcessID: u32,
    th32DefaultHeapID: usize,
    th32ModuleID: u32,
    cntThreads: u32,
    th32ParentProcessID: u32,
    pcPriClassBase: i32,
    dwFlags: u32,
    szExeFile: [u16; 260],
}

const TH32CS_SNAPPROCESS: u32 = 2;

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(snapshot: HANDLE, entry: *mut PROCESSENTRY32W) -> BOOL;
    fn Process32NextW(snapshot: HANDLE, entry: *mut PROCESSENTRY32W) -> BOOL;
}

/// The processes there are, with their programs' names; None if Windows
/// doesn't say.
fn all() -> Option<Vec<(u32, String)>> {
    let mut found = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut e);
        while more != 0 {
            let end = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            found.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..end])));
            more = Process32NextW(snapshot, &mut e);
        }
        CloseHandle(snapshot);
    }
    (!found.is_empty()).then_some(found)
}

enum Runs {
    From(PathBuf),
    /// It's there, but Windows doesn't say from where.
    Somewhere,
    Ended,
}

fn runs(pid: u32) -> Runs {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            const ERROR_INVALID_PARAMETER: i32 = 87; // there's no such process
            let gone = std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER);
            return if gone { Runs::Ended } else { Runs::Somewhere };
        }
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let named = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
        let ended = WaitForSingleObject(h, 0) == 0;
        debug_assert!(ended || GetProcessId(h) == pid);
        CloseHandle(h);
        match (ended, named) {
            (true, _) => Runs::Ended,
            (false, true) => Runs::From(String::from_utf16_lossy(&buf[..len as usize]).into()),
            (false, false) => Runs::Somewhere,
        }
    }
}

/// The other processes of a program in `dir` whose name begins with `name`. An
/// exe that was renamed while it ran is still in there. One that Windows says
/// too little of counts too; None if it says nothing at all.
fn others(dir: &Path, name: &str) -> Option<Vec<u32>> {
    let full = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into()).as_os_str().to_ascii_lowercase();
    let dir = full(dir);
    let ours = |(pid, exe): &(u32, String)| {
        *pid != std::process::id()
            && exe.to_ascii_lowercase().starts_with(name)
            && match runs(*pid) {
                Runs::Ended => false,
                Runs::Somewhere => true,
                Runs::From(exe) => exe.parent().is_none_or(|p| full(p) == dir),
            }
    };
    Some(all()?.into_iter().filter(ours).map(|(pid, _)| pid).collect())
}

/// Waits until no other Drawer runs from `dir`; false if one still does after
/// `patience`, or that can't be told. `ask` is called once if there's any, to
/// have it end.
pub fn wait_until_alone(dir: &Path, patience: Duration, ask: impl FnOnce()) -> bool {
    wait_for(|| others(dir, "drawer"), patience, ask)
}

fn wait_for(others: impl Fn() -> Option<Vec<u32>>, patience: Duration, ask: impl FnOnce()) -> bool {
    let end = Instant::now() + patience;
    let mut ask = Some(ask);
    loop {
        if others().is_some_and(|o| o.is_empty()) {
            return true;
        }
        if let Some(ask) = ask.take() {
            ask();
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};

    const CHILD: &str = "DRAWER_PROCESS_CHILD";

    /// What the test below runs as another process; nothing by itself.
    #[test]
    fn stays_until_told() {
        if std::env::var_os(CHILD).is_some() {
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }

    #[test]
    fn waits_for_another_copy_also_if_it_was_renamed() {
        let dir = std::env::temp_dir().join(format!("drawer-process-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (exe, old) = (dir.join("drawer.exe"), dir.join("drawer.old-1.exe"));
        // Not a copy, which would be big; a hard link has its own place too.
        std::fs::hard_link(std::env::current_exe().unwrap(), &exe).unwrap();
        let test = concat!(module_path!(), "::stays_until_told").split_once("::").unwrap().1;
        let mut child = Command::new(&exe)
            .args(["--exact", test])
            .env(CHILD, "1")
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let ours = || others(&dir, "drawer").unwrap();
        assert_eq!(ours(), [child.id()]);
        assert!(others(&dir, "other").unwrap().is_empty() && others(&dir.join(".."), "drawer").unwrap().iter().all(|p| *p != child.id()));
        std::fs::rename(&exe, &old).unwrap();
        assert_eq!(ours(), [child.id()]);

        assert!(!wait_until_alone(&dir, Duration::from_millis(100), || {}));
        let stdin = child.stdin.take();
        assert!(wait_until_alone(&dir, Duration::from_secs(20), || drop(stdin)));
        child.wait().unwrap();
        assert!(ours().is_empty() && !wait_for(|| None, Duration::ZERO, || {}));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
