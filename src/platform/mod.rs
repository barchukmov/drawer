//! Shared Windows primitives.

pub mod com;
#[cfg(test)]
pub mod fake;
pub mod images;
pub mod png;
pub mod process;
pub mod shell;
pub mod wait;
pub mod window;

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::JobObjects::*;

/// NUL-terminated UTF-16, preserving even unpaired surrogates in native paths.
pub fn wide<S: AsRef<OsStr> + ?Sized>(s: &S) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// MoveFileExW needs the extended prefix for long local conversion paths.
pub fn wide_path(path: &Path) -> Vec<u16> {
    let path = path.as_os_str();
    if path.len() > 240 && !path.as_encoded_bytes().starts_with(br"\\") {
        let mut extended = OsString::from(r"\\?\");
        extended.push(path);
        wide(&extended)
    } else {
        wide(path)
    }
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// Lets a program started with CREATE_SUSPENDED run.
    pub fn NtResumeProcess(process: HANDLE) -> i32;
}

/// A job object: closed, or gone with Drawer, it ends the programs in it.
pub fn new_job() -> HANDLE {
    unsafe {
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if !h.is_null() {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(h, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of_val(&info) as u32);
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    fn decode(w: &[u16]) -> OsString {
        OsString::from_wide(w.strip_suffix(&[0]).unwrap())
    }

    #[test]
    fn wide_round_trips_strings_and_native_paths() {
        for s in ["", "Drawer \u{05e9}\u{05dc}\u{05d5}\u{05dd} \u{1f4c2}"] {
            assert_eq!(decode(&wide(s)), s);
        }
        let native = OsString::from_wide(&[65, 0xd800, 66]);
        assert_eq!(decode(&wide(&native)), native);
    }

    #[test]
    fn conversion_prefixes_only_long_local_paths() {
        let short = format!(r"C:\{}", "x".repeat(237));
        assert_eq!(decode(&wide_path(Path::new(&short))), short.as_str());
        let long = format!("{short}{}", "x".repeat(50));
        let extended = format!(r"\\?\{long}");
        assert_eq!(decode(&wide(&long)), long.as_str());
        assert_eq!(decode(&wide_path(Path::new(&long))), extended.as_str());
        for path in [extended, format!(r"\\server\share\{}", "x".repeat(300))] {
            assert_eq!(decode(&wide_path(Path::new(&path))), path.as_str());
        }
    }
}
