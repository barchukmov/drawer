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
use std::sync::{mpsc, OnceLock};
use store::Store;
use windows_sys::Win32::Foundation::HWND;

/// Starts the search window's process showing the dictations.
pub const SHOW: &str = "--show-dictation";

/// The store lives on a thread of its own, as the clipboard history's does:
/// the tray never waits for the disk.
type Work = Box<dyn FnOnce(&mut Store) + Send>;
static WORKER: OnceLock<mpsc::Sender<Work>> = OnceLock::new();

/// In the tray, once: the list, with what a crash or a restart cut off.
pub fn open_store() {
    let started = Store::open(store::dir()).and_then(|mut store| {
        let (tx, rx) = mpsc::channel::<Work>();
        let run = move || rx.into_iter().for_each(|job| job(&mut store));
        std::thread::Builder::new().name("dictation-store".into()).spawn(run).map_err(|e| e.to_string())?;
        WORKER.set(tx).map_err(|_| "The dictation history is open already.".to_string())
    });
    if started.is_err() {
        crate::log!("could not open dictation history");
    }
}

/// Runs `f` on the store's thread. If it's a `change`, the window hears of it
/// even when it failed: some of it may be done.
fn submit<T: Send + 'static>(change: bool, f: impl FnOnce(&mut Store) -> Result<T, String> + Send + 'static) -> Result<mpsc::Receiver<Result<T, String>>, String> {
    let (tx, rx) = mpsc::channel();
    let job: Work = Box::new(move |s| {
        let _ = tx.send(f(s)); // nobody may be waiting for it
        if change {
            to_window(&ToWindow::DictationsChanged); // it may not be running
        }
    });
    WORKER.get().ok_or("The dictation history isn't available.")?.send(job).map_err(|_| "The dictation history stopped.")?;
    Ok(rx)
}

/// The same, and waits: for the threads of `session`, not the tray's, nor
/// the store's own.
fn with<T: Send + 'static>(change: bool, f: impl FnOnce(&mut Store) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    submit(change, f)?.recv().map_err(|_| "The dictation history stopped.")?
}

/// From the window (or Settings): asks the tray. Only that it's accepted: the
/// list says how it went, and the tray shows what didn't.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    to_tray(&ToTray::Dictation { what, id: id.into() }).or_refused("The dictation history isn't available.")
}

/// Whether it's about one of our ids. Clearing is about none.
fn valid(what: Do, id: &str) -> bool {
    match what {
        Do::Clear => id.is_empty(),
        Do::Copy | Do::CopyRaw | Do::Again | Do::Remove => store::is_id(id),
    }
}

/// In the tray: passes on what the window asks for. Any process can ask, so
/// the entry is looked up in the list there.
pub fn asked(tray: HWND, what: Do, id: String) -> bool {
    if !valid(what, &id) {
        return false;
    }
    session::listen(tray);
    let since = Baseline::now();
    submit(!matches!(what, Do::Copy | Do::CopyRaw), move |s| {
        let result = match what {
            Do::Copy | Do::CopyRaw => text_of(s, &id, what == Do::CopyRaw).map(|text| session::copy(text, since)),
            Do::Again => session::start_again(s, &id),
            Do::Remove => s.remove(&id),
            Do::Clear => s.clear(),
        };
        result.inspect_err(|e| {
            crate::log!("dictation {what:?} failed");
            session::say(e);
        })
    })
    .is_ok()
}

fn text_of(s: &Store, id: &str, raw: bool) -> Result<String, String> {
    let e = s.get(id).ok_or("That dictation is gone.")?;
    let text = if raw || e.text.is_empty() { &e.raw } else { &e.text };
    if text.is_empty() { Err("There's no text to copy.".into()) } else { Ok(text.clone()) }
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
    use super::*;

    #[test]
    fn only_known_requests_about_our_ids() {
        for what in [Do::Copy, Do::CopyRaw, Do::Again, Do::Remove] {
            assert!(valid(what, "1766400000000-3"));
            for bad in ["", r"..\..\x", "1 1", &"1".repeat(41)] {
                assert!(!valid(what, bad), "{what:?} {bad}");
            }
        }
        assert!(valid(Do::Clear, "") && !valid(Do::Clear, "1-1"));
        assert!(!asked(std::ptr::null_mut(), Do::Clear, "1-1".into()));
    }
}
