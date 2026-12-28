#![windows_subsystem = "windows"]

mod actions;
mod base;
mod bindings;
mod calibrate;
mod cleanup;
mod clip;
mod clipboard;
mod collections;
#[cfg(test)]
mod command_tests;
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
use base::messages::{self, to_tray, Recorder, SendResult, ToTray};
use base::notices::HeldId;
use bindings::Reg;
use core::commands::{Ctx, Global, How};
use core::held;
use core::registry::{self, Registry};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// Callers know these by the crate's root, where they used to be. New code names
// their own modules.
pub use crate::layout::{caps_swap, lang_swap};
pub use crate::platform::wait::{background, pump_for, pump_until, receive};
pub use crate::platform::window::{in_front, process_name};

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
/// A held result is wanted on the clipboard (`HELD_ASKED`).
const WM_HELD: u32 = WM_APP + 12;
/// Looks again whether the clipboard is free for it.
const TIMER_HELD: usize = 0x5552;
/// Recover global shortcuts if the recording window disappears.
const TIMER_RECORDING: usize = 0x5551;

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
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
    /// Held results the user asked to copy, and when.
    static HELD_ASKED: RefCell<VecDeque<(HeldId, clip::Baseline)>> = const { RefCell::new(VecDeque::new()) };
}

/// How many commands may wait for their turn.
const MAX_WAITING: usize = 64;

/// Something another process asked for (`ToTray`), checked. The clipboard,
/// dictation and tasks have queues of their own.
enum Asked {
    /// A global command, for the window the search bar was over when it was picked.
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
/// until the focus leaves it (`follow_focus`). A missing command's is left to
/// other programs.
///
/// The error is for the user only: it names shortcuts, and the log must not.
pub fn register_hotkeys(hwnd: HWND) -> Result<(), String> {
    unregister_hotkeys(hwnd);
    if PAUSED.get().is_some() {
        return Ok(());
    }
    let s = settings::get();
    let exe = program_of(unsafe { GetForegroundWindow() });
    let (state, taken) = register_all(&s, registry::shared(), &exe, |i, h| register(hwnd, i, h));
    log!("{}", standing(&state));
    REGISTERED.set(state);
    if taken.is_empty() { Ok(()) } else { Err(taken) }
}

/// How each binding stands after `register`, with `exe` focused, and what to
/// tell the user about those that another app holds.
fn register_all(s: &settings::Settings, commands: &Registry, exe: &str, register: impl Fn(usize, settings::Hotkey) -> bool) -> (Vec<Reg>, String) {
    let mut taken = Vec::new();
    let state = s.bindings.iter().enumerate().map(|(i, b)| {
        if commands.is_missing(&b.item) {
            Reg::Missing
        } else if settings::is_off(&s.shortcuts_off, exe, &b.item.id) {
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
    format!("shortcuts: {} registered, {} off in this program, {} used by another app, {} for something missing", n(Reg::On), n(Reg::Off), n(Reg::Refused), n(Reg::Missing))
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
    let command = match registry::shared().bound(&b.item) {
        Ok(command) => command,
        Err(missing) => {
            // Pressed just before its keys were let go.
            log!("shortcut {id}: its command is missing");
            ui::notify(missing, ui::Kind::Error);
            return;
        }
    };
    let how = command.as_ref().map_or(How::Launch, |c| c.how); // anything else is opened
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
    match command {
        Some(c) => run_command(c, &Ctx { hwnd, target, vk: (lp as usize >> 16) as u32 & 0xFFFF }, false, None),
        None => {
            let item = b.item.clone();
            jobs::launch(hwnd, format!("shortcut {id}"), move || spotlight::open(&item));
        }
    }
}

/// `picked`: see `actions::Asked`.
fn run_command(c: Global, ctx: &Ctx, from_search: bool, picked: Option<String>) {
    if !matches!(c.how, How::Exclusive | How::Selection) {
        jobs::run(c, ctx, picked);
        return;
    }
    exclusive(ctx.hwnd, &c.meta.id.clone(), || {
        if from_search && !restore_target(ctx.target) && c.how == How::Selection {
            ui::notify("Could not return to the original window. Selection left unchanged.", ui::Kind::Error);
            return;
        }
        jobs::run(c, ctx, picked);
    });
}

pub fn restore_target(target: HWND) -> bool {
    spotlight::give_focus_back(target) && in_front(target)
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

/// From a toast's button or the tray's menu: copies a held result, as soon as
/// no job is borrowing the clipboard. A job may be waiting right now, and this
/// be called from inside that.
pub fn copy_held(hwnd: HWND, id: HeldId) {
    HELD_ASKED.with_borrow_mut(|q| q.push_back((id, clip::Baseline::now())));
    unsafe { PostMessageW(hwnd, WM_HELD, 0, 0) };
}

fn on_held(hwnd: HWND) {
    if clip::borrowed() {
        unsafe { SetTimer(hwnd, TIMER_HELD, 50, None) };
        return;
    }
    let copy = || {
        while let Some((id, since)) = HELD_ASKED.with_borrow_mut(|q| q.pop_front()) {
            match held::copy(hwnd, id, since) {
                Ok(what) => ui::notify(format!("Copied\n{what}"), ui::Kind::Info),
                Err(e) => ui::notify(e, ui::Kind::Error),
            }
        }
    };
    if BUSY.get() {
        copy(); // a job that takes long, but isn't using the clipboard
    } else if HELD_ASKED.with_borrow(|q| !q.is_empty()) {
        exclusive(hwnd, "copy held", copy);
    }
}

/// After a job: runs the shortcut pressed while it waited for the user.
fn run_pending(hwnd: HWND) {
    clipboard::resume(hwnd);
    let (next, next_lp) = PENDING_HOTKEY.replace((0, 0));
    if next != 0 {
        unsafe { PostMessageW(hwnd, WM_HOTKEY, next as usize, next_lp) };
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn a_shortcut_to_a_missing_command_leaves_its_keys_to_others() {
        let r = Registry::default();
        register_commands(&r);
        let key = |vk: u8, source: &str, id: &str| bindings::Binding { hotkey: settings::Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: vk.into() }, item: core::refs::ItemRef { source: source.into(), id: id.into(), title: "Secret one".into() } };
        let gone = key(b'G', "actions", "action:gone");
        let bindings = vec![key(b'Z', "actions", "action:zed"), gone.clone(), key(b'Y', "everything", r"C:\gone.txt")];
        let mut s = settings::Settings { bindings, ..settings::Settings::default() };
        s.shortcuts_off = vec![settings::OffRule { exe: "game.exe".into(), item: "action:gone".into() }];
        let asked = RefCell::new(Vec::new());
        let register = |i: usize, _| {
            asked.borrow_mut().push(i);
            true
        };
        let (state, taken) = register_all(&s, &r, "game.exe", register);
        assert_eq!((&state[..], taken.as_str(), asked.take()), (&[Reg::On, Reg::Missing, Reg::On][..], "", vec![0, 2]));
        assert!(bindings::focus_changes(&s.bindings, &state, &s.shortcuts_off, "notepad.exe").is_empty());
        assert!(standing(&state).ends_with("1 for something missing"));

        // Once it's there, it's on as any other.
        let mut command = r.find("action:zed").unwrap();
        command.meta = std::sync::Arc::new(core::commands::Meta { id: "action:gone".into(), ..(*command.meta).clone() });
        r.register(command).unwrap();
        assert_eq!(register_all(&s, &r, "notepad.exe", register).0, [Reg::On; 3]);
        assert_eq!(asked.take(), [0, 1, 2]);
    }

    #[test]
    fn logged_settings_name_nothing() {
        let mut s = settings::Settings::default();
        s.saved_texts.push(saved_texts::SavedText::plain("Secret plans", "hush"));
        let item = core::refs::ItemRef { source: saved_texts::SOURCE.into(), id: saved_texts::item_id("Secret plans"), title: "Secret plans".into() };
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
            let item = core::refs::ItemRef { source: saved_texts::SOURCE.into(), id: saved_texts::item_id(name), title: name.into() };
            s.bind(settings::Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: VK_F9 as u32 + i as u32 }, item).unwrap();
        }
        s.shortcuts_off.push(settings::OffRule { exe: "game.exe".into(), item: saved_texts::item_id("Secret two") });
        let (state, taken) = register_all(&s, &Registry::default(), "game.exe", |i, _| i != 2);
        assert_eq!(state, [Reg::On, Reg::Off, Reg::Refused]);
        assert!(taken.contains("(Secret three) is already used") && !taken.contains("Secret one"), "{taken}"); // for the user
        assert_eq!(standing(&state), "shortcuts: 1 registered, 1 off in this program, 1 used by another app, 0 for something missing");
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
        let commands = Registry::default();
        register_commands(&commands);
        let accept = |hwnd, message| accept(hwnd, &commands, message);
        let run = |command: &str, picked: Option<&str>| ToTray::Run { command: command.into(), picked: picked.map(String::from) };
        use messages::{ClipboardVerb, Conversion, DictationVerb};
        for refused in [
            run("nope", None),
            run("", Some("zed")),
            run("clipboard:copy", None), // a window's
            run("pattern:youtube-video", None), // and one that needs a text
            ToTray::Clipboard { what: ClipboardVerb::Copy, id: "../x".into() },
            ToTray::Clipboard { what: ClipboardVerb::Clear, id: "1-1".into() },
            ToTray::Clipboard { what: ClipboardVerb::CopySaved, id: "No such item".into() },
            ToTray::Dictation { what: DictationVerb::Again, id: String::new() },
            ToTray::Dictation { what: DictationVerb::Clear, id: "1-1".into() },
            ToTray::Convert(Conversion::Files(vec![])),
            ToTray::Convert(Conversion::Combine(vec!["a.pdf".into()])),
            ToTray::Pattern { id: "pattern:youtube-video".into(), text: "calc.exe".into() },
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
        assert!(accept(here, run("action:zed", Some("ed"))) && accept(here, run("action:zed", None)));
        let picked = |a: &Asked| match a {
            Asked::Run(a, _) => (a.command.meta.id.clone(), a.picked.clone()),
            _ => panic!(),
        };
        assert_eq!(ASKED.with_borrow(|q| q.iter().map(picked).collect::<Vec<_>>()), [("action:zed".into(), Some("ed".into())), ("action:zed".to_string(), None)]);

        // Only so many actions wait, but the shortcuts still come back.
        while ASKED.with_borrow(|q| q.len()) < MAX_WAITING {
            assert!(accept(here, run("action:ocr", None)));
        }
        assert!(!accept(here, run("action:ocr", None)));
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

    /// What's on the clipboard then is a job's, and the user's comes back.
    #[test]
    fn a_held_result_waits_while_the_clipboard_is_borrowed() {
        use platform::fake::{self, EDITOR, OTHER, TRAY};
        fake::copies(OTHER, "mine");
        let id = held::hold("Test", vec![(clip::CF_UNICODETEXT, clip::utf16("result"))], clip::Record::History);
        let loan = clip::begin_copy(TRAY, EDITOR).unwrap();
        copy_held(std::ptr::null_mut(), id);
        on_held(std::ptr::null_mut());
        assert_eq!((fake::text(), HELD_ASKED.with_borrow(|q| q.len())), (None, 1));
        assert_eq!(clip::finish(TRAY, loan), Ok(clip::Written::Yes));
        assert_eq!((fake::text().as_deref(), held::any()), (Some("mine"), true));
        // Something picked since the click isn't replaced.
        let entry = vec![(clip::CF_UNICODETEXT, clip::utf16("entry"))];
        core::delivery::copy(TRAY, "Test", entry, true, clip::Baseline::now(), clip::Record::Kept);
        let (id, clicked) = HELD_ASKED.take()[0];
        assert!(held::copy(TRAY, id, clicked).is_err());
        assert_eq!((fake::text().as_deref(), held::any()), (Some("entry"), true));
    }

    #[test]
    fn missing_target_stops_before_any_clipboard_or_keyboard_action() {
        let none = std::ptr::null_mut();
        assert!(!restore_target(none));
        assert!(core::delivery::paste_only(none, none, "marker", 0, &settings::Settings::default()).is_err());
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if dictation::session::on_escape(hwnd, wp as i32) => 0,
        WM_HOTKEY => {
            on_hotkey(hwnd, wp as i32, lp);
            0
        }
        WM_COPYDATA => {
            messages::received(lp).is_some_and(|m| accept(hwnd, registry::shared(), m)) as LRESULT
        }
        WM_ASKED => {
            if let Some(asked) = ASKED.with_borrow_mut(|q| q.pop_front()) {
                do_asked(hwnd, asked);
            }
            0
        }
        WM_CLIPBOARD_ASKED => {
            clipboard::show_problems();
            if BUSY.get() {
                return 0;
            }
            let Some(request) = clipboard::next_request() else { return 0 };
            exclusive(hwnd, "clipboard", || {
                let what = request.what.clone();
                let result = clipboard::run(hwnd, request);
                ui::set_busy(None);
                if let Err(e) = result {
                    log!("clipboard: {what:?} failed"); // `e` may name a file
                    ui::notify(e, ui::Kind::Error);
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
        WM_HELD => {
            on_held(hwnd);
            0
        }
        WM_TIMER if wp == TIMER_HELD => {
            KillTimer(hwnd, TIMER_HELD);
            on_held(hwnd);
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
            // So would a result nobody has copied yet.
            if !BUSY.get() && !dictation::session::busy() && !tasks::busy() && !held::any() {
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
fn accept(hwnd: HWND, commands: &Registry, message: ToTray) -> bool {
    ask_self(hwnd, match message {
        ToTray::Clipboard { what, id } => return clipboard::asked(hwnd, what, id),
        ToTray::Dictation { what, id } => return dictation::asked(hwnd, what, id),
        ToTray::Convert(what) => return converting::asked(hwnd, what),
        ToTray::Pattern { id, text } => return patterns::asked(commands, hwnd, &id, &text),
        // Settings waits to hear that this process, which records the copies,
        // follows the switch: so not from the queue.
        ToTray::SettingsChanged { expect_capture: Some(expected) } => {
            return confirms(reload_settings(hwnd).then(|| settings::get().clip_history), expected);
        }
        ToTray::Quit => return unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } != 0,
        ToTray::Run { command, picked } => match actions::asked(commands, &command, picked) {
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

/// Queues it. False if too many commands wait already: the others are quick,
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
            let ctx = Ctx { hwnd, target, vk: VK_RETURN as u32 };
            run_command(asked.command, &ctx, true, asked.picked);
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

/// Loads drawer.ini again and applies it (shortcuts, tray tooltip). Also what
/// gives a command registered since then its shortcut.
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

/// Every command there is; each owner registers its own. Tests fill a list of
/// their own with this.
pub(crate) fn register_commands(to: &Registry) {
    actions::register(to);
    patterns::register(to);
    spotlight::keys::register(to);
}

fn main() {
    log::init();
    log::catch_panics();
    settings::tell_with(settings_ui::tell);
    // In every process, before any reads the settings: they hold the shortcuts,
    // and go by the commands there are.
    register_commands(registry::shared());
    settings::commands_from(registry::shared());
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

    // Before anything reads the settings, or can write a file.
    let moved = saved_texts::migration::at_startup(|dir| platform::process::wait_until_alone(dir, std::time::Duration::from_secs(10), spotlight::close));
    if matches!(moved, saved_texts::migration::Outcome::Elsewhere) {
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
        if let Some((text, kind)) = moved.notice() {
            ui::notify(text, kind);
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
