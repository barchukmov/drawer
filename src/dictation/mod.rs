//! Dictation: speech, recorded here and turned into text on this PC, cleaned
//! up, pasted where you were and left on the clipboard.
//!
//! - `mic` records, `wav` is what a recording is;
//! - `engine` turns one into text, in a process of its own;
//! - `session` goes from the shortcut to the pasted text;
//! - `store` is the list of dictations and their recordings;
//! - `ui::history` shows it, with what was copied, and asks the tray ([`ask`])
//!   for anything that changes the list: the tray alone writes.

pub mod engine;
mod mic;
pub use mic::loudness;
pub mod session;
pub mod store;
mod wav;

use crate::actions::Ctx;
use crate::core::delivery::Baseline;
pub use crate::base::messages::DictationVerb as Do;
use crate::base::messages::{changed, to_tray, List, Mode, Request, ToTray};
use crate::collections::{About, Change, Handles, Owned, Refusal};
use session::Picked;
use std::fmt;
use store::{Dictations, Store};
use windows_sys::Win32::Foundation::HWND;

/// Starts the search window's process showing the dictations.
pub const SHOW: &str = "--show-dictation";

/// The list has a thread of its own, as the clipboard history does: the tray
/// never waits for the disk. Only the threads of `session` wait for what it
/// does, not the tray's, nor its own.
static HISTORY: Owned<Dictations> = Owned::new();

/// In the tray, once: the list, with what a crash or a restart cut off. If it
/// can't be opened, what's asked of it later says why.
pub fn open_store() {
    if let Err(why) = HISTORY.open(store::dir(), Dictations, || changed(List::Dictations)) {
        crate::log!("could not open dictation history: {why:?}");
    }
}

/// From the window (or Settings): asks the tray. Only that it's accepted: the
/// list says how it went, and the tray shows what didn't.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    to_tray(&ToTray::Dictation(Request { what, id: id.into() })).or_refused("The dictation history isn't available.")
}

/// What the window asks for, and the user's last copy as they did.
#[derive(Clone, Copy)]
pub struct Asked {
    what: Do,
    since: Baseline,
}

impl fmt::Debug for Asked {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.what.fmt(f)
    }
}

impl Handles for Dictations {
    type Verb = Asked;

    fn about(Asked { what, .. }: Asked) -> About {
        match what {
            Do::Copy | Do::CopyRaw | Do::Again | Do::Keep | Do::Unkeep | Do::Remove => About::Entry,
            Do::Clear => About::All,
        }
    }

    fn run(store: &mut Store, Asked { what, since }: Asked, id: &str) -> Change<()> {
        match what {
            Do::Copy | Do::CopyRaw => {
                let (picked, refresh) = picked(store, id, what == Do::CopyRaw, since);
                Change { refresh, ..picked.map_or_else(Change::refused, |p| Change::none(session::copy(p))) }
            }
            Do::Again => session::start_again(store, id),
            Do::Keep | Do::Unkeep => store.keep(id, what == Do::Keep),
            Do::Remove => store.remove(id),
            Do::Clear => store.clear().told(),
        }
    }
}

/// In the tray: passes on what the window asks for. Any process can ask, so
/// the worker checks it, and the entry is looked up in the list there.
pub fn asked(tray: HWND, request: Request<Do>) -> bool {
    session::listen(tray);
    asked_of(&HISTORY, request)
}

pub(crate) fn asked_of(history: &Owned<Dictations>, Request { what, id }: Request<Do>) -> bool {
    let request = Request { what: Asked { what, since: Baseline::now() }, id };
    history.asked(request, |why| session::say(&why))
}

/// The text to copy, and whether the window is to read the list again. The
/// clipboard history needn't have it only if the list on disk does: if that
/// can't be read now, all there is of the text may be what's in memory here.
fn picked(s: &mut Store, id: &str, raw: bool, since: Baseline) -> (Result<Picked, Refusal>, bool) {
    let read = s.reload();
    let (saved, refresh) = (read.is_ok(), read.unwrap_or(true));
    (text_of(s, id, raw).map(|text| Picked { text, saved, since }), refresh)
}

fn text_of(s: &Store, id: &str, raw: bool) -> Result<String, Refusal> {
    let e = s.get(id).ok_or(Refusal::Missing)?;
    // As the window offers it (`ui::history::said::best`): blank is none.
    let text = if raw || e.text.trim().is_empty() { &e.raw } else { &e.text };
    if text.trim().is_empty() { Err("There's no text to copy.".into()) } else { Ok(text.clone()) }
}

/// The action: starts recording, or stops and turns it into text.
pub fn toggle(c: &Ctx) -> Result<(), crate::base::notices::Problem> {
    session::toggle(c)
}

/// The action: shows the History on the dictations, or hides it if it shows
/// them already.
pub fn toggle_window(_: &Ctx) -> Result<(), String> {
    crate::spotlight::toggle_mode(Mode::Dictation)
}

#[cfg(test)]
mod tests {
    use super::store::{Entry, State};
    use super::*;
    use crate::collections::{Policy as _, Worker};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::mpsc;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn folder(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("drawer-test-dictation-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Temp(dir)
    }

    fn add(s: &mut Store, state: State, keep: Option<usize>) -> String {
        let id = s.new_id();
        wav::write(&store::recording(s.dir(), &id), &[0; 3]).unwrap();
        s.recorded(Entry::new(id.clone(), "Zed".into(), 1, state), keep).outcome.whole().unwrap();
        id
    }

    struct Tray {
        worker: Worker<Dictations>,
        told: mpsc::Receiver<()>,
    }

    impl Tray {
        fn new(t: &Temp) -> Tray {
            let (tell, told) = mpsc::channel();
            let (worker, opened) = Worker::start(t.0.clone(), Dictations, move || tell.send(()).unwrap()).unwrap();
            opened.wait().whole().unwrap();
            Tray { worker, told }
        }

        /// None if it isn't accepted. Else how it went, and whether the window
        /// is to read the list again.
        fn ask(&self, what: Do, id: &str) -> Option<(Result<(), String>, bool)> {
            while self.told.try_recv().is_ok() {}
            let (tx, rx) = mpsc::channel();
            let request = Request { what: Asked { what, since: Baseline::now() }, id: id.into() };
            self.worker.ask(request, move |o| tx.send(o.whole().map_err(|why| Dictations::says(&why))).unwrap()).ok()?;
            let went = rx.recv().unwrap();
            self.worker.read(|_| Ok(())).wait().whole().unwrap(); // it's told by then
            Some((went, self.told.try_recv().is_ok()))
        }
    }

    #[test]
    fn only_known_requests_about_our_ids() {
        let t = folder("requests");
        let tray = Tray::new(&t);
        for what in [Do::Copy, Do::CopyRaw, Do::Again, Do::Keep, Do::Unkeep, Do::Remove] {
            assert_eq!(tray.ask(what, "1766400000000-3"), Some((Err("That dictation is gone.".into()), false)));
            for bad in ["", r"..\..\x", "1 1", &"1".repeat(41)] {
                assert_eq!(tray.ask(what, bad), None, "{what:?} {bad}");
            }
        }
        assert_eq!((tray.ask(Do::Clear, ""), tray.ask(Do::Clear, "1-1")), (Some((Ok(()), false)), None));
        assert!(!asked(std::ptr::null_mut(), Request { what: Do::Clear, id: "1-1".into() }));
    }

    /// The window reads the list again whenever it may show another one, also
    /// if nothing came of what it asked for.
    #[test]
    fn a_refused_request_says_why_and_shows_what_changed() {
        let t = folder("refused");
        let tray = Tray::new(&t);
        let new = |state| tray.worker.change(move |s| Change::none(add(s, state, None))).wait().whole().unwrap();
        let (working, playing, other) = (new(State::Working), new(State::Done), new(State::Done));
        assert_eq!(tray.ask(Do::Again, &working), Some((Err("It's being transcribed already.".into()), false)));
        assert_eq!(tray.ask(Do::Copy, &other), Some((Err("There's no text to copy.".into()), false)));
        assert_eq!(tray.ask(Do::Remove, &working), Some((Err("That dictation is still being worked on.".into()), false)));
        // Done in part: that's shown, and the user hears of the rest.
        use std::os::windows::fs::OpenOptionsExt;
        let held = fs::File::options().read(true).share_mode(1).open(store::recording(&t.0, &playing)).unwrap();
        let (went, shown) = tray.ask(Do::Clear, "").unwrap();
        assert!(went.unwrap_err().starts_with("One wasn't removed") && shown);
        drop(held);
        // Another Drawer took it out.
        Store::open(t.0.clone(), Dictations).unwrap().remove(&playing).outcome.whole().unwrap();
        assert_eq!(tray.ask(Do::Remove, &playing), Some((Err("That dictation is gone.".into()), true)));
        assert_eq!(store::read(&t.0).unwrap().iter().map(|e| &e.id).collect::<Vec<_>>(), [&working]);
        // The list itself is gone.
        fs::remove_file(t.0.join("history.jsonl")).unwrap();
        let (went, shown) = tray.ask(Do::Clear, "").unwrap();
        assert!(went.unwrap_err().contains("make a new one from the recordings") && shown);
        assert!(!t.0.join("history.jsonl").exists());
    }

    #[test]
    fn keep_and_unkeep_say_what_the_user_wants() {
        let t = folder("keep");
        let tray = Tray::new(&t);
        let id = tray.worker.change(|s| Change::none(add(s, State::Done, None))).wait().whole().unwrap();
        // Twice asked is not the other way around, and shows nothing new.
        for (what, kept) in [(Do::Keep, true), (Do::Unkeep, false)] {
            assert_eq!([tray.ask(what, &id), tray.ask(what, &id)], [Some((Ok(()), true)), Some((Ok(()), false))]);
            assert_eq!(store::read(&t.0).unwrap()[0].kept, kept);
        }
        tray.ask(Do::Keep, &id);
        let nothing = |why: &str| Some((Err(format!("Nothing was cleared: everything there is {why}.")), false));
        assert_eq!(tray.ask(Do::Clear, ""), nothing("kept"));
        let working = tray.worker.change(|s| Change::none(add(s, State::Working, None))).wait().whole().unwrap();
        assert_eq!(tray.ask(Do::Clear, ""), nothing("kept or still being worked on"));
        tray.ask(Do::Unkeep, &id);
        assert_eq!(tray.ask(Do::Clear, ""), Some((Ok(()), true))); // that one stays is no problem
        assert_eq!(tray.ask(Do::Clear, ""), nothing("still being worked on"));
        tray.worker.change(move |s| s.update(&working, |e| e.state = State::Done)).wait().whole().unwrap();
        assert_eq!(tray.ask(Do::Clear, ""), Some((Ok(()), true)));
        let id = tray.worker.change(|s| Change::none(add(s, State::Done, None))).wait().whole().unwrap();
        tray.ask(Do::Keep, &id);
        assert_eq!(tray.ask(Do::Remove, &id), Some((Ok(()), true)));
    }

    /// The clipboard history leaves a copy out only if this one has the text on
    /// disk, whatever is in memory.
    #[test]
    fn a_picked_text_is_saved_only_if_the_list_on_disk_has_it() {
        let t = folder("picked");
        let mut s = Store::open(t.0.clone(), Dictations).unwrap();
        let id = add(&mut s, State::Done, None);
        s.update(&id, |e| (e.raw, e.text) = ("um hi".into(), "Hi.".into())).outcome.whole().unwrap();
        let pick = |s: &mut Store, raw| {
            let (picked, refresh) = picked(s, &id, raw, Baseline::now());
            (picked.map(|p| (p.text, p.saved)).map_err(|why| Dictations::says(&why)), refresh)
        };
        assert_eq!(pick(&mut s, false), (Ok(("Hi.".into(), true)), false));
        assert_eq!(pick(&mut s, true), (Ok(("um hi".into(), true)), false));
        let list = t.0.join("history.jsonl");
        let good = fs::read(&list).unwrap();
        fs::write(&list, "{").unwrap();
        assert_eq!(pick(&mut s, false), (Ok(("Hi.".into(), false)), true));
        fs::remove_file(&list).unwrap();
        assert_eq!(pick(&mut s, true), (Ok(("um hi".into(), false)), true));
        // Another Drawer transcribed it again, and then took it out.
        fs::write(&list, String::from_utf8(good).unwrap().replace("Hi.", "Hello.")).unwrap();
        assert_eq!(pick(&mut s, false), (Ok(("Hello.".into(), true)), true));
        fs::write(&list, "").unwrap();
        assert_eq!(pick(&mut s, false), (Err("That dictation is gone.".into()), true));
    }

    /// The window may be up before the list is open.
    #[test]
    fn a_window_that_was_faster_hears_what_a_crash_cut_off() {
        let t = folder("faster");
        let id = {
            let mut s = Store::open(t.0.clone(), Dictations).unwrap();
            add(&mut s, State::Working, None)
        };
        assert_eq!(store::read(&t.0).unwrap()[0].state, State::Working); // it shows
        let tray = Tray::new(&t);
        tray.told.recv().unwrap();
        assert_eq!(store::read(&t.0).unwrap()[0].state, State::Failed(store::INTERRUPTED.into()));
        tray.worker.read(|_| Ok(())).wait().whole().unwrap();
        assert!(tray.told.try_recv().is_err());

        // Not saved: the user hears of it, and the window keeps what it shows.
        use std::os::windows::fs::OpenOptionsExt;
        let held = fs::File::options().read(true).share_mode(1).open(t.0.join("history.jsonl")).unwrap();
        for what in [Do::Remove, Do::Again] {
            let (went, shown) = tray.ask(what, &id).unwrap();
            assert!(went.unwrap_err().starts_with("Could not save the dictations") && !shown, "{what:?}");
        }
        drop(held);
        assert!(store::recording(&t.0, &id).exists() && store::read(&t.0).unwrap().len() == 1);
        assert_eq!(tray.ask(Do::Remove, &id), Some((Ok(()), true)));
    }

    /// As at a start where drawer.ini can't be read: its defaults say 200.
    #[test]
    fn a_limit_that_cannot_be_read_trims_nothing() {
        let t = folder("limit");
        let mut s = Store::open(t.0.clone(), Dictations).unwrap();
        let row = |n| format!("{{\"id\":\"{n}-1\",\"time\":{n},\"app\":\"\",\"ms\":0,\"raw\":\"\",\"text\":\"\",\"state\":\"done\",\"error\":\"\"}}\n");
        fs::write(t.0.join("history.jsonl"), (1..=300).rev().map(row).collect::<String>()).unwrap();
        let ini = t.0.join("drawer.ini");
        let mut left = || {
            add(&mut s, State::Done, crate::settings::load_at(&ini).dictation_limit());
            s.entries().len()
        };
        fs::create_dir(&ini).unwrap();
        assert_eq!(left(), 301);
        fs::remove_dir(&ini).unwrap();
        for (text, n) in [("dictation_keep=1,000", 302), ("dictation_keep=1000", 303), ("dictation_keep=250", 250)] {
            fs::write(&ini, text).unwrap();
            assert_eq!(left(), n, "{text}");
        }
    }
}
