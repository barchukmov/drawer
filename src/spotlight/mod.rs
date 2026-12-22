//! The spotlight bar: a floating search box, like macOS Spotlight.
//!
//! It is built from three layers that know nothing about each other:
//!
//! - **sourcing** (`source`, `sources/`): a [`source::Source`] turns a query
//!   into [`item::Item`]s and knows how to open them. It has no say in the
//!   order or the looks.
//! - **sorting** (`rank`): a [`rank::Ranker`] merges what every source found
//!   and orders it.
//! - **visual** (`view`, `views/`): an [`view::ItemView`] draws an item's
//!   row. Views are picked by `Item::kind`.
//!
//! `engine` runs sourcing + sorting off the UI thread; `bar` is the Search
//! mode of the search window (`shell`), whose other mode is the clipboard
//! history; `chrome` is the look they share.
//!
//! Search and Settings share one GPUI process
//! (`drawer.exe --spotlight`), so GPUI never shares a thread with the tray's
//! clipboard and hotkey pumping. The tray starts it hidden at launch and asks
//! it to show a mode, or hide, on the shortcuts (`control`); it hides itself
//! when it loses focus.

mod bar;
pub(crate) mod bias;
pub(crate) mod chrome;
pub(crate) mod control;
pub(crate) mod engine;
pub(crate) mod fuzzy;
pub(crate) mod history;
pub(crate) mod item;
pub(crate) mod keys;
pub(crate) mod rank;
pub(crate) mod recent;
pub(crate) mod shell;
pub(crate) mod source;
pub(crate) mod sources;
pub(crate) mod view;
pub(crate) mod views;

pub use shell::{run, session};

use sources::everything;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use std::sync::atomic::{AtomicIsize, Ordering};

/// The search window's title; the tray finds the window by it.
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

// Only the tray thread starts a shell. Hold on to the child until it
// announces readiness so quick shortcuts during prewarm cannot spawn peers.
thread_local! {
    static STARTING: std::cell::RefCell<Option<(std::process::Child, Option<control::Request>)>> = const { std::cell::RefCell::new(None) };
}

fn request(mode: Option<control::Request>) -> Result<(), String> {
    STARTING.with_borrow_mut(|starting| {
        if let Some((child, wanted)) = starting {
            if child.try_wait().map_err(|e| e.to_string())?.is_none() {
                if mode.is_some() {
                    *wanted = mode;
                }
                return Ok(());
            }
            *starting = None;
        }
        if !find().is_null() {
            return match mode {
                Some(mode) if !control::ask(mode) => Err("Drawer's windows aren't responding.".into()),
                _ => Ok(()),
            };
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let child = std::process::Command::new(exe).arg("--spotlight").spawn()
            .map_err(|e| format!("Could not start the interface: {e}"))?;
        *starting = Some((child, mode));
        Ok(())
    })
}

pub fn ready() {
    if let Some((_, Some(mode))) = STARTING.take() {
        if !control::ask(mode) {
            crate::ui::notify("Could not show the requested window.", crate::ui::Kind::Error);
        }
    }
}

pub fn prewarm() {
    if let Err(e) = request(None) {
        crate::log!("{e}");
    }
}

/// In the tray: the window that was in front when the bar last opened.
/// Actions picked in the bar run on it.
static BEFORE: AtomicIsize = AtomicIsize::new(0);

/// From the tray's shortcut: shows the search window in Search mode, or
/// hides it if it shows that already.
pub fn toggle() -> Result<(), String> {
    toggle_mode(control::Mode::Search)
}

/// In the tray: asks the search window to show `mode`, or to hide if it
/// shows that already. Starts its process showing `mode` if it isn't running.
pub fn toggle_mode(mode: control::Mode) -> Result<(), String> {
    let fg = unsafe { GetForegroundWindow() };
    // From one mode to the other, they're still for the window below.
    if fg.is_null() || fg != find() {
        BEFORE.store(fg as isize, Ordering::Relaxed);
    }
    request(Some(control::Request::Toggle(mode)))
}

pub fn settings() -> Result<(), String> {
    request(Some(control::Request::Settings))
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
pub fn give_focus_back(before: HWND) -> bool {
    if before.is_null() || unsafe { IsWindow(before) } == 0 {
        return false;
    }
    let ours = find();
    if !crate::pump_until(1000, || ours.is_null() || unsafe { IsWindowVisible(ours) } == 0) {
        return false;
    }
    let fg = unsafe { GetForegroundWindow() };
    if fg != before {
        // Never steal focus back from a different app the user switched to.
        if !fg.is_null() && fg != ours {
            return false;
        }
        unsafe { SetForegroundWindow(before) };
        if !crate::pump_until(500, || unsafe { GetForegroundWindow() } == before) {
            return false;
        }
    }
    crate::pump_for(30);
    (unsafe { GetForegroundWindow() }) == before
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
    if let Some((mut child, _)) = STARTING.take() {
        if h.is_null() {
            // A hidden, still-starting child has no window to close yet.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    if !h.is_null() {
        unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
    }
}

/// A window of logical `size` at `dpi`, in pixels, with the frame Windows
/// adds around it (`frame`).
fn pixels(size: (f32, f32), dpi: u32, frame: (i32, i32)) -> (i32, i32) {
    let px = |v: f32| (v * dpi as f32 / 96.).round() as i32;
    (px(size.0) + frame.0, px(size.1) + frame.1)
}

/// The left edge that centres a window `width` wide in `work`.
fn centred(work: RECT, width: i32) -> i32 {
    work.left + (work.right - work.left - width) / 2
}

unsafe fn work_area(monitor: HMONITOR) -> RECT {
    unsafe {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        mi.rcWork
    }
}

unsafe fn window_rect(h: HWND) -> RECT {
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(h, &mut r);
        r
    }
}

/// How much bigger than its content the window is.
unsafe fn frame_of(h: HWND) -> (i32, i32) {
    unsafe {
        let (r, mut c): (RECT, RECT) = (window_rect(h), std::mem::zeroed());
        GetClientRect(h, &mut c);
        (r.right - r.left - c.right, r.bottom - r.top - c.bottom)
    }
}

/// Gives the window a logical `size`, its top edge where it is and centred
/// on its monitor, in one move. Sends WM_SIZE: not from inside a GPUI update.
pub fn resize(h: HWND, size: (f32, f32)) {
    if h.is_null() {
        return;
    }
    unsafe {
        let (w, height) = pixels(size, GetDpiForWindow(h), frame_of(h));
        let r = window_rect(h);
        if (r.right - r.left, r.bottom - r.top) == (w, height) {
            return;
        }
        let x = centred(work_area(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST)), w);
        SetWindowPos(h, std::ptr::null_mut(), x, r.top, w, height, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Places the window, at the logical `size` it's about to show, on the monitor
/// under the mouse, a fifth of the way down, and brings it to the front. Sends
/// WM_SIZE: not from inside a GPUI update.
pub fn show(h: HWND, size: (f32, f32)) {
    if h.is_null() {
        return;
    }
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let work = work_area(mon);
        let y = work.top + (work.bottom - work.top) / 5;
        let (mut dpi, mut dpi_y) = (96, 96);
        GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        // To a monitor at another scale, over there first, still hidden:
        // Windows rescales a window as it crosses, which would undo the size.
        if GetDpiForWindow(h) != dpi {
            SetWindowPos(h, std::ptr::null_mut(), centred(work, window_rect(h).right - window_rect(h).left), y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let (w, height) = pixels(size, dpi, frame_of(h));
        SetWindowPos(h, HWND_TOPMOST, centred(work, w), y, w, height, SWP_SHOWWINDOW);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_centres_by_the_monitor_s_scale() {
        assert_eq!(pixels((680., 58.), 96, (0, 0)), (680, 58));
        assert_eq!(pixels((780., 520.), 144, (0, 0)), (1170, 780));
        assert_eq!(pixels((680., 58.), 120, (2, 1)), (852, 74));
        let second = RECT { left: 1920, top: 0, right: 4480, bottom: 1400 };
        assert_eq!((centred(second, 680), centred(second, 780)), (2860, 2810));
    }
}
