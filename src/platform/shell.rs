//! Shell launches run on the caller's dedicated launch thread.

use super::wide;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Debug, PartialEq, Eq)]
pub enum LaunchOutcome {
    Opened,
    Declined,
    Failed(String),
}

impl From<Result<(), String>> for LaunchOutcome {
    fn from(result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self::Opened,
            Err(e) => Self::Failed(e),
        }
    }
}

fn outcome(verb: Option<&str>, code: isize) -> LaunchOutcome {
    match code {
        33.. => LaunchOutcome::Opened,
        // ShellExecuteW reports access denied when the user refuses runas.
        5 if verb == Some("runas") => LaunchOutcome::Declined,
        _ => LaunchOutcome::Failed(format!("Could not open this item (error {code}).")),
    }
}

fn shell_execute(verb: Option<&str>, file: &Path, args: Option<&str>, dir: Option<&Path>) -> LaunchOutcome {
    let f = wide(file);
    let v = verb.map(wide);
    let a = args.map(wide);
    let d = dir.map(wide);
    let r = unsafe {
        ShellExecuteW(
            null_mut(),
            v.as_ref().map_or(null(), |v| v.as_ptr()),
            f.as_ptr(),
            a.as_ref().map_or(null(), |a| a.as_ptr()),
            d.as_ref().map_or(null(), |d| d.as_ptr()),
            SW_SHOWNORMAL,
        )
    };
    outcome(verb, r as isize)
}

/// Opens a shell parsing name or URI, without setting a working directory.
pub fn open(name: &str) -> LaunchOutcome {
    shell_execute(Some("open"), Path::new(name), None, None)
}

/// Starts a program with arguments, inheriting the working directory.
pub fn start_program(exe: &str, args: &str) -> LaunchOutcome {
    shell_execute(None, Path::new(exe), Some(args), None)
}

/// Elevates a desktop executable or, when no target is known, its AppsFolder id.
pub fn run_as_admin(name: &str, dir: Option<&Path>) -> LaunchOutcome {
    shell_execute(Some("runas"), Path::new(name), None, dir)
}

/// Open a file as in Explorer, with its parent as the working directory.
pub fn open_file(verb: Option<&str>, file: &Path, args: Option<&str>) -> LaunchOutcome {
    shell_execute(verb, file, args, Some(file.parent().unwrap_or(Path::new(""))))
}

/// Shows a file in its folder.
pub fn reveal(path: &Path) -> LaunchOutcome {
    open_file(None, Path::new("explorer.exe"), Some(&format!("/select,\"{}\"", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_declining_elevation_is_silent() {
        use LaunchOutcome::*;
        assert_eq!(outcome(Some("runas"), 5), Declined);
        for verb in [None, Some("open"), Some("runas")] {
            assert_eq!(outcome(verb, 33), Opened);
            for code in [-1, 0, 2, 31, 32] {
                assert!(matches!(outcome(verb, code), Failed(_)));
            }
        }
        assert!(matches!(outcome(None, 5), Failed(_)));
        assert!(matches!(outcome(Some("open"), 5), Failed(_)));
    }
}
