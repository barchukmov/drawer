//! One job at a time has the clipboard, the keyboard and the screen. Whether
//! one does, and what waits for it to end, is decided here and nowhere else.
//!
//! What only changes a list (a copy removed, kept or cleared, CopyQ's history
//! brought over) needs none of these, and never comes through here: the list's
//! own thread does it, whatever job is running.

use crate::core::commands::{Ctx, Global, How};
use crate::platform::window::in_front;
use crate::{clip, clipboard, dictation, jobs, log, spotlight, ui};
use std::cell::Cell;
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW, WM_HOTKEY};

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// While a job waits on the user (the snip): the window it's for.
    static WAITING: Cell<Option<HWND>> = const { Cell::new(None) };
    static CANCEL_WAIT: Cell<bool> = const { Cell::new(false) };
    /// A hotkey (WM_HOTKEY's parameters) pressed while a job was waiting for
    /// the user; it cancels the wait and runs once the job has finished.
    static PENDING_HOTKEY: Cell<Option<(i32, LPARAM)>> = const { Cell::new(None) };
}

/// Whether a job is running. Messages keep coming while one waits, so this is
/// asked from inside it, too.
pub fn busy() -> bool {
    BUSY.get()
}

/// Runs a job that uses the clipboard, keyboard or screen, unless another
/// one is running.
pub fn run(hwnd: HWND, what: &str, job: impl FnOnce()) {
    if !run_if_free(hwnd, job) {
        // Say so rather than dropping the press silently.
        log!("{what} ignored: busy");
        ui::notify("Still working\nPrevious action isn't done yet", ui::Kind::Hint);
    }
}

/// The same, without a word if another one is running. Whether it ran.
pub fn run_if_free(hwnd: HWND, job: impl FnOnce()) -> bool {
    if BUSY.replace(true) {
        return false;
    }
    job();
    clip::give_back();
    BUSY.set(false);
    // What waited: a dictation, then what the History was asked for, then the
    // shortcut that cancelled this job's wait.
    dictation::session::job_ended(hwnd);
    clipboard::resume(hwnd);
    if let Some((id, lp)) = PENDING_HOTKEY.take() {
        unsafe { PostMessageW(hwnd, WM_HOTKEY, id as usize, lp) };
    }
    true
}

/// `from_search`: picked in the bar, so its window goes back in front first.
/// `picked`: see `actions::Asked`.
pub fn run_command(c: Global, ctx: &Ctx, from_search: bool, picked: Option<String>) {
    if !matches!(c.how, How::Exclusive | How::Selection) {
        jobs::run(c, ctx, picked);
        return;
    }
    run(ctx.hwnd, &c.meta.id.clone(), || {
        if from_search && !restore_target(ctx.target) && c.how == How::Selection {
            ui::notify("Could not return to the original window. Selection left unchanged.", ui::Kind::Error);
            return;
        }
        jobs::run(c, ctx, picked);
    });
}

fn restore_target(target: HWND) -> bool {
    spotlight::give_focus_back(target) && in_front(target)
}

// A job that waits on the user, who may press another shortcut meanwhile.

/// Waits on the user with `ask`, which stops once what it's given says that
/// another shortcut was pressed. Whether one was, with what `ask` returned.
pub fn wait_for_user<T>(ask: impl FnOnce(&dyn Fn() -> bool) -> T) -> (T, bool) {
    CANCEL_WAIT.set(false);
    WAITING.set(Some(unsafe { GetForegroundWindow() }));
    let cancelled = || CANCEL_WAIT.get() || PENDING_HOTKEY.get().is_some();
    let answer = ask(&cancelled);
    WAITING.set(None);
    (answer, cancelled())
}

/// While a job waits on the user (the snip), the window that was in front
/// before: another hotkey then cancels the wait instead of being dropped.
pub fn waiting_for_user() -> Option<HWND> {
    WAITING.get()
}

/// Cancels the wait for a launch, which doesn't wait for the job to be done.
pub fn cancel_wait() {
    CANCEL_WAIT.set(true);
}

/// Cancels the wait for a shortcut that runs once the job is done.
pub fn cancel_wait_for(id: i32, lp: LPARAM) {
    PENDING_HOTKEY.set(Some((id, lp)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE};

    /// Without a window, what's posted goes to this thread.
    const HERE: HWND = std::ptr::null_mut();

    fn posted_hotkeys() -> Vec<(usize, LPARAM)> {
        let mut all = Vec::new();
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, HERE, WM_HOTKEY, WM_HOTKEY, PM_REMOVE) } != 0 {
            all.push((msg.wParam, msg.lParam));
        }
        all
    }

    #[test]
    fn one_job_at_a_time() {
        assert!(!busy());
        let mut ran = Vec::new();
        assert!(run_if_free(HERE, || {
            assert!(busy());
            assert!(!run_if_free(HERE, || ran.push("second")));
            assert!(busy()); // the one turned away doesn't end this one
            ran.push("first");
        }));
        assert!(!busy());
        assert!(run_if_free(HERE, || ran.push("third")));
        assert_eq!(ran, ["first", "third"]);
    }

    #[test]
    fn a_shortcut_cancels_the_wait_and_runs_after_the_job() {
        assert!(run_if_free(HERE, || {
            let ((), cancelled) = wait_for_user(|cancelled| {
                assert!(waiting_for_user().is_some() && !cancelled());
                cancel_wait_for(3, 7);
                assert!(cancelled());
            });
            assert!(cancelled && waiting_for_user().is_none());
            assert_eq!(posted_hotkeys(), []); // not before it's done
        }));
        assert_eq!(posted_hotkeys(), [(3, 7)]);
        // Once, and the next wait isn't cancelled by it.
        assert!(run_if_free(HERE, || assert!(!wait_for_user(|cancelled| assert!(!cancelled())).1)));
        assert_eq!(posted_hotkeys(), []);
    }

    #[test]
    fn a_launch_cancels_the_wait_and_nothing_runs_after() {
        assert!(run_if_free(HERE, || {
            assert!(wait_for_user(|cancelled| {
                cancel_wait();
                assert!(cancelled());
            }).1);
        }));
        assert_eq!(posted_hotkeys(), []);
        assert!(!wait_for_user(|cancelled| cancelled()).0);
    }

    #[test]
    fn missing_target_stops_before_any_clipboard_or_keyboard_action() {
        assert!(!restore_target(HERE));
        assert!(crate::core::delivery::paste_only(HERE, HERE, "marker", 0, &crate::settings::Settings::default()).is_err());
    }
}
