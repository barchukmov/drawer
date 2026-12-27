#![windows_subsystem = "windows"]

mod actions;
mod base;
mod bindings;
mod calibrate;
mod cleanup;
mod clip;
mod clipboard;
mod convert;
mod converting;
mod core;
mod dictation;
mod drag;
mod elevate;
mod http;
mod icons;
mod jobs;
mod keys;
mod layout;
mod log;
mod media;
mod ocr;
mod patterns;
mod pdf;
mod platform;
mod player;
mod programs;
mod saved_texts;
mod settings;
mod settings_ui;
mod snip;
mod spotlight;
mod startup;
mod tasks;
mod toast;
mod tools;
mod ui;
mod update;
mod youtube;
mod zoom;

use crate::platform::wide;
use actions::How;
use base::messages::{self, to_tray, Recorder, SendResult, ToTray};
use bindings::Reg;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The settings window's title, used to find and focus it.
pub const SETTINGS_TITLE: &str = "Drawer Settings";
/// Checks whether the cleanup model has been idle long enough to stop it.
const TIMER_IDLE: usize = 1;
const TIMER_UPDATE: usize = 0x5550;
/// From the tray itself: does the next thing it was asked for (`ASKED`).
const WM_ASKED: u32 = WM_APP + 6;
/// From a launch's thread: it failed (`jobs::show_failures`).
pub const WM_LAUNCH_FAILED: u32 = WM_APP + 7;
/// From the tray itself: the clipboard window asked for something
/// (`clipboard::next_request`).
pub const WM_CLIPBOARD_ASKED: u32 = WM_APP + 8;
/// From dictation's threads, and the tray itself: news, or a text to paste
/// (`dictation::session`).
pub const WM_DICTATION: u32 = WM_APP + 9;
/// A task has something to say (`tasks`).
pub const WM_TASK: u32 = WM_APP + 11;
/// Recover global shortcuts if the recording window disappears.
const TIMER_RECORDING: usize = 0x5551;
/// Max wait for Ctrl+V to read our text; only reached if the paste never happens.
const PASTE_TIMEOUT_MS: u64 = 1000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// Retype the text on the other language's layout.
    Lang,
    /// Retype the text on the same layout with Caps Lock flipped.
    Caps,
}

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static LAST_HE: Cell<isize> = const { Cell::new(0) };
    static LAST_EN: Cell<isize> = const { Cell::new(0) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    /// Shortcuts are off while this window records one: until it says it's
    /// done, or is seen not to (`messages::is_recording`).
    static PAUSED: Cell<Option<Recorder>> = const { Cell::new(None) };
    /// A hotkey pressed while a job was waiting for the user (the snip);
    /// it cancels the wait and runs once the job has finished.
    pub static PENDING_HOTKEY: Cell<(i32, isize)> = const { Cell::new((0, 0)) };
}

thread_local! {
    /// The tray's window, for `on_foreground`.
    static TRAY: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    /// How each binding's hotkey (id = its place + 1) stands; empty while
    /// the shortcuts are paused.
    static REGISTERED: RefCell<Vec<Reg>> = const { RefCell::new(Vec::new()) };
    /// What was accepted and is still to do, oldest first; each has a
    /// WM_ASKED on its way.
    static ASKED: RefCell<VecDeque<Asked>> = const { RefCell::new(VecDeque::new()) };
}

/// How many actions may wait for their turn.
const MAX_WAITING: usize = 64;

/// Something another process asked for (`ToTray`), checked. The clipboard,
/// dictation and tasks have queues of their own.
enum Asked {
    /// An action, for the window the search bar was over when it was picked.
    Run(actions::Asked, HWND),
    Calibrate { interactive: bool },
    PauseHotkeys(Option<Recorder>),
    ReloadSettings,
    WindowReady,
    OpenSettings,
}

fn register(hwnd: HWND, ix: usize, h: settings::Hotkey) -> bool {
    unsafe { RegisterHotKey(hwnd, ix as i32 + 1, h.mods | MOD_NOREPEAT, h.vk) != 0 }
}

/// The exe name of the program `h` belongs to; empty without a window.
fn program_of(h: HWND) -> String {
    let mut pid = 0;
    if h.is_null() || unsafe { GetWindowThreadProcessId(h, &mut pid) } == 0 {
        return String::new();
    }
    process_name(pid)
}

/// (Re)registers every binding; a binding's hotkey id is its place in
/// `Settings::bindings` plus one. Those off for the focused program wait
/// until the focus leaves it (`follow_focus`).
///
/// The error is for the user only: it names shortcuts, and the log must not.
pub fn register_hotkeys(hwnd: HWND) -> Result<(), String> {
    unregister_hotkeys(hwnd);
    if PAUSED.get().is_some() {
        return Ok(());
    }
    let s = settings::get();
    let exe = program_of(unsafe { GetForegroundWindow() });
    let (state, taken) = register_all(&s, &exe, |i, h| register(hwnd, i, h));
    log!("{}", standing(&state));
    REGISTERED.set(state);
    if taken.is_empty() { Ok(()) } else { Err(taken) }
}

/// How each binding stands after `register`, with `exe` focused, and what to
/// tell the user about those that another app holds.
fn register_all(s: &settings::Settings, exe: &str, register: impl Fn(usize, settings::Hotkey) -> bool) -> (Vec<Reg>, String) {
    let mut taken = Vec::new();
    let state = s.bindings.iter().enumerate().map(|(i, b)| {
        if settings::is_off(&s.shortcuts_off, exe, &b.item.id) {
            Reg::Off
        } else if register(i, b.hotkey) {
            Reg::On
        } else {
            taken.push(format!("{} ({}) is already used by another app.", settings::describe(b.hotkey), b.item.title));
            Reg::Refused
        }
    });
    (state.collect(), taken.join(" "))
}

/// The same for the log: only how many.
fn standing(state: &[Reg]) -> String {
    let n = |r: Reg| state.iter().filter(|s| **s == r).count();
    format!("shortcuts: {} registered, {} off in this program, {} used by another app", n(Reg::On), n(Reg::Off), n(Reg::Refused))
}

pub fn unregister_hotkeys(hwnd: HWND) {
    for id in 1..=REGISTERED.take().len() {
        unsafe { UnregisterHotKey(hwnd, id as i32) };
    }
}

/// The focused program may have changed: unregisters the shortcuts that are
/// off there, so it gets the keys itself (passing them on with SendInput
/// wouldn't reach an elevated program), and registers the others again.
fn follow_focus(hwnd: HWND) {
    let fg = unsafe { GetForegroundWindow() };
    let s = settings::get();
    if PAUSED.get().is_some() || fg.is_null() || s.shortcuts_off.is_empty() {
        return; // null is in between two windows: the next one comes soon
    }
    let exe = program_of(fg);
    let changes = REGISTERED.with_borrow(|state| bindings::focus_changes(&s.bindings, state, &s.shortcuts_off, &exe));
    for (i, on) in changes {
        let b = &s.bindings[i];
        let was = REGISTERED.with_borrow(|state| state[i]);
        let now = if !on {
            unsafe { UnregisterHotKey(hwnd, i as i32 + 1) };
            Reg::Off
        } else if register(hwnd, i, b.hotkey) {
            Reg::On
        } else {
            Reg::Refused
        };
        REGISTERED.with_borrow_mut(|state| state[i] = now);
        if now != was {
            log!("{exe} focused: shortcut {} is {now:?}", i + 1);
        }
    }
}

/// EVENT_SYSTEM_FOREGROUND, on the tray's thread as it pumps messages.
unsafe extern "system" fn on_foreground(_hook: HANDLE, _event: u32, _hwnd: HWND, _object: i32, _child: i32, _thread: u32, _time: u32) {
    let tray = TRAY.get();
    if !tray.is_null() {
        follow_focus(tray);
    }
}

// windows-sys gates this behind its accessibility feature, and turning a
// feature on rebuilds GPUI.
#[link(name = "user32", kind = "raw-dylib")]
extern "system" {
    pub(crate) fn SetWinEventHook(min: u32, max: u32, module: HMODULE, f: unsafe extern "system" fn(HANDLE, u32, HWND, i32, i32, u32, u32), process: u32, thread: u32, flags: u32) -> HANDLE;
}

/// A shortcut was pressed: run its action, or open its item.
fn on_hotkey(hwnd: HWND, id: i32, lp: LPARAM) {
    let s = settings::get();
    let Some(b) = s.bindings.get((id - 1) as usize) else { return };
    let fg = unsafe { GetForegroundWindow() };
    let exe = program_of(fg);
    if settings::is_off(&s.shortcuts_off, &exe, &b.item.id) {
        // Pressed before we heard of the focus change. Catch up, and hand
        // this press on.
        follow_focus(hwnd);
        if REGISTERED.with_borrow(|state| state.get((id - 1) as usize) == Some(&Reg::Off)) {
            log!("{exe}: passing shortcut {id} through");
            keys::send_hotkey(b.hotkey.mods, b.hotkey.vk);
        }
        return;
    }
    let action = (b.item.source == actions::SOURCE).then(|| actions::by_item_id(&b.item.id));
    if let Some(None) = action {
        log!("shortcut {id}: there's no such action");
        return;
    }
    let action = action.flatten();
    let how = action.map_or(How::Launch, |a| a.how); // any other item is opened
    let mut target = fg;
    if let Some(before) = jobs::waiting_for_user() {
        // The snip is up: any shortcut cancels it. A launch needn't wait for
        // that, only know the window under the snip; the rest run after it.
        if how != How::Launch {
            PENDING_HOTKEY.set((id, lp));
            return;
        }
        jobs::cancel_wait();
        target = before;
    }
    match action {
        Some(a) => run_action(a, &actions::Ctx { hwnd, target, vk: (lp as usize >> 16) as u32 & 0xFFFF }, false, None),
        None => {
            let item = b.item.clone();
            jobs::launch(hwnd, format!("shortcut {id}"), move || spotlight::open(&item));
        }
    }
}

/// `picked`: see `actions::Asked`.
fn run_action(a: &'static actions::Action, ctx: &actions::Ctx, from_search: bool, picked: Option<String>) {
    if !matches!(a.how, How::Exclusive | How::Selection) {
        jobs::run(a, ctx, picked);
        return;
    }
    exclusive(ctx.hwnd, a.id, || {
        if from_search && !restore_target(ctx.target) && a.how == How::Selection {
            ui::notify("Could not return to the original window. Selection left unchanged.", ui::Kind::Error);
            return;
        }
        jobs::run(a, ctx, picked);
    });
}

pub fn restore_target(target: HWND) -> bool {
    spotlight::give_focus_back(target) && in_front(target)
}

pub fn in_front(target: HWND) -> bool {
    !target.is_null() && unsafe { GetForegroundWindow() == target }
}

fn require_target(target: HWND) -> Result<(), String> {
    if in_front(target) { Ok(()) } else { Err("The target window lost focus".into()) }
}

pub fn paste_to(target: HWND) -> Result<(), String> {
    require_target(target)?;
    if keys::paste() { Ok(()) } else { Err("Windows could not send the paste shortcut".into()) }
}

/// Runs a job that uses the clipboard, keyboard or screen, unless another
/// one is running.
fn exclusive(hwnd: HWND, what: &str, job: impl FnOnce()) {
    if BUSY.get() {
        // Say so rather than dropping the press silently.
        log!("{what} ignored: busy");
        ui::notify("Still working\nPrevious action isn't done yet", ui::Kind::Hint);
        return;
    }
    BUSY.set(true);
    job();
    clip::give_back();
    BUSY.set(false);
    dictation::session::job_ended(hwnd);
    run_pending(hwnd);
}

pub fn lang_swap(c: &actions::Ctx) -> Result<(), String> {
    run(c, Mode::Lang)
}

pub fn caps_swap(c: &actions::Ctx) -> Result<(), String> {
    run(c, Mode::Caps)
}

/// After a job: runs the shortcut pressed while it waited for the user.
fn run_pending(hwnd: HWND) {
    clipboard::resume(hwnd);
    let (next, next_lp) = PENDING_HOTKEY.replace((0, 0));
    if next != 0 {
        unsafe { PostMessageW(hwnd, WM_HOTKEY, next as usize, next_lp) };
    }
}

/// Runs `f` on a worker thread and waits for it while servicing messages,
/// so clipboard requests, the tray and the settings window stay responsive.
pub fn background<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    receive(rx).expect("worker thread died")
}

/// Wait for either a one-off job or a reply from the store while servicing the tray.
fn receive<T>(rx: std::sync::mpsc::Receiver<T>) -> Option<T> {
    let mut out = None;
    pump_until(u64::MAX / 4, || match rx.try_recv() {
        Ok(v) => {
            out = Some(v);
            true
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => false,
        Err(_) => true,
    });
    out
}

/// Waits while still servicing messages (WM_RENDERFORMAT arrives as a sent
/// message from the target app and must be answered during waits).
pub fn pump_until(ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    // Quitting is for the main loop, after the job that waits here: put back
    // at the end, or drawer would stay on without a window.
    let mut quit = false;
    let over = loop {
        if done() {
            break true;
        }
        let now = Instant::now();
        if now >= end {
            break false;
        }
        let left = (end - now).as_millis().min(10) as u32;
        unsafe {
            MsgWaitForMultipleObjects(0, std::ptr::null(), 0, left, QS_ALLINPUT);
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                quit |= msg.message == WM_QUIT;
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    };
    if quit {
        unsafe { PostQuitMessage(0) };
    }
    over
}

pub fn pump_for(ms: u64) {
    pump_until(ms, || false);
}

pub fn process_name(pid: u32) -> String {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return format!("pid {pid}");
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 {
            return format!("pid {pid}");
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit('\\').next().unwrap_or(&full).to_string()
    }
}

fn caps_on(target_tid: u32) -> bool {
    unsafe {
        let me = GetCurrentThreadId();
        let attached = AttachThreadInput(me, target_tid, 1) != 0;
        let on = GetKeyState(VK_CAPITAL as i32) & 1 != 0;
        if attached {
            AttachThreadInput(me, target_tid, 0);
        }
        on
    }
}

fn pick_layout(lang: u16) -> Option<layout::Hkl> {
    let remembered = if lang == layout::LANG_HEBREW { LAST_HE.get() } else { LAST_EN.get() };
    let all = layout::installed();
    all.iter()
        .copied()
        .find(|&h| h as isize == remembered && remembered != 0)
        .or_else(|| all.iter().copied().find(|&h| layout::lang(h) == lang))
}

fn wait_for_target(c: &actions::Ctx) -> Result<(), String> {
    if !pump_until(3000, || !keys::any_held(c.vk)) {
        return Err("Release the shortcut keys and try again".into());
    }
    require_target(c.target)
}

// Each transfer restores the clipboard before leaving this function. In
// particular, the model can run for minutes without holding a snapshot.
fn copy_selection(c: &actions::Ctx) -> Result<Option<(String, bool)>, String> {
    copy_selection_timed(c, settings::get().copy_ms)
}

fn copy_selection_timed(c: &actions::Ctx, timeout_ms: u64) -> Result<Option<(String, bool)>, String> {
    require_target(c.target)?;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(c.target, &mut pid) };
    let (saved, before) = clip::begin_copy(c.hwnd, c.target)?;
    let mut expected = before;
    let result = (|| {
        require_target(c.target)?;
        if !keys::copy() {
            return Err("Windows could not send the copy shortcut".to_string());
        }
        if !pump_until(timeout_ms, || clip::seq() != before && clip::has_text()) {
            return Ok(None);
        }
        let copied = clip::seq();
        pump_for(20);
        let (text, line, after) = clip::selection(c.hwnd, pid, copied)?;
        expected = after;
        require_target(c.target)?;
        Ok(Some((text, line)))
    })();
    clip::finish(c.hwnd, saved, Some(expected))?;
    result
}

pub fn paste_text(hwnd: HWND, target: HWND, out: &str, lcid: u32, cfg: &settings::Settings) -> Result<(), String> {
    require_target(target)?;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(target, &mut pid) };
    clip::TARGET_PID.store(pid, Ordering::SeqCst);
    let saved = clip::offer_text(hwnd, target, out, lcid)?;
    let result = send_paste(hwnd, target, cfg);
    clip::finish(hwnd, saved, None)?;
    result
}

fn send_paste(hwnd: HWND, target: HWND, cfg: &settings::Settings) -> Result<(), String> {
    // Clipboard listeners may cache text before Ctrl+V.
    pump_until(cfg.ready_ms, || clip::TARGET_READ.load(Ordering::SeqCst));
    if !clip::still_ours(hwnd) {
        return Err("Clipboard changed before paste".into());
    }
    paste_to(target)?;
    // The paste reads the clipboard asynchronously. While our text is still
    // unrendered, that read is the signal that it's done. If someone already
    // fetched it (a clipboard listener caching it ahead of time), the paste
    // read is invisible and only a fixed wait is left.
    let t = Instant::now();
    if clip::RENDERED.load(Ordering::SeqCst) {
        pump_for(cfg.post_ms);
    } else if pump_until(PASTE_TIMEOUT_MS, || clip::RENDERED.load(Ordering::SeqCst)) {
        log!("paste read the clipboard after {} ms", t.elapsed().as_millis());
    } else {
        return Err("The application did not read the pasted text in time".into());
    }
    Ok(())
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn waiting_keeps_the_quit_message() {
        unsafe { PostQuitMessage(0) };
        assert!(!pump_until(30, || false));
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        assert!(unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0);
        assert_eq!(msg.message, WM_QUIT);
    }

    #[test]
    fn logged_settings_name_nothing() {
        let mut s = settings::Settings::default();
        s.saved_texts.push(saved_texts::SavedText::plain("Secret plans", "hush"));
        let item = spotlight::bias::Saved { source: saved_texts::SOURCE.into(), id: saved_texts::item_id("Secret plans"), title: "Secret plans".into() };
        s.bind(settings::Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: VK_F9 as u32 }, item).unwrap();
        assert!(format!("{s:?}").contains("Secret plans")); // so never logged as it is
        let logged = counts(&s);
        assert!(logged.ends_with("1 saved items") && !logged.contains("Secret") && !logged.contains("hush"), "{logged}");
    }

    #[test]
    fn the_log_says_how_many_shortcuts_not_which() {
        let mut s = settings::Settings::default();
        s.bindings.clear();
        for (i, name) in ["Secret one", "Secret two", "Secret three"].into_iter().enumerate() {
            let item = spotlight::bias::Saved { source: saved_texts::SOURCE.into(), id: saved_texts::item_id(name), title: name.into() };
            s.bind(settings::Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: VK_F9 as u32 + i as u32 }, item).unwrap();
        }
        s.shortcuts_off.push(settings::OffRule { exe: "game.exe".into(), item: saved_texts::item_id("Secret two") });
        let (state, taken) = register_all(&s, "game.exe", |i, _| i != 2);
        assert_eq!(state, [Reg::On, Reg::Off, Reg::Refused]);
        assert!(taken.contains("(Secret three) is already used") && !taken.contains("Secret one"), "{taken}"); // for the user
        assert_eq!(standing(&state), "shortcuts: 1 registered, 1 off in this program, 1 used by another app");
    }

    /// Reads the code: no line logged here is given what holds a name, a path,
    /// a copied text or a key, or an error that may quote one.
    #[test]
    fn nothing_logged_here_names_anything() {
        let source = include_str!("main.rs");
        let logged: Vec<&str> = source.split(concat!("log", "!(")).skip(1).map(|l| &l[..l.find(");").unwrap()]).collect();
        assert!(logged.len() > 15, "{}", logged.len());
        for line in logged {
            // Its errors are about our own files, and Settings sends the user
            // to the log for them.
            if line.starts_with("\"{flag}: ") {
                continue;
            }
            for private in ["title", "{name}", "describe", "hotkey", "item", "{e}", "&e", "taken", "errors", "text}", "text)", "message", "args"] {
                assert!(!line.contains(private), "{private} in log!({line})");
            }
        }
    }

    #[test]
    fn the_shortcuts_wait_for_the_window_that_records() {
        let only = |shown: &'static str| move |title: &str| title == shown;
        for (recorder, its, other) in [(Recorder::Settings, SETTINGS_TITLE, spotlight::TITLE), (Recorder::Search, spotlight::TITLE, SETTINGS_TITLE)] {
            assert!(still_recording(Some(recorder), only(its)));
            assert!(!still_recording(Some(recorder), only(other)));
            assert!(!still_recording(Some(recorder), |_| false));
        }
        assert!(!still_recording(None, |_| true));
    }

    /// Without a window, what's posted goes to this thread, which ends.
    #[test]
    fn requests_are_checked_then_queued_in_order() {
        let here = std::ptr::null_mut();
        let run = |command: &str, picked: Option<&str>| ToTray::Run { command: command.into(), picked: picked.map(String::from) };
        use messages::{ClipboardVerb, Conversion, DictationVerb};
        for refused in [
            run("nope", None),
            run("", Some("zed")),
            ToTray::Clipboard { what: ClipboardVerb::Copy, id: "../x".into() },
            ToTray::Clipboard { what: ClipboardVerb::Clear, id: "1-1".into() },
            ToTray::Clipboard { what: ClipboardVerb::CopySaved, id: "No such item".into() },
            ToTray::Dictation { what: DictationVerb::Again, id: String::new() },
            ToTray::Dictation { what: DictationVerb::Clear, id: "1-1".into() },
            ToTray::Convert(Conversion::Files(vec![])),
            ToTray::Convert(Conversion::Combine(vec!["a.pdf".into()])),
            ToTray::Pattern { id: "youtube-video".into(), text: "calc.exe".into() },
        ] {
            assert!(!accept(here, refused.clone()), "{refused:?}");
        }
        assert!(ASKED.with_borrow(|q| q.is_empty()));

        // As the search bar does it: the new settings, then the shortcuts.
        for m in [ToTray::PauseHotkeys(Some(Recorder::Search)), ToTray::SettingsChanged { expect_capture: None }, ToTray::PauseHotkeys(None)] {
            assert!(accept(here, m));
        }
        assert!(accept(here, ToTray::Calibrate { interactive: true }) && accept(here, ToTray::Calibrate { interactive: false }));
        assert!(accept(here, ToTray::WindowReady) && accept(here, ToTray::OpenSettings));
        let queued = ASKED.take();
        assert!(matches!(
            Vec::from(queued)[..],
            [
                Asked::PauseHotkeys(Some(Recorder::Search)),
                Asked::ReloadSettings,
                Asked::PauseHotkeys(None),
                Asked::Calibrate { interactive: true },
                Asked::Calibrate { interactive: false },
                Asked::WindowReady,
                Asked::OpenSettings,
            ]
        ));

        // With the search it was found with, or without.
        assert!(accept(here, run("zed", Some("ed"))) && accept(here, run("zed", None)));
        let picked = |a: &Asked| match a {
            Asked::Run(a, _) => (a.action.id, a.picked.clone()),
            _ => panic!(),
        };
        assert_eq!(ASKED.with_borrow(|q| q.iter().map(picked).collect::<Vec<_>>()), [("zed", Some("ed".into())), ("zed", None)]);

        // Only so many actions wait, but the shortcuts still come back.
        while ASKED.with_borrow(|q| q.len()) < MAX_WAITING {
            assert!(accept(here, run("ocr", None)));
        }
        assert!(!accept(here, run("ocr", None)));
        assert!(accept(here, ToTray::PauseHotkeys(None)));
    }

    #[test]
    fn capture_is_confirmed_only_by_what_was_loaded() {
        for (loaded, expected, confirmed) in [
            (Some(true), true, true),
            (Some(false), false, true),
            (Some(true), false, false),
            (Some(false), true, false),
            (None, true, false), // the file couldn't be read
            (None, false, false),
        ] {
            assert_eq!(confirms(loaded, expected), confirmed, "{loaded:?} {expected}");
        }
    }

    #[test]
    fn missing_target_stops_before_any_clipboard_or_keyboard_action() {
        let none = std::ptr::null_mut();
        let c = actions::Ctx { hwnd: none, target: none, vk: 0 };
        assert!(!restore_target(none));
        assert!(copy_selection_timed(&c, 0).is_err());
        assert!(paste_to(none).is_err());
        assert!(paste_text(none, none, "marker", 0, &settings::Settings::default()).is_err());
    }
}

fn run(c: &actions::Ctx, mode: Mode) -> Result<(), String> {
    wait_for_target(c)?;
    let t0 = Instant::now();
    let cfg = settings::get();
    let fg = c.target;
    let mut pid = 0;
    let tid = unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    let mut gti: GUITHREADINFO = unsafe { std::mem::zeroed() };
    gti.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
    let focus = if unsafe { GetGUIThreadInfo(tid, &mut gti) } != 0 && !gti.hwndFocus.is_null() {
        gti.hwndFocus
    } else {
        fg
    };
    let app = process_name(pid);

    let src_hkl = unsafe { GetKeyboardLayout(tid) };
    let caps = caps_on(tid);
    let src_lang = layout::lang(src_hkl);
    if src_lang == layout::LANG_HEBREW {
        LAST_HE.set(src_hkl as isize);
    } else if src_lang == layout::LANG_ENGLISH {
        LAST_EN.set(src_hkl as isize);
    }
    // Lang: other language, as if typed with caps off.
    // Caps: same layout, as if typed with caps flipped.
    let (dst_hkl, dst_caps) = match mode {
        Mode::Caps => (src_hkl, !caps),
        Mode::Lang => {
            let dst_lang = if caps || src_lang == layout::LANG_ENGLISH {
                layout::LANG_HEBREW
            } else if src_lang == layout::LANG_HEBREW {
                layout::LANG_ENGLISH
            } else {
                log!("{app}: layout {:08X} is neither English nor Hebrew", src_hkl as usize);
                return Ok(());
            };
            let Some(dst_hkl) = pick_layout(dst_lang) else {
                log!("{app}: no installed layout for language {dst_lang:#x}");
                return Ok(());
            };
            (dst_hkl, false)
        }
    };
    log!("{app}: {mode:?} src {:08X} caps={caps} -> dst {:08X} caps={dst_caps}", src_hkl as usize, dst_hkl as usize);

    let mut got = copy_selection(c)?;
    if got.as_ref().is_none_or(|(text, line)| text.is_empty() || *line) {
        if !keys::select_line(fg) {
            return Err("Could not select the line in the original window".into());
        }
        pump_for(30);
        got = copy_selection(c)?;
    }
    let Some((text, _)) = got.filter(|(t, _)| !t.is_empty()) else {
        return Ok(());
    };

    let src = layout::Layout::load(src_hkl);
    let dst = layout::Layout::load(dst_hkl);
    let out = layout::convert(&text, &src, caps, &dst, dst_caps);
    log!("{app}: converted {} characters", text.chars().count());
    if out != text {
        let lcid = dst_hkl as usize as u32 & 0xFFFF;
        paste_text(c.hwnd, fg, &out, lcid, &cfg)?;
    }
    require_target(fg)?;
    if caps != dst_caps {
        keys::toggle_caps();
    }
    if mode == Mode::Lang && dst_hkl != src_hkl {
        unsafe { PostMessageW(focus, WM_INPUTLANGCHANGEREQUEST, 0, dst_hkl as isize) };
    }
    log!("{app}: done in {} ms", t0.elapsed().as_millis());
    Ok(())
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if dictation::session::on_escape(hwnd, wp as i32) => 0,
        WM_HOTKEY => {
            on_hotkey(hwnd, wp as i32, lp);
            0
        }
        WM_COPYDATA => {
            messages::received(lp).is_some_and(|m| accept(hwnd, m)) as LRESULT
        }
        WM_ASKED => {
            if let Some(asked) = ASKED.with_borrow_mut(|q| q.pop_front()) {
                do_asked(hwnd, asked);
            }
            0
        }
        WM_CLIPBOARD_ASKED => {
            if BUSY.get() {
                return 0;
            }
            let Some(request) = clipboard::next_request() else { return 0 };
            exclusive(hwnd, "clipboard", || {
                let what = request.0;
                let result = clipboard::run(hwnd, request);
                ui::set_busy(None);
                if let Err(e) = result {
                    log!("clipboard: {what:?} failed"); // `e` may name a file
                    ui::notify(&cleanup::redact(&e, &settings::get()), ui::Kind::Error);
                }
            });
            0
        }
        WM_DICTATION => {
            // A text waits while another job runs: `exclusive` asks again after it.
            if dictation::session::on_events(hwnd) && !BUSY.get() {
                exclusive(hwnd, "dictation", || dictation::session::deliver(hwnd));
            }
            0
        }
        WM_TASK => {
            tasks::show_news();
            0
        }
        WM_LAUNCH_FAILED => {
            jobs::show_failures();
            0
        }
        WM_TIMER if wp == TIMER_RECORDING => {
            if !still_recording(PAUSED.get(), |title| messages::is_recording(spotlight::find_titled(title))) {
                KillTimer(hwnd, TIMER_RECORDING);
                if PAUSED.take().is_some() {
                    log!("shortcuts resumed (their window doesn't record any more)");
                    let _ = register_hotkeys(hwnd);
                }
            }
            0
        }
        WM_TIMER if wp == dictation::session::TIMER_HOLD || wp == dictation::session::TIMER_STATUS => {
            dictation::session::on_timer(hwnd, wp);
            0
        }
        WM_TIMER if wp == TIMER_UPDATE => {
            // Restarting would lose what's being said, or cut off a job: this
            // timer runs inside one while it waits (a screen capture, say).
            if !BUSY.get() && !dictation::session::busy() && !tasks::busy() {
                update::check(hwnd);
            }
            0
        }
        WM_TIMER if wp == TIMER_IDLE => {
            let s = settings::get();
            cleanup::idle_check(&s);
            dictation::engine::idle_check(&s);
            0
        }
        WM_RENDERFORMAT => {
            clip::render(wp as u32);
            0
        }
        WM_RENDERALLFORMATS => {
            clip::render_all(hwnd);
            0
        }
        ui::WM_TRAY => {
            ui::on_tray(hwnd, lp);
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            spotlight::close();
            cleanup::stop_server();
            dictation::engine::stop();
            ui::remove_tray(hwnd);
            PostQuitMessage(0);
            0
        }
        _ if msg == TASKBAR_CREATED.get() => {
            ui::add_tray(hwnd); // Explorer restarted
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Another process asks for something: checks it, and does it from our own
/// queue so the sender isn't kept waiting. Whether it will be done.
fn accept(hwnd: HWND, message: ToTray) -> bool {
    ask_self(hwnd, match message {
        ToTray::Clipboard { what, id } => return clipboard::asked(hwnd, what, id),
        ToTray::Dictation { what, id } => return dictation::asked(hwnd, what, id),
        ToTray::Convert(what) => return converting::asked(hwnd, what),
        ToTray::Pattern { id, text } => return patterns::asked(hwnd, &id, &text),
        // Settings waits to hear that this process, which records the copies,
        // follows the switch: so not from the queue.
        ToTray::SettingsChanged { expect_capture: Some(expected) } => {
            return confirms(reload_settings(hwnd).then(|| settings::get().clip_history), expected);
        }
        ToTray::Quit => return unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } != 0,
        ToTray::Run { command, picked } => match actions::asked(&command, picked) {
            Some(asked) => Asked::Run(asked, spotlight::opened_over()),
            None => return false,
        },
        ToTray::Calibrate { interactive } => Asked::Calibrate { interactive },
        ToTray::PauseHotkeys(recorder) => Asked::PauseHotkeys(recorder),
        ToTray::SettingsChanged { expect_capture: None } => Asked::ReloadSettings,
        ToTray::WindowReady => Asked::WindowReady,
        ToTray::OpenSettings => Asked::OpenSettings,
    })
}

/// Whether copies are recorded as `expected`, going by the settings just
/// loaded (None if they couldn't be).
fn confirms(loaded: Option<bool>, expected: bool) -> bool {
    loaded == Some(expected)
}

/// Queues it. False if too many actions wait already: the others are quick,
/// and one of them may be what turns the shortcuts on again.
fn ask_self(hwnd: HWND, asked: Asked) -> bool {
    let is_run = |a: &Asked| matches!(a, Asked::Run(..));
    if is_run(&asked) && ASKED.with_borrow(|q| q.iter().filter(|a| is_run(a)).count() >= MAX_WAITING) {
        return false;
    }
    if unsafe { PostMessageW(hwnd, WM_ASKED, 0, 0) } == 0 {
        return false;
    }
    ASKED.with_borrow_mut(|q| q.push_back(asked));
    true
}

fn do_asked(hwnd: HWND, asked: Asked) {
    match asked {
        Asked::Run(asked, target) => {
            // It's for the window the bar was over. A launch is told which;
            // a job acts on the one in front, so that one goes there first.
            let ctx = actions::Ctx { hwnd, target, vk: VK_RETURN as u32 };
            run_action(asked.action, &ctx, true, asked.picked);
        }
        Asked::Calibrate { interactive } => {
            if !BUSY.get() {
                BUSY.set(true);
                calibrate::run(hwnd, interactive);
                BUSY.set(false);
                dictation::session::job_ended(hwnd);
                run_pending(hwnd);
            }
        }
        Asked::PauseHotkeys(recorder) => pause_hotkeys(hwnd, recorder),
        Asked::ReloadSettings => {
            reload_settings(hwnd);
        }
        Asked::WindowReady => spotlight::ready(),
        Asked::OpenSettings => ui::open_settings(),
    }
}

/// Turns the shortcuts off while `recorder` records one, or on again.
fn pause_hotkeys(hwnd: HWND, recorder: Option<Recorder>) {
    PAUSED.set(recorder);
    log!("shortcuts {}", if recorder.is_some() { "paused for recording" } else { "resumed" });
    unsafe {
        if recorder.is_some() {
            SetTimer(hwnd, TIMER_RECORDING, 500, None);
        } else {
            KillTimer(hwnd, TIMER_RECORDING);
        }
    }
    if let Err(e) = register_hotkeys(hwnd) {
        ui::notify(&e, ui::Kind::Error);
    }
}

/// Whether the window the shortcuts are paused for still records one. The
/// other one may too: that doesn't count.
fn still_recording(paused: Option<Recorder>, records: impl Fn(&str) -> bool) -> bool {
    paused.is_some_and(|recorder| records(match recorder {
        Recorder::Settings => SETTINGS_TITLE,
        Recorder::Search => spotlight::TITLE,
    }))
}

/// The settings, for the log: only how many there are of what has a name, as
/// the names are the user's.
fn counts(s: &settings::Settings) -> String {
    format!("{} shortcuts, {} off in some programs, {} saved items", s.bindings.len(), s.shortcuts_off.len(), s.saved_texts.len())
}

/// Loads drawer.ini again and applies it (shortcuts, tray tooltip).
pub fn reload_settings(hwnd: HWND) -> bool {
    let s = match settings::try_load() {
        Ok(s) => s,
        Err(e) => {
            log!("settings reload failed");
            ui::notify(&e, ui::Kind::Error);
            return false;
        }
    };
    log!("settings reloaded: {}", counts(&s));
    spotlight::prepare_shortcuts(&s.bindings);
    settings::set(s);
    if let Err(e) = register_hotkeys(hwnd) {
        ui::notify(&e, ui::Kind::Error);
    }
    ui::add_tray(hwnd);
    true
}

/// From the command line: asks the Drawer that runs, if one does. Whether
/// there was one.
fn ask_running(message: ToTray) -> bool {
    let answer = to_tray(&message);
    if answer == SendResult::Refused {
        log!("the running Drawer didn't take a request from the command line");
    }
    answer != SendResult::NotRunning
}

fn main() {
    log::init();
    log::catch_panics();
    settings::tell_with(settings_ui::tell);
    let args: Vec<String> = std::env::args().skip(1).collect();

    // The speech engine, the admin-launch helper and its setup: no window, no
    // tray, just the job.
    match args.first().map(String::as_str) {
        Some(dictation::engine::FLAG) => std::process::exit(dictation::engine::child_main(&args[1..])),
        Some(elevate::LAUNCH) => std::process::exit(elevate::helper_main()),
        Some(flag @ (elevate::SETUP | elevate::REMOVE)) => {
            let r = if flag == elevate::SETUP { elevate::setup(args.get(1).map(String::as_str)) } else { elevate::remove() };
            log!("{flag}: {}", r.as_ref().map(|_| "done".to_string()).unwrap_or_else(|e| e.clone()));
            std::process::exit(if r.is_ok() { 0 } else { 1 });
        }
        _ => {}
    }

    if args.iter().any(|a| a == "--spotlight") {
        spotlight::run(spotlight::control::Mode::ALL.into_iter().find(|m| args.iter().any(|a| a == m.flag())));
        return;
    }
    if args.iter().any(|a| a == "--import-copyq") {
        if clipboard::ask(clipboard::Do::ImportCopyq, "").is_err() {
            log!("--import-copyq: Drawer isn't running, or didn't take it");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--quit") {
        ask_running(ToTray::Quit);
        return;
    }
    if args.iter().any(|a| a == "--settings" || a == "--settings-ui") {
        // open the running instance's settings window, or start and open it
        if ask_running(ToTray::OpenSettings) {
            return;
        }
    }
    let calibrate = args.iter().any(|a| a == "--calibrate");
    if calibrate {
        // calibrate against whatever has focus, saving the result (for scripts)
        if ask_running(ToTray::Calibrate { interactive: false }) {
            return;
        }
    }
    if args.iter().any(|a| a == "--dump") {
        for hkl in layout::installed() {
            let l = layout::Layout::load(hkl);
            for (shift, caps, name) in [(false, false, "plain"), (true, false, "shift"), (false, true, "caps"), (true, true, "caps+shift")] {
                log!("{:08X} {name:<10} {}", hkl as usize, l.row(shift, caps));
            }
        }
        return;
    }
    // Started by hand (Start menu, double-click), Drawer opens Settings; the
    // sign-in Run entry passes --background so it starts quietly in the tray.
    let background = args.iter().any(|a| a == "--background");
    let open_settings = args.iter().any(|a| a == "--settings" || a == "--settings-ui") || (!background && !calibrate);
    if args.iter().any(|a| a == update::AFTER_UPDATE) {
        update::wait_for_old(|| !messages::find_tray().is_null());
    }
    if !messages::find_tray().is_null() {
        log!("already running");
        if open_settings {
            ask_running(ToTray::OpenSettings);
        }
        return;
    }

    unsafe {
        use windows_sys::Win32::UI::Controls::{InitCommonControlsEx, ICC_HOTKEY_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX};
        use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE};
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_HOTKEY_CLASS | ICC_STANDARD_CLASSES };
        InitCommonControlsEx(&icc);
        let s = settings::load();
        // Launch threads each have their own COM apartment, but the first one
        // in a process also hosts other threads' old single-threaded objects:
        // make that this thread, which stays and always pumps messages.
        windows_sys::Win32::System::Com::CoInitializeEx(std::ptr::null(), windows_sys::Win32::System::Com::COINIT_APARTMENTTHREADED as u32);
        spotlight::prepare_shortcuts(&s.bindings);
        settings::set(s);

        let inst = GetModuleHandleW(std::ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = inst;
        wc.lpszClassName = messages::TRAY_CLASS;
        RegisterClassW(&wc);
        // A hidden top-level window (not message-only): it owns the clipboard,
        // receives the hotkeys, and anchors the tray menu.
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, messages::TRAY_CLASS, messages::TRAY_CLASS, WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
        let tc = wide("TaskbarCreated");
        TASKBAR_CREATED.set(RegisterWindowMessageW(tc.as_ptr()));
        ui::add_tray(hwnd);
        SetTimer(hwnd, TIMER_IDLE, 60_000, None);
        SetTimer(hwnd, TIMER_UPDATE, update::INTERVAL_MS, None);
        update::remove_old();
        if register_hotkeys(hwnd).is_err() {
            ui::open_settings(); // let the user pick a free shortcut
        }
        TRAY.set(hwnd);
        // For shortcuts that are off in some programs. Out of context (0):
        // called on this thread, from its message loop. Ends with the process.
        if SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, std::ptr::null_mut(), on_foreground, 0, 0, 0).is_null() {
            log!("can't follow the focus; shortcuts go off in a program at their first press");
        }
        spotlight::prewarm();
        clipboard::capture::start();
        dictation::open_store();
        log!("drawer started");
        if args.iter().any(|a| a == update::AFTER_UPDATE) {
            // The old copy quit for this one; say so, or the restart is silent.
            toast::show("Drawer updated", toast::Kind::News);
        } else if background {
            // At sign-in; started by hand, Settings opens instead.
            toast::show("Drawer Available", toast::Kind::News);
        }
        if open_settings {
            ui::open_settings();
        }
        if calibrate {
            ask_self(hwnd, Asked::Calibrate { interactive: false });
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        log!("drawer exiting");
    }
}
