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

/// The pages of Settings, in the order it lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Shortcuts,
    Search,
    Clipboard,
    Dictation,
    Language,
    Refinement,
    Ocr,
    OpenHere,
    Zip,
    Programs,
    Drawer,
}

impl Page {
    pub const ALL: [Page; 11] =
        [Page::Shortcuts, Page::Search, Page::Clipboard, Page::Dictation, Page::Language, Page::Refinement, Page::Ocr, Page::OpenHere, Page::Zip, Page::Programs, Page::Drawer];
}

/// `WM_ASK`'s number for a page of Settings: this and its place.
const PAGES: usize = 100;

/// What the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Search,
    Clipboard,
    Dictation,
    Convert,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Search, Mode::Clipboard, Mode::Dictation, Mode::Convert];

    /// The command-line flag that starts the process showing this mode.
    pub fn flag(self) -> &'static str {
        match self {
            Mode::Search => "--show",
            Mode::Clipboard => crate::clipboard::SHOW,
            Mode::Dictation => crate::dictation::SHOW,
            Mode::Convert => "--show-convert",
        }
    }
}

#[derive(Clone, Copy)]
pub enum Request {
    /// On one of its pages, or as it is.
    Settings(Option<Page>),
    Toggle(Mode),
    ClipboardChanged,
    DictationsChanged,
}

const CLASS: &str = "DrawerSpotlightControl";
const WM_ASK: u32 = WM_APP + 1;
const WM_CLIPBOARD_CHANGED: u32 = WM_APP + 2;
const WM_DICTATIONS_CHANGED: u32 = WM_APP + 3;

static ASKED: Mutex<Option<UnboundedSender<Request>>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn find() -> HWND {
    let class = wide(CLASS);
    unsafe { FindWindowExW(HWND_MESSAGE, null_mut(), class.as_ptr(), null()) }
}

pub fn clipboard_changed() {
    ask(Request::ClipboardChanged);
}

pub fn dictations_changed() {
    ask(Request::DictationsChanged);
}

/// Send a request to the shared GPUI process.
pub fn ask(request: Request) -> bool {
    unsafe {
        let h = find();
        if h.is_null() {
            return false;
        }
        let code = match request {
            Request::Toggle(Mode::Search) => 0,
            Request::Toggle(Mode::Clipboard) => 1,
            Request::Settings(None) => 2,
            Request::Settings(Some(page)) => PAGES + page as usize,
            Request::Toggle(Mode::Dictation) => 3,
            Request::Toggle(Mode::Convert) => 4,
            Request::ClipboardChanged => return PostMessageW(h, WM_CLIPBOARD_CHANGED, 0, 0) != 0,
            Request::DictationsChanged => return PostMessageW(h, WM_DICTATIONS_CHANGED, 0, 0) != 0,
        };
        // We got the shortcut, so we may take the foreground: pass that on.
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        AllowSetForegroundWindow(pid);
        PostMessageW(h, WM_ASK, code, 0) != 0
    }
}

/// In the search process, on the GPUI thread: makes the control window.
/// The tray's requests come out of the receiver.
pub fn listen() -> UnboundedReceiver<Request> {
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
    let request = match msg {
        WM_ASK => match wp {
            0 => Request::Toggle(Mode::Search),
            1 => Request::Toggle(Mode::Clipboard),
            2 => Request::Settings(None),
            3 => Request::Toggle(Mode::Dictation),
            4 => Request::Toggle(Mode::Convert),
            n => match n.checked_sub(PAGES).and_then(|n| Page::ALL.get(n)) {
                Some(&page) => Request::Settings(Some(page)),
                None => return 0,
            },
        },
        WM_CLIPBOARD_CHANGED => Request::ClipboardChanged,
        WM_DICTATIONS_CHANGED => Request::DictationsChanged,
        _ => return unsafe { DefWindowProcW(h, msg, wp, lp) },
    };
    if let Some(tx) = ASKED.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        let _ = tx.unbounded_send(request);
    }
    0
}
