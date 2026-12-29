//! What the tray is asked for: by other processes (`ToTray`), and by its own
//! toasts and menu. It's checked first, and done from the window's own queue, so
//! nobody who asks is kept waiting. What uses the clipboard takes its turn
//! (`core::desk`).

use super::hotkeys;
use crate::base::messages::{Recorder, ToTray, MAX_TOLD, MAX_WAITING};
use crate::base::notices::HeldId;
use crate::core::commands::Ctx;
use crate::core::{desk, held, work};
use crate::core::registry::Registry;
use crate::{actions, calibrate, clip, clipboard, converting, dictation, jobs, log, patterns, settings, spotlight, ui};
use std::cell::RefCell;
use std::collections::VecDeque;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, SetTimer, WM_APP, WM_CLOSE};

/// From the tray itself: does the next thing it was asked for (`ASKED`).
pub const WM_ASKED: u32 = WM_APP + 6;
/// A held result is wanted on the clipboard (`HELD_ASKED`).
pub const WM_HELD: u32 = WM_APP + 12;
/// Looks again whether the clipboard is free for it.
pub const TIMER_HELD: usize = 0x5552;

thread_local! {
    /// What was accepted and is still to do, oldest first; each has a
    /// WM_ASKED on its way.
    static ASKED: RefCell<VecDeque<Asked>> = const { RefCell::new(VecDeque::new()) };
    /// Held results the user asked to copy, and when.
    static HELD_ASKED: RefCell<VecDeque<(HeldId, clip::Baseline)>> = const { RefCell::new(VecDeque::new()) };
}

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
    Tell(String),
}

/// Another process asks for something: checks it, and does it from our own
/// queue so the sender isn't kept waiting. Whether it will be done.
pub fn accept(hwnd: HWND, commands: &Registry, message: ToTray) -> bool {
    ask_self(hwnd, match message {
        ToTray::Clipboard(request) => return clipboard::asked(hwnd, request),
        ToTray::Dictation(request) => return dictation::asked(hwnd, request),
        ToTray::Convert(batch) => return converting::asked(hwnd, batch),
        ToTray::StopConverting(id) => return converting::stop(id),
        ToTray::Pattern { id, text } => return patterns::asked(commands, hwnd, &id, &text),
        // Settings waits to hear that this process, which records the copies,
        // follows the switch: so not from the queue.
        ToTray::SettingsChanged { expect_capture: Some(expected) } => {
            return confirms(reload_settings(hwnd).then(|| settings::get().keeps_copies()), expected);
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
        ToTray::Tell(text) if text.trim().is_empty() || text.len() > MAX_TOLD => return false,
        ToTray::Tell(text) => Asked::Tell(text),
    })
}

/// Whether copies are recorded as `expected`, going by the settings just
/// loaded (None if they couldn't be).
fn confirms(loaded: Option<bool>, expected: bool) -> bool {
    loaded == Some(expected)
}

/// Queues it. False if too many commands or toasts wait already: the others are
/// quick, and one of them may be what turns the shortcuts on again.
fn ask_self(hwnd: HWND, asked: Asked) -> bool {
    let is_run = |a: &Asked| matches!(a, Asked::Run(..) | Asked::Tell(_));
    if is_run(&asked) && ASKED.with_borrow(|q| q.iter().filter(|a| is_run(a)).count() >= MAX_WAITING) {
        return false;
    }
    if unsafe { PostMessageW(hwnd, WM_ASKED, 0, 0) } == 0 {
        return false;
    }
    ASKED.with_borrow_mut(|q| q.push_back(asked));
    true
}

/// WM_ASKED: the next one.
pub fn on_asked(hwnd: HWND) {
    if let Some(asked) = ASKED.with_borrow_mut(|q| q.pop_front()) {
        do_asked(hwnd, asked);
    }
}

/// `--calibrate`, for the tray that starts with it.
pub fn calibrate_once(hwnd: HWND) {
    ask_self(hwnd, Asked::Calibrate { interactive: false });
}

fn do_asked(hwnd: HWND, asked: Asked) {
    match asked {
        Asked::Run(asked, target) => {
            // It's for the window the bar was over. A launch is told which;
            // a job acts on the one in front, so that one goes there first.
            let ctx = Ctx { hwnd, target, vk: VK_RETURN as u32 };
            jobs::run_command(asked.command, &ctx, true, asked.picked);
        }
        Asked::Calibrate { interactive } => {
            desk::take_soon(hwnd, "calibrate", move || calibrate::run(hwnd, interactive));
        }
        Asked::PauseHotkeys(recorder) => hotkeys::pause_hotkeys(hwnd, recorder),
        Asked::ReloadSettings => {
            reload_settings(hwnd);
        }
        Asked::WindowReady => spotlight::ready(),
        Asked::OpenSettings => ui::open_settings(),
        Asked::Tell(text) => {
            ui::notify(text, ui::Kind::Error);
            dictation::session::interrupted(hwnd, desk::busy());
        }
    }
}

/// The settings, for the log: only how many there are of what has a name, as
/// the names are the user's.
fn counts(s: &settings::Settings) -> String {
    format!("{} shortcuts, {} off in some programs", s.bindings.len(), s.shortcuts_off.len())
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
    let dictates = s.is_on(crate::optional::Feature::Dictation);
    settings::set(s);
    if !dictates {
        dictation::session::on_escape(hwnd, desk::busy()); // nothing listens from here on
    }
    if let Err(e) = hotkeys::register_hotkeys(hwnd) {
        ui::notify(&e, ui::Kind::Error);
    }
    ui::add_tray(hwnd);
    true
}

/// WM_CLIPBOARD_ASKED: what the History said of what its list was asked for,
/// and the next of what needs the clipboard. That waits while another has the
/// turn: [`on_turn_over`] asks again after it.
pub fn on_clipboard(hwnd: HWND) {
    if clipboard::show_news() {
        dictation::session::interrupted(hwnd, desk::busy());
    }
    if desk::busy() {
        return;
    }
    let Some(waiting) = clipboard::next_request() else { return };
    desk::take(hwnd, "clipboard", move || {
        let what = waiting.request.what.clone();
        if let Err(e) = clipboard::run(hwnd, waiting) {
            log!("clipboard: {what:?} failed"); // `e` may name a file
            ui::notify(e, ui::Kind::Error);
        }
    });
}

/// WM_TASK, or the timer if that got lost. A recording shows again after it.
pub fn on_task_news(hwnd: HWND) {
    if ui::show_task_news() {
        dictation::session::interrupted(hwnd, desk::busy());
    }
}

/// WM_LAUNCH_FAILED.
pub fn on_launch_failed(hwnd: HWND) {
    if jobs::show_failures() {
        dictation::session::interrupted(hwnd, desk::busy());
    }
}

/// WM_TURN: the next one, and whatever else waited for this one to end.
pub fn on_turn_over(hwnd: HWND) {
    desk::next(hwnd);
    if !desk::busy() {
        clipboard::resume(hwnd);
        dictation::session::turn_over(hwnd);
    }
}

/// WM_WORK.
pub fn on_work(hwnd: HWND) {
    let before = work::count();
    work::on_news();
    dictation::session::work_news(hwnd, desk::busy(), work::count() < before);
}

/// WM_DICTATION. A text waits while another has the turn: [`on_turn_over`] asks
/// again after it.
pub fn on_dictation(hwnd: HWND) {
    if dictation::session::on_events(hwnd, desk::busy()) && !desk::busy() {
        desk::take(hwnd, "dictation", move || dictation::session::deliver(hwnd));
    }
}

/// From a toast's button or the tray's menu: copies a held result, as soon as
/// no job is borrowing the clipboard. A job may be waiting right now, and this
/// be called from inside that.
pub fn copy_held(hwnd: HWND, id: HeldId) {
    HELD_ASKED.with_borrow_mut(|q| q.push_back((id, clip::Baseline::now())));
    unsafe { PostMessageW(hwnd, WM_HELD, 0, 0) };
}

/// WM_HELD, and TIMER_HELD.
pub fn on_held(hwnd: HWND) {
    if clip::borrowed() {
        unsafe { SetTimer(hwnd, TIMER_HELD, 50, None) };
        return;
    }
    let copy = move || {
        while let Some((id, since)) = HELD_ASKED.with_borrow_mut(|q| q.pop_front()) {
            match held::copy(hwnd, id, since) {
                Ok(_) => ui::notify("Copied", ui::Kind::Info),
                Err(e) => ui::notify(e, ui::Kind::Error),
            }
        }
    };
    if desk::busy() {
        copy(); // the user is picking an area: that isn't using the clipboard
    } else if HELD_ASKED.with_borrow(|q| !q.is_empty()) {
        desk::take(hwnd, "copy held", copy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{base, core, platform, register_commands, saved_texts, tasks};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, VK_F9};

    #[test]
    fn logged_settings_name_nothing() {
        let mut s = settings::Settings::default();
        let item = saved_texts::tests::items(&[("Secret plans", "hush")])[0].item_ref();
        s.bind(settings::Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: VK_F9 as u32 }, item).unwrap();
        assert!(format!("{s:?}").contains("Secret plans")); // so never logged as it is
        let logged = counts(&s);
        assert_eq!(logged, format!("{} shortcuts, {} off in some programs", s.bindings.len(), s.shortcuts_off.len()));
    }

    /// Without a window, what's posted goes to this thread, which ends.
    #[test]
    fn requests_are_checked_then_queued_in_order() {
        let here = std::ptr::null_mut();
        let commands = Registry::default();
        register_commands(&commands);
        let accept = |hwnd, message| accept(hwnd, &commands, message);
        let run = |command: &str, picked: Option<&str>| ToTray::Run { command: command.into(), picked: picked.map(String::from) };
        use base::messages::{Batch, ClipboardVerb, Conversion, DictationVerb, Request};
        for refused in [
            run("nope", None),
            run("", Some("zed")),
            run("clipboard:copy", None), // a window's
            run("pattern:youtube-video", None), // and one that needs a text
            ToTray::Clipboard(Request { what: ClipboardVerb::Copy, id: "../x".into() }),
            ToTray::Clipboard(Request { what: ClipboardVerb::Clear, id: "1-1".into() }),
            ToTray::Clipboard(Request { what: ClipboardVerb::CopySaved, id: "No such item".into() }),
            ToTray::Dictation(Request { what: DictationVerb::Again, id: String::new() }),
            ToTray::Dictation(Request { what: DictationVerb::Clear, id: "1-1".into() }),
            ToTray::Convert(Batch { id: 0, folder: None, what: Conversion::Files(vec![]) }),
            ToTray::Convert(Batch { id: 0, folder: None, what: Conversion::Combine(vec!["a.pdf".into()]) }),
            ToTray::Pattern { id: "pattern:youtube-video".into(), text: "calc.exe".into() },
            ToTray::Tell(" \n".into()),
            ToTray::Tell("x".repeat(MAX_TOLD + 1)),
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
        assert!(accept(here, ToTray::tell("Not saved\nWhy")));
        let queued = ASKED.take();
        assert!(matches!(
            &Vec::from(queued)[..],
            [
                Asked::PauseHotkeys(Some(Recorder::Search)),
                Asked::ReloadSettings,
                Asked::PauseHotkeys(None),
                Asked::Calibrate { interactive: true },
                Asked::Calibrate { interactive: false },
                Asked::WindowReady,
                Asked::OpenSettings,
                Asked::Tell(said),
            ] if said == "Not saved\nWhy"
        ));

        // With the search it was found with, or without.
        assert!(accept(here, run("action:7zip", Some("ed"))) && accept(here, run("action:7zip", None)));
        let picked = |a: &Asked| match a {
            Asked::Run(a, _) => (a.command.meta.id.clone(), a.picked.clone()),
            _ => panic!(),
        };
        assert_eq!(ASKED.with_borrow(|q| q.iter().map(picked).collect::<Vec<_>>()), [("action:7zip".into(), Some("ed".into())), ("action:7zip".to_string(), None)]);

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

    /// Nothing else would say that the microphone is still on.
    #[test]
    fn a_recording_shows_again_after_other_news() {
        use crate::dictation::session;
        use crate::toast::{self, Kind};
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let class = platform::wide("STATIC");
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!hwnd.is_null());
        let says_something = move || {
            // Another test's thread may take it first.
            while toast::kind() != Some(Kind::Info) {
                clipboard::tell(hwnd, "Copied".into(), Kind::Info);
                on_clipboard(hwnd);
            }
        };
        let status_timer = move || {
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            while !(msg.message == WM_TIMER && msg.wParam == session::TIMER_STATUS) {
                assert!(unsafe { GetMessageW(&mut msg, hwnd, 0, 0) } > 0);
            }
            session::on_timer(hwnd, session::TIMER_STATUS, desk::busy());
        };
        ui::shows();
        session::pretend_to_listen();
        assert_eq!(toast::kind(), Some(Kind::Listening));
        says_something();
        status_timer();
        assert_eq!(toast::kind(), Some(Kind::Listening));

        // So it does after what a closed window had to say.
        do_asked(hwnd, Asked::Tell("Not saved".into()));
        assert_eq!(toast::kind(), Some(Kind::Error));
        status_timer();
        assert_eq!(toast::kind(), Some(Kind::Listening));

        // And after a task's end: another test's thread may take that first.
        let mut n = 0;
        while toast::kind() != Some(Kind::Info) {
            n += 1;
            let done = || Ok(tasks::Finished { text: "Downloaded".into(), button: None });
            tasks::start(std::ptr::null_mut(), format!("while listening {n}"), "Testing", "Testing", move |_| done());
            while toast::kind() == Some(Kind::Task) || tasks::has_news() {
                on_task_news(hwnd);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        status_timer();
        assert_eq!(toast::kind(), Some(Kind::Listening));

        // While a turn has the toast, it's its end that brings it back.
        desk::take(hwnd, "test", move || {
            says_something();
            status_timer();
            assert_eq!(toast::kind(), Some(Kind::Info));
        });
        on_turn_over(hwnd);
        status_timer();
        assert_eq!(toast::kind(), Some(Kind::Listening));
        unsafe { DestroyWindow(hwnd) };
    }

    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// What only changes a list is done while another job runs, also with a
    /// copy asked for before it: that one, and a dictation, wait for the job.
    #[test]
    fn changes_to_a_list_wait_for_no_job() {
        use crate::base::messages::{ClipboardVerb as C, DictationVerb as D, Request};
        use crate::collections::Owned;
        use dictation::store::{Dictations, Entry, State};
        use clipboard::store::{Copied, Copies};
        use platform::fake::{self, OTHER, TRAY};

        let here: HWND = std::ptr::null_mut();
        let t = Temp(std::env::temp_dir().join(format!("drawer-test-slot-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&t.0);
        let (copies_dir, said_dir) = (t.0.join("clipboard"), t.0.join("dictation"));

        let copies = Owned::new();
        copies.open(copies_dir.clone(), Copies, || {}).unwrap().wait().whole().unwrap();
        for text in ["one", "two", "three"] {
            let new = Copied::Text { text: text.into(), html: None, rtf: None };
            copies.worker().unwrap().change(move |s| s.copied(new, "Zed".into(), None)).wait().whole().unwrap();
        }
        let said = Owned::new();
        said.open(said_dir.clone(), Dictations, || {}).unwrap().wait().whole().unwrap();
        for text in ["first", "second"] {
            said.worker().unwrap().change(move |s| {
                let mut new = Entry::new(s.new_id(), "Zed".into(), 1, State::Done);
                new.raw = text.into();
                s.recorded(new, None)
            }).wait().whole().unwrap();
        }
        // Newest first, whether it's kept. Everything asked for so far is done.
        let listed = || {
            copies.worker().unwrap().read(|_| Ok(())).wait().whole().unwrap();
            clipboard::store::read(&copies_dir).unwrap().into_iter().map(|e| (e.id, e.pinned)).collect::<Vec<_>>()
        };
        let dictated = || {
            said.worker().unwrap().read(|_| Ok(())).wait().whole().unwrap();
            dictation::store::read(&said_dir).unwrap().into_iter().map(|e| e.id).collect::<Vec<_>>()
        };
        let copy = |what, id: &str| assert!(clipboard::asked_of(&copies, here, Request { what, id: id.into() }));
        let say = |what, id: &str| assert!(dictation::asked_of(&said, Request { what, id: id.into() }));

        let ids: Vec<_> = listed().into_iter().map(|e| e.0).collect();
        let spoken = dictated();
        fake::copies(OTHER, "mine");
        desk::tests::during_a_turn(|| {
            copy(C::Copy, &ids[0]);
            copy(C::Remove, &ids[1]);
            assert_eq!(listed(), [(ids[0].clone(), false), (ids[2].clone(), false)]);
            copy(C::Pin, &ids[2]);
            assert_eq!(listed(), [(ids[0].clone(), false), (ids[2].clone(), true)]);
            copy(C::Clear, "");
            assert_eq!(listed(), [(ids[2].clone(), true)]);

            say(D::Copy, &spoken[0]);
            say(D::Remove, &spoken[1]);
            assert_eq!(dictated(), [spoken[0].clone()]);
            say(D::Clear, "");
            assert!(dictated().is_empty());

            // The clipboard is the job's until it's done.
            on_clipboard(here);
            on_dictation(here);
            assert!(dictation::session::busy());
            assert_eq!(fake::text().as_deref(), Some("mine"));
        });
        // Then it's their turn.
        let waiting = clipboard::next_request().unwrap();
        assert_eq!((waiting.request.what, waiting.request.id), (C::Copy, ids[0].clone()));
        assert!(clipboard::next_request().is_none());
        desk::take(here, "dictation", || dictation::session::deliver(TRAY));
        assert_eq!(fake::text().as_deref(), Some("second"));
        assert!(!dictation::session::busy());
    }
}
