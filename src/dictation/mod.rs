//! Dictation: speech, recorded here and turned into text on this PC, cleaned
//! up, pasted where you were and left on the clipboard.
//!
//! - `mic` records, `wav` is what a recording is;
//! - `engine` turns one into text, in a process of its own;
//! - `session` goes from the shortcut to the pasted text;
//! - `store` is the list of dictations and their recordings;
//! - `window` shows it, as the search window's Dictation mode, and asks the
//!   tray ([`ask`]) for anything that changes the list: the tray alone writes.

pub mod engine;
mod mic;
pub use mic::loudness;
pub mod session;
pub mod store;
mod wav;
pub mod window;

use crate::actions::Ctx;
use crate::core::delivery::Baseline;
pub use crate::base::messages::DictationVerb as Do;
use crate::base::messages::{to_tray, to_window, Mode, ToTray, ToWindow};
use crate::collections::{About, Change, Handles, Outcome, Refusal, Request, Worker};
use std::sync::OnceLock;
use store::{Dictations, Store};
use windows_sys::Win32::Foundation::HWND;

/// Starts the search window's process showing the dictations.
pub const SHOW: &str = "--show-dictation";

/// The list has a thread of its own, as the clipboard history does: the tray
/// never waits for the disk.
static WORKER: OnceLock<Worker<Dictations>> = OnceLock::new();

/// In the tray, once: the list, with what a crash or a restart cut off. If it
/// can't be opened, what's asked of it later says why.
pub fn open_store() {
    let changed = || {
        to_window(&ToWindow::DictationsChanged); // it may not be running
    };
    match Worker::start(store::dir(), Dictations, changed) {
        Ok((worker, _)) => drop(WORKER.set(worker)),
        Err(why) => crate::log!("could not open dictation history: {why:?}"),
    }
}

/// Only the threads of `session` wait for what it does, not the tray's, nor
/// the store's own.
fn worker() -> Result<&'static Worker<Dictations>, Refusal> {
    WORKER.get().ok_or("The dictation history isn't available.".into())
}

/// From the window (or Settings): asks the tray. Only that it's accepted: the
/// list says how it went, and the tray shows what didn't.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    to_tray(&ToTray::Dictation { what, id: id.into() }).or_refused("The dictation history isn't available.")
}

/// What the window asks for, and the user's last copy as they did.
#[derive(Clone, Copy)]
pub struct Asked {
    what: Do,
    since: Baseline,
}

impl Handles for Dictations {
    type Verb = Asked;

    fn about(Asked { what, .. }: Asked) -> About {
        match what {
            Do::Copy | Do::CopyRaw | Do::Again | Do::Remove => About::Entry,
            Do::Clear => About::All,
        }
    }

    fn run(store: &mut Store, Asked { what, since }: Asked, id: &str) -> Change<()> {
        match what {
            Do::Copy | Do::CopyRaw => match text_of(store, id, what == Do::CopyRaw) {
                Ok(text) => Change::none(session::copy(text, since)),
                Err(why) => Change::refused(why),
            },
            Do::Again => session::start_again(store, id),
            Do::Remove => store.remove(id),
            Do::Clear => store.clear(),
        }
    }
}

/// In the tray: passes on what the window asks for. Any process can ask, so
/// the worker checks it, and the entry is looked up in the list there.
pub fn asked(tray: HWND, what: Do, id: String) -> bool {
    session::listen(tray);
    let request = Request { what: Asked { what, since: Baseline::now() }, id };
    let done = move |outcome: Outcome<()>| {
        if let Some(why) = outcome.problem() {
            crate::log!("dictation {what:?} failed: {why:?}");
            session::say(&store::about(why));
        }
    };
    worker().and_then(|w| w.ask(request, done)).is_ok()
}

fn text_of(s: &Store, id: &str, raw: bool) -> Result<String, Refusal> {
    let e = s.get(id).ok_or(Refusal::Missing)?;
    // As the window offers it (`window::best`): blank is none.
    let text = if raw || e.text.trim().is_empty() { &e.raw } else { &e.text };
    if text.trim().is_empty() { Err("There's no text to copy.".into()) } else { Ok(text.clone()) }
}

/// The action: starts recording, or stops and turns it into text.
pub fn toggle(c: &Ctx) -> Result<(), crate::base::notices::Problem> {
    session::toggle(c)
}

/// The action: shows the search window in Dictation mode, or hides it.
pub fn toggle_window(_: &Ctx) -> Result<(), String> {
    crate::spotlight::toggle_mode(Mode::Dictation)
}

#[cfg(test)]
mod tests {
    use super::store::{Entry, State};
    use super::*;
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
            self.worker.ask(request, move |o| tx.send(o.whole().map_err(|why| store::about(&why))).unwrap()).ok()?;
            let went = rx.recv().unwrap();
            self.worker.read(|_| Ok(())).wait().whole().unwrap(); // it's told by then
            Some((went, self.told.try_recv().is_ok()))
        }
    }

    #[test]
    fn only_known_requests_about_our_ids() {
        let t = folder("requests");
        let tray = Tray::new(&t);
        for what in [Do::Copy, Do::CopyRaw, Do::Again, Do::Remove] {
            assert_eq!(tray.ask(what, "1766400000000-3"), Some((Err("That dictation is gone.".into()), false)));
            for bad in ["", r"..\..\x", "1 1", &"1".repeat(41)] {
                assert_eq!(tray.ask(what, bad), None, "{what:?} {bad}");
            }
        }
        assert_eq!((tray.ask(Do::Clear, ""), tray.ask(Do::Clear, "1-1")), (Some((Ok(()), false)), None));
        assert!(!asked(std::ptr::null_mut(), Do::Clear, "1-1".into()));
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
