//! The spotlight bar: a floating search box, like macOS Spotlight.
//!
//! It is built from three layers that know nothing about each other:
//!
//! - **sourcing** (`source`, `sources/`): a [`source::Source`] turns a query
//!   into [`item::Item`]s and knows how to open them. It has no say in the
//!   order or the looks.
//! - **sorting** (`rank`): a [`rank::Ranker`] merges what every source found
//!   and orders it.
//! - **visual** (`view`, `views/`): an [`view::ItemView`] draws an item's row
//!   and, when the row is expanded, its detail component. Views are picked
//!   by `Item::kind`.
//!
//! `engine` runs sourcing + sorting off the UI thread; `bar` is the window.
//!
//! Like the settings window, the bar runs in its own process
//! (`drawer.exe --spotlight`), so GPUI never shares a thread with the tray's
//! clipboard and hotkey pumping. The tray starts it hidden at launch and
//! shows / hides it on the shortcut; it hides itself when it loses focus.

mod bar;
pub(crate) mod bias;
mod engine;
pub(crate) mod fuzzy;
pub(crate) mod history;
mod item;
mod rank;
mod source;
mod sources;
mod view;
mod views;

pub use bar::run;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The bar's window title; the tray finds the window by it.
pub const TITLE: &str = "Drawer Spotlight";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The bar's window, if its process is running.
pub fn find() -> HWND {
    let title = wide(TITLE);
    unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) }
}

fn spawn(show: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--spotlight");
    if show {
        cmd.arg("--show");
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("Could not start the search bar: {e}"))
}

/// Starts the bar's process hidden, so the first shortcut press is instant.
pub fn prewarm() {
    if find().is_null() {
        if let Err(e) = spawn(false) {
            crate::log!("{e}");
        }
    }
}

/// From the tray's shortcut: shows the bar, or hides it if it has focus.
pub fn toggle() -> Result<(), String> {
    let h = find();
    if h.is_null() {
        return spawn(true);
    }
    unsafe {
        if IsWindowVisible(h) != 0 && GetForegroundWindow() == h {
            ShowWindow(h, SW_HIDE);
        } else {
            show(h);
        }
    }
    Ok(())
}

/// Closes the bar's process (the tray is exiting).
pub fn close() {
    let h = find();
    if !h.is_null() {
        unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
    }
}

/// Places the bar on the monitor under the mouse, a fifth of the way down,
/// and brings it to the front.
pub fn show(h: HWND) {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(h, &mut r);
        let work = mi.rcWork;
        let x = work.left + (work.right - work.left - (r.right - r.left)) / 2;
        let y = work.top + (work.bottom - work.top) / 5;
        SetWindowPos(h, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW);
        BringWindowToTop(h);
        SetForegroundWindow(h);
    }
}

/// Hides the bar (from inside its own process).
pub fn hide() {
    let h = find();
    if !h.is_null() {
        unsafe { ShowWindow(h, SW_HIDE) };
    }
}
