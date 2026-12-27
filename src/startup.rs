//! Starting with Windows: the user's `Run` entry in the registry, the same
//! one the installer writes. It alone says whether it's on, so Settings, the
//! installer and Task Manager can't disagree.

use std::path::Path;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::*;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Where Task Manager notes the entries turned off there.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "drawer";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Quiet: no Settings window (`main`).
fn command(exe: &Path) -> String {
    format!("\"{}\" --background", exe.display())
}

/// Whether a `Run` command starts this exe.
fn starts(command: &str, exe: &Path) -> bool {
    let command = command.trim();
    let path = match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(""),
        None => command.split(" --").next().unwrap_or("").trim(),
    };
    path.eq_ignore_ascii_case(&exe.to_string_lossy())
}

/// Task Manager's note: an odd first byte is off.
fn turned_off(note: &[u8]) -> bool {
    note.first().is_some_and(|b| b & 1 == 1)
}

/// A value of the user's registry, if it's there and of a kind in `kinds`.
fn read(key: &str, kinds: u32) -> Option<Vec<u8>> {
    let (key, name) = (wide(key), wide(NAME));
    let mut buf = vec![0u8; 4096];
    let mut len = buf.len() as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), kinds, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len) };
    (r == ERROR_SUCCESS).then(|| {
        buf.truncate(len as usize);
        buf
    })
}

fn delete(key: &str) -> Result<(), String> {
    let (key, name) = (wide(key), wide(NAME));
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) } {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        e => Err(format!("Could not change what starts with Windows (error {e}).")),
    }
}

/// Whether this drawer.exe starts when the user signs in.
pub fn enabled() -> bool {
    std::env::current_exe().is_ok_and(|exe| enabled_in(RUN, APPROVED, &exe))
}

pub fn set(on: bool) -> Result<(), String> {
    set_in(RUN, APPROVED, &std::env::current_exe().map_err(|e| e.to_string())?, on)
}

fn enabled_in(run: &str, approved: &str, exe: &Path) -> bool {
    let command = read(run, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ);
    command.is_some_and(|b| starts(&crate::clip::text_of(&b), exe)) && !read(approved, RRF_RT_REG_BINARY).is_some_and(|b| turned_off(&b))
}

fn set_in(run: &str, approved: &str, exe: &Path, on: bool) -> Result<(), String> {
    if !on {
        return delete(run);
    }
    let value = wide(&command(exe));
    write(run, REG_SZ, value.as_ptr().cast(), value.len() * 2)?;
    // Turned off in Task Manager, it would stay off.
    delete(approved)
}

fn write(key: &str, kind: u32, data: *const u8, len: usize) -> Result<(), String> {
    let (key, name) = (wide(key), wide(NAME));
    match unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), kind, data.cast(), len as u32) } {
        ERROR_SUCCESS => Ok(()),
        e => Err(format!("Could not change what starts with Windows (error {e}).")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_its_own_entry() {
        let exe = Path::new(r"C:\Users\a b\Programs\drawer\drawer.exe");
        assert!(starts(&command(exe), exe));
        assert!(starts(r#""c:\users\A B\programs\Drawer\drawer.exe" --background"#, exe)); // the installer's
        assert!(starts(r"C:\Users\a b\Programs\drawer\drawer.exe --background", exe));
        assert!(!starts(r#""D:\old\drawer.exe" --background"#, exe));
        assert!(!starts("", exe));
    }

    #[test]
    fn task_manager_can_turn_it_off() {
        assert!(turned_off(&[3, 0, 0, 0]));
        assert!(!turned_off(&[2, 0, 0, 0]) && !turned_off(&[6, 0]) && !turned_off(&[]));
    }

    /// In a key of the test's own, not what really starts with Windows.
    #[test]
    fn on_and_off_again() {
        let root = format!(r"Software\DrawerTest-{}", std::process::id());
        let (run, approved) = (format!(r"{root}\Run"), format!(r"{root}\Approved"));
        let exe = Path::new(r"C:\a b\drawer.exe");
        let on = || enabled_in(&run, &approved, exe);
        let before = on();
        set_in(&run, &approved, exe, false).unwrap(); // off already: fine
        set_in(&run, &approved, exe, true).unwrap();
        let first = on();
        write(&approved, REG_BINARY, [3u8, 0, 0, 0].as_ptr(), 4).unwrap(); // Task Manager
        let disabled = on();
        set_in(&run, &approved, exe, true).unwrap();
        let again = on();
        set_in(&run, &approved, exe, false).unwrap();
        let last = on();
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&root).as_ptr()) };
        assert_eq!([before, first, disabled, again, last], [false, true, false, true, false]);
    }
}
