//! How the tray asks the search window to open in one of its modes.
//!
//! The tray doesn't show the window itself: it would show whatever was drawn
//! last (the other mode, say), then the window would catch up a frame later.
//! It asks instead, through a message-only window in the search process; the
//! window switches its mode and then shows itself, and GPUI draws it while
//! it is being shown, so the first frame on screen is the right one.
//!
//! The message-only window's procedure runs inside GPUI's message loop, or
//! while this thread waits for an answer from the tray, maybe in an update:
//! so it only passes the request on through a channel.

pub use crate::base::messages::{Mode, Page};
use crate::base::messages::{received, ToWindow, WINDOW_CLASS};
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The flag that starts it showing the convert window.
pub const CONVERT: &str = "--show-convert";

impl Mode {
    /// The command-line flag that starts the process showing this mode.
    pub fn flag(self) -> &'static str {
        match self {
            Mode::Search => "--show",
            Mode::History => "--show-history",
            Mode::Dictations => "--show-dictations",
        }
    }
}

static ASKED: Mutex<Option<UnboundedSender<ToWindow>>> = Mutex::new(None);

/// In the search process, on the GPUI thread: makes the control window.
/// The tray's requests come out of the receiver.
pub fn listen() -> UnboundedReceiver<ToWindow> {
    let (tx, rx) = unbounded();
    *ASKED.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    unsafe {
        let instance = GetModuleHandleW(null());
        let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: instance, lpszClassName: WINDOW_CLASS, ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let h = CreateWindowExW(0, WINDOW_CLASS, WINDOW_CLASS, 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), instance, null());
        if h.is_null() {
            crate::log!("search window: no control window ({})", GetLastError());
        }
    }
    rx
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != WM_COPYDATA {
        return unsafe { DefWindowProcW(h, msg, wp, lp) };
    }
    unsafe { received(lp) }.is_some_and(pass_on) as LRESULT
}

/// Whether GPUI will get it. Also for what this process asks itself.
pub fn pass_on(request: ToWindow) -> bool {
    ASKED.lock().unwrap_or_else(|p| p.into_inner()).as_ref().is_some_and(|tx| tx.unbounded_send(request).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::messages::List;

    #[test]
    fn accepted_only_once_it_is_queued() {
        assert!(!pass_on(ToWindow::Changed(List::Clipboard))); // nobody listens yet
        let (tx, mut rx) = unbounded();
        *ASKED.lock().unwrap() = Some(tx);
        for m in [ToWindow::Toggle(Mode::History), ToWindow::Settings(Some(Page::Zip)), ToWindow::Changed(List::Dictations)] {
            assert!(pass_on(m.clone()));
            assert_eq!(rx.try_recv().ok(), Some(m));
        }
        drop(rx); // GPUI is gone
        assert!(!pass_on(ToWindow::Toggle(Mode::Search)));
        *ASKED.lock().unwrap() = None;
    }
}
