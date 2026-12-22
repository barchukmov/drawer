//! How the tray asks the search window to open in one of its modes.
//!
//! The tray doesn't show the window itself: it would show whatever was drawn
//! last (the other mode, say), then the window would catch up a frame later.
//! It asks instead, through a message-only window in the search process; the
//! window switches its mode and then shows itself, and GPUI draws it while
//! it is being shown, so the first frame on screen is the right one.
//!
//! The message-only window's procedure runs inside GPUI's message loop, not
//! in an update, so it only passes the request on through a channel.

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// What the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Search,
    Clipboard,
    Dictation,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Search, Mode::Clipboard, Mode::Dictation];

    /// The command-line flag that starts the process showing this mode.
    pub fn flag(self) -> &'static str {
        match self {
            Mode::Search => "--show",
            Mode::Clipboard => crate::clipboard::SHOW,
            Mode::Dictation => crate::dictation::SHOW,
        }
    }
}

const CLASS: &str = "DrawerSpotlightControl";
const WM_ASK: u32 = WM_APP + 1;

static ASKED: Mutex<Option<UnboundedSender<Mode>>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// In the tray: asks the search process to open `mode`, or to hide if it
/// shows that already. False if it has no control window (yet).
pub fn ask(mode: Mode) -> bool {
    let class = wide(CLASS);
    unsafe {
        let h = FindWindowExW(HWND_MESSAGE, null_mut(), class.as_ptr(), null());
        if h.is_null() {
            return false;
        }
        // We got the shortcut, so we may take the foreground: pass that on.
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
        PostMessageW(h, WM_ASK, mode as usize, 0) != 0
    }
}

/// In the search process, on the GPUI thread: makes the control window.
/// The tray's requests come out of the receiver.
pub fn listen() -> UnboundedReceiver<Mode> {
    let (tx, rx) = unbounded();
    *ASKED.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    let class = wide(CLASS);
    unsafe {
        let instance = GetModuleHandleW(null());
        let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: instance, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let h = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), instance, null());
        if h.is_null() {
            crate::log!("search window: no control window ({})", GetLastError());
        }
    }
    rx
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_ASK {
        let mode = Mode::ALL.get(wp).copied().unwrap_or(Mode::Search);
        if let Some(tx) = ASKED.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            let _ = tx.unbounded_send(mode);
        }
        return 0;
    }
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}
