//! The spotlight bar: a floating search box, like macOS Spotlight.
//!
//! What finds and orders the results is `crate::search`; the sources it has are
//! listed in `sources`. Here is what's seen of it: `views` draws a result's row.
//! `bar` is the Search mode of the search window (`shell`), whose other is the
//! History (`ui::history`); `chrome` is the look they share. What the bar needs
//! of the disk is in `edits`.
//!
//! Search, Settings and the convert window share one GPUI process
//! (`drawer.exe --spotlight`), so GPUI never shares a thread with the tray's
//! clipboard and hotkey pumping. The tray starts it hidden at launch and asks
//! it to show a mode, or hide, on the shortcuts (`control`); it hides itself
//! when it loses focus.

mod bar;
pub(crate) mod bias;
pub(crate) mod chrome;
pub(crate) mod control;
mod documents;
pub(crate) mod edits;
pub(crate) mod fuzzy;
pub(crate) mod history;
pub(crate) mod keys;
pub(crate) mod links;
pub(crate) mod names;
pub(crate) mod offers;
pub(crate) mod preview;
pub(crate) mod recent;
pub(crate) mod shell;
pub(crate) mod sources;
pub(crate) mod views;
pub(crate) mod watch;

pub use shell::{run, session};

use crate::base::messages::{to_window, SendResult, ToWindow};
use crate::platform::shell::LaunchOutcome;
use crate::platform::wait::{pump_for, pump_until};
use crate::platform::wide;
use crate::platform::window::{on_foreground_change, program_of};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use std::sync::atomic::{AtomicIsize, Ordering};

pub use crate::base::messages::{find_titled, search_window as find, SEARCH_TITLE as TITLE};

/// The process being started, until it says that it takes requests, and the
/// last thing asked for meanwhile.
type Starting<C> = Option<(C, Option<ToWindow>)>;

// Only the tray thread starts a shell. Hold on to the child until it
// announces readiness so quick shortcuts during prewarm cannot spawn peers.
thread_local! {
    static STARTING: std::cell::RefCell<Starting<std::process::Child>> = const { std::cell::RefCell::new(None) };
}

/// Whether the process can be asked for `mode` now. If it's still starting,
/// even with its window up, `mode` is kept until it's ready; if it isn't
/// `there` at all, it's started.
fn now_or_when_ready<C>(
    starting: &mut Starting<C>,
    mode: Option<ToWindow>,
    runs: impl FnOnce(&mut C) -> Result<bool, String>,
    there: impl FnOnce() -> bool,
    start: impl FnOnce() -> Result<C, String>,
) -> Result<bool, String> {
    if let Some((child, wanted)) = starting {
        if runs(child)? {
            if mode.is_some() {
                *wanted = mode;
            }
            return Ok(false);
        }
        *starting = None;
    }
    if there() {
        return Ok(true);
    }
    *starting = Some((start()?, mode));
    Ok(false)
}

fn request(mode: Option<ToWindow>) -> Result<(), String> {
    let there = STARTING.with_borrow_mut(|starting| {
        let runs = |child: &mut std::process::Child| child.try_wait().map(|ended| ended.is_none()).map_err(|e| e.to_string());
        now_or_when_ready(starting, mode.clone(), runs, || !find().is_null(), || {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            std::process::Command::new(exe).arg("--spotlight").spawn().map_err(|e| format!("Could not start the interface: {e}"))
        })
    })?;
    // Not in the borrow above: other processes' messages come in meanwhile.
    match mode {
        Some(mode) if there && to_window(&mode) != SendResult::Accepted => Err("Drawer's windows aren't responding.".into()),
        _ => Ok(()),
    }
}

/// The process takes requests from now on: it gets the one that waited.
pub fn ready() {
    if let Some((_, Some(mode))) = STARTING.take() {
        if to_window(&mode) != SendResult::Accepted {
            crate::ui::notify("Could not show the requested window.", crate::ui::Kind::Error);
        }
    }
}

pub fn prewarm() {
    if request(None).is_err() {
        crate::log!("could not start search");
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
    let fg = leave_start(unsafe { GetForegroundWindow() });
    // From one mode to the other, they're still for the window below.
    if fg.is_null() || fg != find() {
        BEFORE.store(fg as isize, Ordering::Relaxed);
    }
    request(Some(ToWindow::Toggle(mode)))
}

/// The Start menu, or the search it turns into, covers every other window,
/// ours too, and takes the keys. Closes it if it's in front, by going back to
/// the window under it. Returns the window that's in front then.
fn leave_start(fg: HWND) -> HWND {
    if !matches!(program_of(fg).as_str(), "StartMenuExperienceHost.exe" | "SearchHost.exe" | "SearchApp.exe") {
        return fg;
    }
    let under = unsafe { top_window() };
    let taskbar = wide("Shell_TrayWnd");
    unsafe { SetForegroundWindow(if under.is_null() { FindWindowW(taskbar.as_ptr(), std::ptr::null()) } else { under }) };
    let gone = pump_until(600, || unsafe { GetForegroundWindow() != fg && !on_screen(fg) });
    crate::log!("search window: the Start menu was open; {}", if gone { "closed it" } else { "it didn't close" });
    under
}

/// Visible, and not cloaked (how Windows hides Start, and Store apps).
unsafe fn on_screen(h: HWND) -> bool {
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    unsafe {
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(h, DWMWA_CLOAKED as _, &mut cloaked as *mut u32 as *mut _, 4);
        IsWindowVisible(h) != 0 && cloaked == 0
    }
}

/// The highest ordinary window: not minimized, nor one that floats over all.
unsafe fn top_window() -> HWND {
    unsafe extern "system" fn each(h: HWND, found: LPARAM) -> BOOL {
        unsafe {
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let floats = ex & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST) != 0;
            if floats || IsIconic(h) != 0 || GetWindowTextLengthW(h) == 0 || !on_screen(h) {
                return 1;
            }
            *(found as *mut HWND) = h;
            0
        }
    }
    let mut found: HWND = std::ptr::null_mut();
    unsafe { EnumWindows(Some(each), &mut found as *mut HWND as LPARAM) };
    found
}

pub fn settings(page: Option<control::Page>) -> Result<(), String> {
    request(Some(ToWindow::Settings(page)))
}

/// Shows the convert window.
pub fn convert() -> Result<(), String> {
    request(Some(ToWindow::Convert(Vec::new())))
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
    if !pump_until(1000, || ours.is_null() || unsafe { IsWindowVisible(ours) } == 0) {
        return false;
    }
    let fg = unsafe { GetForegroundWindow() };
    if fg != before {
        // Never steal focus back from a different app the user switched to.
        if !fg.is_null() && fg != ours {
            return false;
        }
        unsafe { SetForegroundWindow(before) };
        if !pump_until(500, || unsafe { GetForegroundWindow() } == before) {
            return false;
        }
    }
    pump_for(30);
    (unsafe { GetForegroundWindow() }) == before
}

/// Opens an item a shortcut is bound to, through the source that found it,
/// as Enter in the bar would. In the tray, on a launch thread: finding the
/// item may read the app list or touch the disk, and the shell takes its time.
pub fn open(saved: &crate::core::refs::ItemRef) -> Result<LaunchOutcome, crate::base::notices::Problem> {
    sources::all(&crate::settings::get()).open(saved)
}

/// In the tray, whenever the shortcuts change: what needs long to find an item
/// begins to read ahead.
pub fn prepare_shortcuts(bindings: &[crate::bindings::Binding]) {
    sources::registered().prepare_shortcuts(bindings.iter().map(|b| &b.item));
}

/// In the bar's process, when one of its windows shows: reads its keys
/// again. Returns the shortcuts that work anywhere.
pub fn read_shortcuts() -> Vec<crate::bindings::Binding> {
    let since = crate::settings::turn();
    use_shortcuts(since, load_shortcuts())
}

/// The first half of [`read_shortcuts`], for any thread. None if they couldn't
/// be read.
pub fn load_shortcuts() -> Option<crate::settings::Settings> {
    crate::settings::try_load().map_err(|_| crate::log!("could not reload settings")).ok()
}

/// The other half, which reads no file. `since`: the
/// [`turn`](crate::settings::turn) as reading them began. The History does this on
/// the thread with the windows and the bar on its own (`edits`): one at a time, or
/// the keys of the older settings could be set last.
pub fn use_shortcuts(since: u64, read: Option<crate::settings::Settings>) -> Vec<crate::bindings::Binding> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
    // If they couldn't be read, the last ones that could stay.
    if let Some(s) = read {
        crate::settings::set_read(s, since);
    }
    let s = crate::settings::get();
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

/// How long a change of size takes: 5 frames at 60 Hz.
const GLIDE: f32 = 5. / 60.;

/// A rectangle (left, top, width, height) `t` of the way from `a` to `b`,
/// quick at first.
fn between(a: [i32; 4], b: [i32; 4], t: f32) -> [i32; 4] {
    let t = 1. - (1. - t).powi(3);
    std::array::from_fn(|i| a[i] + ((b[i] - a[i]) as f32 * t).round() as i32)
}

/// What a change of size is done to: the window, or a test's.
trait Resized {
    fn is_visible(&self) -> bool;
    /// Ready at the start of the screen's next frame.
    async fn next_frame(&self);
    /// How far it is by now, 0 to 1.
    fn progress(&self) -> f32;
    fn place(&self, to: [i32; 4]);
    /// Draws what's in it, at the size it has now, before this returns.
    fn draw(&self);
}

/// Goes `from` one rectangle `to` the other, or there at once if it's hidden.
///
/// The window is transparent: its outline and rounded corners are only drawn, so
/// they're where they belong once there's a frame of that size. Each size is drawn
/// in the same step, not when Windows gets to it: a paint waits for all that was
/// sent to the thread, and as the window opens or switches that's what was read
/// for it. The window would be ahead of its corners meanwhile, and cut them off.
async fn resize(window: &impl Resized, from: [i32; 4], to: [i32; 4]) {
    loop {
        if !window.is_visible() {
            return window.place(to);
        }
        window.next_frame().await;
        let t = window.progress().min(1.);
        window.place(between(from, to, t));
        window.draw();
        if t >= 1. {
            return;
        }
    }
}

struct Gliding {
    h: HWND,
    since: std::time::Instant,
    ex: gpui_kit::BackgroundExecutor,
}

impl Resized for Gliding {
    fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.h) != 0 }
    }

    async fn next_frame(&self) {
        self.ex
            .spawn(async {
                if unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() } < 0 {
                    std::thread::sleep(std::time::Duration::from_millis(8));
                }
            })
            .await;
    }

    fn progress(&self) -> f32 {
        self.since.elapsed().as_secs_f32() / GLIDE
    }

    fn place(&self, [x, y, w, height]: [i32; 4]) {
        unsafe { SetWindowPos(self.h, std::ptr::null_mut(), x, y, w, height, SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    fn draw(&self) {
        draw_now(self.h);
    }
}

/// Has GPUI draw the window before this returns, if it changed. Nothing happens to
/// a hidden one. As WM_SIZE, WM_PAINT takes the app: not from inside a GPUI update.
fn draw_now(h: HWND) {
    unsafe { RedrawWindow(h, std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_UPDATENOW) };
}

/// Gives the window a logical `size` over a few frames, its top edge where it
/// is and centred; at once if it's hidden. Dropping the future
/// stops it. SetWindowPos sends WM_SIZE: not from inside a GPUI update.
pub async fn glide(size: (f32, f32), ex: gpui_kit::BackgroundExecutor) {
    let h = find();
    if h.is_null() {
        return;
    }
    let (from, to) = unsafe {
        let r = window_rect(h);
        let (dpi, frame) = (GetDpiForWindow(h), frame_of(h));
        let (w, height) = pixels(size, dpi, frame);
        let work = work_area(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST));
        ([r.left, r.top, r.right - r.left, r.bottom - r.top], [centred(work, w), r.top.min(work.bottom - height).max(work.top), w, height])
    };
    if from != to {
        resize(&Gliding { h, since: std::time::Instant::now(), ex }, from, to).await;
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
        let x = centred(work, w);
        let y = y.min(work.bottom - height).max(work.top); // a tall one on a low screen
        SetWindowPos(h, HWND_TOPMOST, x, y, w, height, SWP_SHOWWINDOW);
        draw_now(h); // else it has the frame of when it closed until the focus came
        BringWindowToTop(h);
        SetForegroundWindow(h);
    }
}

// Set while the window is being brought to the front (`appear`).
thread_local! {
    static APPEARING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// One outline: Windows cuts the window's corners, and draws its border and its
/// shadow around that. GPUI makes pop-ups as windows with a hidden title bar,
/// whose own frame, a pixel outside of what's drawn, has other corners than a
/// frame drawn inside it. `border`: 0x00BBGGRR.
pub fn one_outline(h: HWND, border: u32) {
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
    unsafe {
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        if style & WS_CAPTION != 0 {
            SetWindowLongW(h, GWL_STYLE, (style & !WS_CAPTION | WS_POPUP) as i32);
            SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        for (what, value) in [(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND as u32), (DWMWA_BORDER_COLOR, border)] {
            DwmSetWindowAttribute(h, what as u32, &value as *const u32 as *const _, 4); // Windows 10 has neither
        }
    }
}

/// Shows the window as `show`, and makes sure it has the focus. Windows can
/// refuse that; then the window doesn't stay.
pub async fn appear(size: (f32, f32), border: u32, ex: gpui_kit::BackgroundExecutor) {
    let h = find();
    if h.is_null() {
        return;
    }
    APPEARING.set(true);
    one_outline(h, border);
    show(h, size);
    for _ in 0..15 {
        if unsafe { GetForegroundWindow() == h || IsWindowVisible(h) == 0 } {
            break;
        }
        ex.timer(std::time::Duration::from_millis(20)).await;
        unsafe { SetForegroundWindow(h) };
    }
    APPEARING.set(false);
    if hide_unless_focused(h) {
        edits::log("search window: Windows didn't give it the focus, so it's hidden");
    }
}

/// Hides the window if it's showing while another has the focus.
fn hide_unless_focused(h: HWND) -> bool {
    let fg = unsafe { GetForegroundWindow() };
    // None in front: in between two windows. The next one comes soon.
    let stray = !h.is_null() && !fg.is_null() && fg != h && unsafe { IsWindowVisible(h) } != 0;
    if stray {
        hide_window(h);
    }
    stray
}

/// In the search process, on the GPUI thread: hears of every change of focus
/// in Windows. GPUI only tells when our window had it and lost it.
pub fn watch_focus() {
    unsafe extern "system" fn moved(_: HANDLE, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
        if !APPEARING.get() && !crate::drag::busy() {
            hide_unless_focused(find());
        }
    }
    if !on_foreground_change(moved) {
        edits::log("search window: can't follow the focus");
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

    /// Whoever ends last, and however many: the keys are those of the settings that
    /// were read last, and so are the settings.
    #[test]
    fn the_keys_are_those_of_the_settings_in_use() {
        use crate::bindings::Binding;
        use crate::settings::{self, Hotkey, Settings};
        let key = |n: u64| Binding { hotkey: Hotkey { mods: 0, vk: n as u32 }, item: crate::core::refs::ItemRef { source: "a".into(), id: "a".into(), title: "a".into() } };
        let with = |n: u64| Settings { search_bindings: vec![key(n)], ..Settings::default() };
        let last = std::thread::scope(|s| {
            let readers: Vec<_> = (0..8).map(|_| s.spawn(|| (0..500).map(|_| {
                let since = settings::turn();
                use_shortcuts(since, Some(with(since)));
                since
            }).max())).collect();
            readers.into_iter().filter_map(|r| r.join().unwrap()).max().unwrap()
        });
        let vks = |all: Vec<Binding>| all.iter().map(|b| b.hotkey.vk).collect::<Vec<_>>();
        let latest = vks(with(last).window_bindings());
        assert!(latest.contains(&(last as u32)));
        assert_eq!((vks(settings::get().window_bindings()), vks(keys::current())), (latest.clone(), latest.clone()));
        // If they can't be read, the last that could stay.
        use_shortcuts(settings::turn(), None);
        assert_eq!(vks(keys::current()), latest);
        settings::set(Settings::default());
    }

    #[test]
    fn what_is_asked_before_it_is_ready_waits_for_that() {
        let (search, settings) = (ToWindow::Toggle(control::Mode::Search), ToWindow::Settings(None));
        let ask = |starting: &mut Starting<u32>, mode, runs, there| now_or_when_ready(starting, mode, |_| Ok(runs), || there, || Ok(7));
        let mut starting = None;
        // Started ahead, with nothing to show.
        assert_eq!(ask(&mut starting, None, true, false), Ok(false));
        assert_eq!(starting, Some((7, None)));
        // The window being up doesn't make it ready. The latest counts.
        assert_eq!(ask(&mut starting, Some(search.clone()), true, false), Ok(false));
        assert_eq!(ask(&mut starting, Some(settings.clone()), true, true), Ok(false));
        assert_eq!(ask(&mut starting, None, true, true), Ok(false));
        // `ready` takes it, and from then on it's asked directly.
        assert_eq!(starting.take(), Some((7, Some(settings.clone()))));
        assert_eq!(ask(&mut starting, Some(search.clone()), true, true), Ok(true));
        assert_eq!(starting, None);
        // One that ended before it was ready is started again.
        let mut starting = Some((3, None));
        assert_eq!(ask(&mut starting, Some(search.clone()), false, false), Ok(false));
        assert_eq!(starting, Some((7, Some(search.clone()))));
    }

    /// What was done to a window, in order. It gets there in four frames, and is
    /// hidden after `shown` of them.
    struct Steps {
        done: std::cell::RefCell<Vec<Step>>,
        frames: std::cell::Cell<u32>,
        shown: u32,
    }

    #[derive(Clone, Debug, PartialEq)]
    enum Step {
        /// Whatever else the thread has to do comes in here, and so does the screen.
        Frame,
        Place([i32; 4]),
        Draw,
    }

    impl Resized for Steps {
        fn is_visible(&self) -> bool {
            self.frames.get() < self.shown
        }

        async fn next_frame(&self) {
            self.frames.set(self.frames.get() + 1);
            self.done.borrow_mut().push(Step::Frame);
        }

        fn progress(&self) -> f32 {
            self.frames.get() as f32 / 4.
        }

        fn place(&self, to: [i32; 4]) {
            self.done.borrow_mut().push(Step::Place(to));
        }

        fn draw(&self) {
            self.done.borrow_mut().push(Step::Draw);
        }
    }

    fn steps(from: [i32; 4], to: [i32; 4], shown: u32) -> Vec<Step> {
        let window = Steps { done: Default::default(), frames: Default::default(), shown };
        futures::executor::block_on(resize(&window, from, to));
        window.done.into_inner()
    }

    /// The corners are drawn, the window isn't: neither is ever a frame ahead.
    #[test]
    fn every_size_is_drawn_before_the_next_frame() {
        let (bar, history) = ([620, 200, 680, 58], [570, 200, 780, 520]);
        for (from, to) in [(bar, history), (history, bar)] {
            let want: Vec<Step> = (1..=4).flat_map(|i| [Step::Frame, Step::Place(between(from, to, i as f32 / 4.)), Step::Draw]).collect();
            assert_eq!(steps(from, to, u32::MAX), want);
            assert_eq!(want[10], Step::Place(to));
        }
    }

    #[test]
    fn a_window_that_hides_meanwhile_gets_its_size_at_once() {
        let (from, to) = ([620, 200, 680, 58], [570, 200, 780, 520]);
        assert_eq!(steps(from, to, 0), [Step::Place(to)]);
        assert_eq!(steps(from, to, 1), [Step::Frame, Step::Place(between(from, to, 0.25)), Step::Draw, Step::Place(to)]);
    }

    #[test]
    fn sizes_and_centres_by_the_monitor_s_scale() {
        assert_eq!(pixels((680., 58.), 96, (0, 0)), (680, 58));
        assert_eq!(pixels((780., 520.), 144, (0, 0)), (1170, 780));
        assert_eq!(pixels((680., 58.), 120, (2, 1)), (852, 74));
        let second = RECT { left: 1920, top: 0, right: 4480, bottom: 1400 };
        assert_eq!((centred(second, 680), centred(second, 780)), (2860, 2810));
    }
}
