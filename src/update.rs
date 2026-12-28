//! Follows a published build, so a new version goes live without anyone
//! quitting and restarting drawer by hand.
//!
//! `update-from.txt` next to drawer.exe names a drawer.exe to follow (for
//! the developer: the repo's `dist\live\drawer.exe`). When that file changes,
//! drawer renames its own exe aside (Windows allows that while it runs),
//! copies the new one in, starts it and quits. Drawer does this itself, so it
//! works whatever it runs as; and it starts the new copy *not* elevated, even
//! from an elevated drawer, since an elevated one can't talk to Everything.

use crate::platform::wide;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};

/// How often the main window's timer calls `check`.
pub const INTERVAL_MS: u32 = 2000;
/// Passed to the new copy: wait for the old one to be gone before starting.
pub const AFTER_UPDATE: &str = "--after-update";
/// Attempts at one build before giving up on it (one per tick).
const TRIES: u32 = 10;

type Stamp = (u64, SystemTime);

thread_local! {
    /// The source's stamp at the last check, to swap only once it holds still.
    static SEEN: Cell<Option<Stamp>> = const { Cell::new(None) };
    /// The build that failed to go in and how often, so a short lock (a
    /// virus scan of the fresh copy, say) is retried but a lasting one isn't
    /// retried forever.
    static FAILED: Cell<Option<(Stamp, u32)>> = const { Cell::new(None) };
}

fn exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// A fresh name to set our exe aside under: an older one may still be
/// locked by a process that hasn't finished quitting.
fn old_exe(cur: &Path) -> PathBuf {
    let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    cur.with_file_name(format!("drawer.old-{t}.exe"))
}

/// The drawer.exe to follow, from update-from.txt; None when there isn't one.
pub fn source() -> Option<PathBuf> {
    let txt = std::fs::read_to_string(exe()?.with_file_name("update-from.txt")).ok()?;
    let p = txt.lines().next()?.trim().trim_matches('"');
    (!p.is_empty()).then(|| PathBuf::from(p))
}

fn stamp(p: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// At startup: exes earlier updates set aside (any still running stay).
pub fn remove_old() {
    let Some(dir) = exe().and_then(|e| e.parent().map(Path::to_path_buf)) else { return };
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_lowercase();
        if name.starts_with("drawer.old-") && name.ends_with(".exe") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// When started by an update, or while another copy quits: waits (a while) for
/// that one to be gone, so the single-instance check doesn't stop this one.
pub fn wait_for_old(running: impl Fn() -> bool) {
    for _ in 0..150 {
        if !running() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    crate::log!("update: the old copy is still running");
}

/// Called on a timer: swaps in a changed source build, restarts into it, and
/// closes this copy (`hwnd`, the main window).
pub fn check(hwnd: HWND) {
    let (Some(src), Some(cur)) = (source(), exe()) else { return };
    let Some(s) = stamp(&src) else { return };
    if Some(s) == stamp(&cur) {
        SEEN.set(None);
        return; // already running it (a copy keeps the file's times)
    }
    let tries = match FAILED.get() {
        Some((f, n)) if f == s => n,
        _ => 0,
    };
    if tries >= TRIES {
        return;
    }
    // Two ticks the same, so a build still being written isn't taken.
    if SEEN.replace(Some(s)) != Some(s) {
        return;
    }
    // Not while the saved items are being moved: the new build would find that
    // half done. Nor does it begin before this is over.
    let Some(_still) = crate::base::gate::here().ok().and_then(|dir| crate::base::gate::still(&dir)) else { return };
    crate::log!("update: new build found");
    let done = swap(&src, &cur).and_then(|old| {
        spawn_unelevated(&cur, &["--background", AFTER_UPDATE]).inspect_err(|_| {
            // Put the running version back, so the next start still works.
            let _ = std::fs::remove_file(&cur);
            let _ = std::fs::rename(&old, &cur);
        })
    });
    match done {
        Ok(()) => {
            crate::log!("update: started the new build; quitting");
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
        Err(e) => {
            FAILED.set(Some((s, tries + 1)));
            let msg = format!("Couldn't update drawer: {e}");
            crate::log!("update failed (try {} of {TRIES})", tries + 1);
            if tries + 1 == TRIES {
                crate::ui::notify(&msg, crate::ui::Kind::Error);
            }
        }
    }
}

/// Our exe aside, the new one in its place. Returns where ours went.
fn swap(src: &Path, cur: &Path) -> Result<PathBuf, String> {
    let old = old_exe(cur);
    std::fs::rename(cur, &old).map_err(|e| format!("can't move {} aside: {e}", cur.display()))?;
    if let Err(e) = std::fs::copy(src, cur) {
        let _ = std::fs::rename(&old, cur);
        return Err(format!("can't copy {}: {e}", src.display()));
    }
    Ok(old)
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenElevation, (&mut e as *mut TOKEN_ELEVATION).cast(), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len);
        CloseHandle(token);
        ok != 0 && e.TokenIsElevated != 0
    }
}

/// Starts `exe` as the signed-in user, not elevated. From an elevated
/// process that means making Explorer (never elevated) the parent: a child
/// takes its parent's token.
pub fn spawn_unelevated(exe: &Path, args: &[&str]) -> Result<(), String> {
    let dir = exe.parent().unwrap_or(Path::new("."));
    if !is_elevated() {
        return std::process::Command::new(exe).args(args).current_dir(dir).spawn().map(drop).map_err(|e| format!("can't start {}: {e}", exe.display()));
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetShellWindow(), &mut pid);
        if pid == 0 {
            return Err("Explorer isn't running".into());
        }
        let explorer = OpenProcess(PROCESS_CREATE_PROCESS, 0, pid);
        if explorer.is_null() {
            return Err(format!("can't open Explorer (error {})", GetLastError()));
        }
        let mut size = 0usize;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
        let mut buf = vec![0u8; size];
        let list: LPPROC_THREAD_ATTRIBUTE_LIST = buf.as_mut_ptr().cast();
        let mut result = Err(String::new());
        if InitializeProcThreadAttributeList(list, 1, 0, &mut size) != 0 {
            if UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize, (&explorer as *const HANDLE).cast(), std::mem::size_of::<HANDLE>(), std::ptr::null_mut(), std::ptr::null()) != 0 {
                let mut si: STARTUPINFOEXW = std::mem::zeroed();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                si.lpAttributeList = list;
                let mut line = format!("\"{}\"", exe.display());
                for a in args {
                    line.push(' ');
                    line.push_str(a);
                }
                let mut line = wide(&line);
                let dir = wide(&dir.display().to_string());
                let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
                result = if CreateProcessW(std::ptr::null(), line.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, EXTENDED_STARTUPINFO_PRESENT, std::ptr::null(), dir.as_ptr(), &si.StartupInfo, &mut pi) != 0 {
                    CloseHandle(pi.hThread);
                    CloseHandle(pi.hProcess);
                    Ok(())
                } else {
                    Err(format!("can't start {} (error {})", exe.display(), GetLastError()))
                };
            } else {
                result = Err(format!("can't set the parent (error {})", GetLastError()));
            }
            DeleteProcThreadAttributeList(list);
        }
        CloseHandle(explorer);
        result.map_err(|e| if e.is_empty() { "can't prepare the new process".into() } else { e })
    }
}
