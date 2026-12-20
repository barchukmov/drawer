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
pub(crate) mod engine;
pub(crate) mod fuzzy;
pub(crate) mod history;
pub(crate) mod item;
pub(crate) mod keys;
pub(crate) mod rank;
mod recent;
pub(crate) mod source;
pub(crate) mod sources;
pub(crate) mod view;
pub(crate) mod views;

pub use bar::run;

use sources::everything;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use std::sync::atomic::{AtomicIsize, Ordering};

/// The bar's window title; the tray finds the window by it.
pub const TITLE: &str = "Drawer Spotlight";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The bar's window, if its process is running.
pub fn find() -> HWND {
    find_titled(TITLE)
}

pub fn find_titled(title: &str) -> HWND {
    let title = wide(title);
    unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) }
}

/// `show`: the flag that shows one of the process's windows once it's up.
fn spawn(show: Option<&str>) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--spotlight").args(show);
    cmd.spawn().map(|_| ()).map_err(|e| format!("Could not start the search bar: {e}"))
}

/// Starts the bar's process hidden, so the first shortcut press is instant.
pub fn prewarm() {
    if find().is_null() {
        if let Err(e) = spawn(None) {
            crate::log!("{e}");
        }
    }
}

/// In the tray: the window that was in front when the bar last opened.
/// Actions picked in the bar run on it.
static BEFORE: AtomicIsize = AtomicIsize::new(0);

/// From the tray's shortcut: shows the bar, or hides it if it has focus.
pub fn toggle() -> Result<(), String> {
    toggle_window(find(), "--show")
}

/// Shows or hides `h`, one of the bar's process's windows (the clipboard
/// history is the other). Null if the process isn't running: then it starts
/// with `flag`, which shows the window.
pub fn toggle_window(h: HWND, flag: &str) -> Result<(), String> {
    let fg = unsafe { GetForegroundWindow() };
    // From one of ours to the other, they're still for the window below.
    if fg.is_null() || ![find(), crate::clipboard::find()].contains(&fg) {
        BEFORE.store(fg as isize, Ordering::Relaxed);
    }
    if h.is_null() {
        return spawn(Some(flag));
    }
    crate::log!("{flag}: {:?} visible {}, in front {:?}", h, unsafe { IsWindowVisible(h) } != 0, fg);
    unsafe {
        if IsWindowVisible(h) != 0 && fg == h {
            ShowWindow(h, SW_HIDE);
        } else {
            show(h);
        }
    }
    Ok(())
}

/// In the tray: the window the bar was last opened over, if it's still there.
pub fn opened_over() -> HWND {
    let h = BEFORE.load(Ordering::Relaxed) as HWND;
    if unsafe { IsWindow(h) } != 0 { h } else { std::ptr::null_mut() }
}

/// In the tray, before running a job picked in the bar that works on the
/// window in front (a launch takes `opened_over` and doesn't wait): waits
/// for the bar to hide and puts the window it opened over back in front (the
/// bar allowed us to take the foreground). Whether that window is in front now.
pub fn give_focus_back() -> bool {
    let ours = [find(), crate::clipboard::find()];
    crate::pump_until(1000, || ours.iter().all(|&h| h.is_null() || unsafe { IsWindowVisible(h) } == 0));
    let before = opened_over();
    unsafe {
        if before.is_null() {
            return false;
        }
        if GetForegroundWindow() == before {
            return true;
        }
        SetForegroundWindow(before);
    }
    let there = crate::pump_until(500, || unsafe { GetForegroundWindow() } == before);
    if !there {
        crate::log!("could not give the focus back to the window under the search bar");
    }
    crate::pump_for(30); // let it settle its own focus (the edit box) too
    there
}

/// Opens an item a shortcut is bound to, through the source that found it,
/// as Enter in the bar would. In the tray, on a launch thread: finding the
/// item may read the app list or touch the disk, and the shell takes its time.
pub fn open(saved: &bias::Saved) -> Result<(), String> {
    let cfg = crate::settings::get();
    let all = sources::all(&cfg);
    let Some(src) = all.iter().find(|s| s.name() == saved.source).cloned() else {
        return Err(format!("{} can't be opened by a shortcut.", saved.title));
    };
    let item = src.resolve(&saved.id).ok_or_else(|| {
        if saved.source == everything::NAME && everything::is_everything(saved.id.as_ref(), &cfg.everything_exe) {
            everything::not_installed(&cfg.everything_exe)
        } else {
            format!("{} is gone, so its shortcut does nothing.", saved.title)
        }
    })?;
    src.activate(&item, source::Activation::Open)
}

/// In the tray, whenever the shortcuts change: the app list is read ahead
/// if a shortcut opens an app (without icons: the tray draws none).
pub fn prepare_shortcuts(bindings: &[crate::bindings::Binding]) {
    sources::apps::skip_icons();
    if bindings.iter().any(|b| b.item.source == sources::apps::NAME) {
        sources::apps::prewarm();
    }
}

/// In the bar's process, when one of its windows shows: reads its keys
/// again. Returns the shortcuts that work anywhere.
pub fn read_shortcuts() -> Vec<crate::bindings::Binding> {
    let s = crate::settings::load();
    keys::set_current(s.window_bindings());
    s.bindings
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
    hide_window(find());
}

pub fn hide_window(h: HWND) {
    if !h.is_null() {
        unsafe { ShowWindow(h, SW_HIDE) };
    }
}
