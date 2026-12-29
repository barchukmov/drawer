//! The shortcuts: registered with Windows, let go where they're off or while a
//! window records one, and run when pressed.

use crate::base::messages::{self, Recorder};
use crate::bindings::{self, Reg};
use crate::core::commands::{Ctx, How};
use crate::core::desk;
use crate::core::registry::{self, Registry};
use crate::platform::window::{on_foreground_change, program_of};
use crate::{jobs, keys, log, settings, settings_ui, spotlight, ui};
use std::cell::{Cell, RefCell};
use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, KillTimer, SetTimer};

/// Recover global shortcuts if the recording window disappears.
pub const TIMER_RECORDING: usize = 0x5551;

thread_local! {
    /// The tray's window, for `on_foreground`.
    static TRAY: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    /// Shortcuts are off while this window records one: until it says it's
    /// done, or is seen not to (`messages::is_recording`).
    static PAUSED: Cell<Option<Recorder>> = const { Cell::new(None) };
    /// How each binding's hotkey (id = its place + 1) stands; empty while
    /// the shortcuts are paused.
    static REGISTERED: RefCell<Vec<Reg>> = const { RefCell::new(Vec::new()) };
}

fn register(hwnd: HWND, ix: usize, h: settings::Hotkey) -> bool {
    unsafe { RegisterHotKey(hwnd, ix as i32 + 1, h.mods | MOD_NOREPEAT, h.vk) != 0 }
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

fn unregister_hotkeys(hwnd: HWND) {
    for id in 1..=REGISTERED.take().len() {
        unsafe { UnregisterHotKey(hwnd, id as i32) };
    }
}

/// As the tray begins to quit: other programs get the keys.
pub fn quit(hwnd: HWND) {
    TRAY.set(std::ptr::null_mut()); // or a change of focus brings them back
    unregister_hotkeys(hwnd);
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

/// Follows the focus from here on, for the shortcuts that are off in some
/// programs: on this thread, from its message loop.
pub fn watch_focus(hwnd: HWND) {
    TRAY.set(hwnd);
    if !on_foreground_change(on_foreground) {
        log!("can't follow the focus; shortcuts go off in a program at their first press");
    }
}

/// A shortcut was pressed: run its action, or open its item.
pub fn on_hotkey(hwnd: HWND, id: i32, lp: LPARAM) {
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
    // By its id: what else is opened may name a file.
    log!("shortcut {id} pressed ({})", command.as_ref().map_or("an item", |c| c.meta.id.as_str()));
    let ctx = |target| Ctx { hwnd, target, vk: (lp as usize >> 16) as u32 & 0xFFFF };
    let mut target = fg;
    if let Some(before) = desk::waiting_for_user() {
        // The snip is up: any shortcut cancels it. A launch needn't wait for
        // that, only know the window under the snip; the rest run after it.
        desk::cancel_wait();
        target = before;
        if let Some(c) = command.as_ref().filter(|c| c.how != How::Launch) {
            let (c, ctx) = (c.clone(), ctx(before));
            return desk::take(hwnd, "after the snip", move || jobs::run_command(c, &ctx, false, None));
        }
    }
    match command {
        Some(c) => jobs::run_command(c, &ctx(target), false, None),
        None => {
            let item = b.item.clone();
            jobs::launch(hwnd, format!("shortcut {id}"), move || spotlight::open(&item));
        }
    }
}

/// Turns the shortcuts off while `recorder` records one, or on again.
pub fn pause_hotkeys(hwnd: HWND, recorder: Option<Recorder>) {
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
        Recorder::Settings => settings_ui::TITLE,
        Recorder::Search => spotlight::TITLE,
    }))
}

/// TIMER_RECORDING: the window that records may have gone without a word.
pub fn on_recording_timer(hwnd: HWND) {
    if !still_recording(PAUSED.get(), |title| messages::is_recording(spotlight::find_titled(title))) {
        unsafe { KillTimer(hwnd, TIMER_RECORDING) };
        if PAUSED.take().is_some() {
            log!("shortcuts resumed (their window doesn't record any more)");
            let _ = register_hotkeys(hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core, register_commands, saved_texts};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, VK_F9};

    #[test]
    fn a_shortcut_to_a_missing_command_leaves_its_keys_to_others() {
        let r = Registry::default();
        register_commands(&r);
        let key = |vk: u8, source: &str, id: &str| bindings::Binding { hotkey: settings::Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: vk.into() }, item: core::refs::ItemRef { source: source.into(), id: id.into(), title: "Secret one".into() } };
        let gone = key(b'G', "actions", "action:gone");
        let bindings = vec![key(b'Z', "actions", "action:7zip"), gone.clone(), key(b'Y', "everything", r"C:\gone.txt")];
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
        let mut command = r.find("action:7zip").unwrap();
        command.meta = std::sync::Arc::new(core::commands::Meta { id: "action:gone".into(), ..(*command.meta).clone() });
        r.register(command).unwrap();
        assert_eq!(register_all(&s, &r, "notepad.exe", register).0, [Reg::On; 3]);
        assert_eq!(asked.take(), [0, 1, 2]);
    }

    #[test]
    fn the_log_says_how_many_shortcuts_not_which() {
        let mut s = settings::Settings::default();
        s.bindings.clear();
        let items = saved_texts::tests::items(&["Secret one", "Secret two", "Secret three"].map(|name| (name, "x")));
        for (i, item) in items.iter().enumerate() {
            s.bind(settings::Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: VK_F9 as u32 + i as u32 }, item.item_ref()).unwrap();
        }
        s.shortcuts_off.push(settings::OffRule { exe: "game.exe".into(), item: items[1].id.to_ref() });
        let (state, taken) = register_all(&s, &Registry::default(), "game.exe", |i, _| i != 2);
        assert_eq!(state, [Reg::On, Reg::Off, Reg::Refused]);
        assert!(taken.contains("(Secret three) is already used") && !taken.contains("Secret one"), "{taken}"); // for the user
        assert_eq!(standing(&state), "shortcuts: 1 registered, 1 off in this program, 1 used by another app, 0 for something missing");
    }

    #[test]
    fn the_shortcuts_wait_for_the_window_that_records() {
        let only = |shown: &'static str| move |title: &str| title == shown;
        for (recorder, its, other) in [(Recorder::Settings, settings_ui::TITLE, spotlight::TITLE), (Recorder::Search, spotlight::TITLE, settings_ui::TITLE)] {
            assert!(still_recording(Some(recorder), only(its)));
            assert!(!still_recording(Some(recorder), only(other)));
            assert!(!still_recording(Some(recorder), |_| false));
        }
        assert!(!still_recording(None, |_| true));
    }
}
