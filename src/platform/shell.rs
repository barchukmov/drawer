//! Shell launches run on the caller's dedicated launch thread.

use super::wide;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError, ERROR_CANCELLED, ERROR_SUCCESS};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Clone, Debug, PartialEq, Eq)]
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

/// What `ShellExecuteW`'s return `code` and the thread's last `error` mean.
fn outcome(verb: Option<&str>, file: &Path, code: isize, error: u32) -> LaunchOutcome {
    match code {
        33.. => LaunchOutcome::Opened,
        // The user said no to a prompt. A program that always asks for admin
        // prompts on a plain open too.
        _ if error == ERROR_CANCELLED => LaunchOutcome::Declined,
        // With no error to say more, access denied is how ShellExecuteW reports
        // that the user refused runas. With one, something else refused (a
        // policy, the file's permissions), and the user must hear of it.
        5 if verb == Some("runas") && error == ERROR_SUCCESS => LaunchOutcome::Declined,
        _ => LaunchOutcome::Failed(format!("Could not open {} (error {code}).", file.display())),
    }
}

fn shell_execute(verb: Option<&str>, file: &Path, args: Option<&str>, dir: Option<&Path>) -> LaunchOutcome {
    let f = wide(file);
    let v = verb.map(wide);
    let a = args.map(wide);
    let d = dir.map(wide);
    let (r, error) = unsafe {
        SetLastError(0);
        let r = ShellExecuteW(
            null_mut(),
            v.as_ref().map_or(null(), |v| v.as_ptr()),
            f.as_ptr(),
            a.as_ref().map_or(null(), |a| a.as_ptr()),
            d.as_ref().map_or(null(), |d| d.as_ptr()),
            SW_SHOWNORMAL,
        );
        (r, GetLastError())
    };
    outcome(verb, file, r as isize, error)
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
    revealed(open_file(None, Path::new("explorer.exe"), Some(&format!("/select,\"{}\"", path.display()))), path)
}

/// A failure is about the file the user asked for, not about Explorer.
fn revealed(outcome: LaunchOutcome, path: &Path) -> LaunchOutcome {
    match outcome {
        LaunchOutcome::Failed(_) => LaunchOutcome::Failed(format!("Could not show {} in its folder.", path.display())),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ACCESS_DISABLED_BY_POLICY, ERROR_NO_ASSOCIATION};

    /// Blocked by a policy or by its permissions, or nothing opens it: not the
    /// user's choice, so never silent.
    #[test]
    fn a_real_refusal_is_a_failure() {
        let file = Path::new(r"C:\a folder\file.txt");
        for verb in [None, Some("open"), Some("runas")] {
            for error in [ERROR_ACCESS_DENIED, ERROR_ACCESS_DISABLED_BY_POLICY] {
                assert_eq!(outcome(verb, file, 5, error), LaunchOutcome::Failed(r"Could not open C:\a folder\file.txt (error 5).".into()));
            }
            // SE_ERR_NOASSOC
            assert!(matches!(outcome(verb, file, 31, ERROR_NO_ASSOCIATION), LaunchOutcome::Failed(_)));
        }
    }

    #[test]
    fn a_failed_reveal_names_the_file() {
        let file = Path::new(r"C:\a folder\file.txt");
        let explorer = outcome(None, Path::new("explorer.exe"), 2, 2);
        assert_eq!(revealed(explorer, file), LaunchOutcome::Failed(r"Could not show C:\a folder\file.txt in its folder.".into()));
        for other in [LaunchOutcome::Opened, LaunchOutcome::Declined] {
            assert_eq!(revealed(other.clone(), file), other);
        }
    }

    #[test]
    fn only_declining_elevation_is_silent() {
        use LaunchOutcome::*;
        let file = Path::new(r"C:\a folder\file.txt");
        let got = |verb, code, error| outcome(verb, file, code, error);
        assert_eq!(got(Some("runas"), 5, 0), Declined);
        for verb in [None, Some("open"), Some("runas")] {
            assert_eq!(got(verb, 33, 0), Opened);
            // A success stands, whatever the thread's last error was.
            assert_eq!(got(verb, 33, ERROR_CANCELLED), Opened);
            assert_eq!(got(verb, 5, ERROR_CANCELLED), Declined);
            for code in [-1, 0, 2, 31, 32] {
                assert!(matches!(got(verb, code, 0), Failed(_)));
            }
        }
        assert!(matches!(got(None, 5, 0), Failed(_)));
        assert_eq!(got(Some("open"), 2, 0), Failed(r"Could not open C:\a folder\file.txt (error 2).".into()));
    }
}
