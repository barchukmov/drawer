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
use std::sync::{mpsc, OnceLock};
use store::Store;
use windows_sys::Win32::Foundation::HWND;

/// Starts the search window's process showing the dictations.
pub const SHOW: &str = "--show-dictation";
/// WM_COPYDATA tag of a request from the window.
pub const COPYDATA: usize = 0x4452_4454;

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
    if let Err(e) = started {
        crate::log!("{e}");
    }
}

/// Runs `f` on the store's thread. If it's a `change`, the window hears of it
/// even when it failed: some of it may be done.
fn submit<T: Send + 'static>(change: bool, f: impl FnOnce(&mut Store) -> Result<T, String> + Send + 'static) -> Result<mpsc::Receiver<Result<T, String>>, String> {
    let (tx, rx) = mpsc::channel();
    let job: Work = Box::new(move |s| {
        let result = f(s);
        if change {
            crate::spotlight::control::dictations_changed();
        }
        let _ = tx.send(result); // nobody may be waiting for it
    });
    WORKER.get().ok_or("The dictation history isn't available.")?.send(job).map_err(|_| "The dictation history stopped.")?;
    Ok(rx)
}

/// The same, and waits: for the threads of `session`, not the tray's, nor
/// the store's own.
fn with<T: Send + 'static>(change: bool, f: impl FnOnce(&mut Store) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    submit(change, f)?.recv().map_err(|_| "The dictation history stopped.")?
}

/// What the window can ask of the tray.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Do {
    /// The cleaned-up text (the raw one if there's none) to the clipboard.
    Copy,
    CopyRaw,
    /// Transcribes the recording and cleans it up again.
    Again,
    /// The entry and its recording.
    Remove,
    Clear,
}

const NAMES: [(Do, &str); 5] = [(Do::Copy, "copy"), (Do::CopyRaw, "copy-raw"), (Do::Again, "again"), (Do::Remove, "remove"), (Do::Clear, "clear")];

fn request(bytes: &[u8]) -> Option<(Do, &str)> {
    let (name, id) = std::str::from_utf8(bytes).ok()?.split_once('\t')?;
    let what = NAMES.iter().find(|n| n.1 == name)?.0;
    (what == Do::Clear || store::is_id(id)).then_some((what, id))
}

/// From the window (or Settings): asks the tray. Only that it's accepted: the
/// list says how it went, and the tray shows what didn't.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    let name = NAMES.iter().find(|n| n.0 == what).map_or("", |n| n.1);
    if crate::actions::send_tray(COPYDATA, format!("{name}\t{id}").as_bytes())? {
        return Ok(());
    }
    Err("The dictation history isn't available. drawer.log says why.".into())
}

/// In the tray, on WM_COPYDATA: passes on what `bytes` asks for. Any process
/// can send one, so it's checked against the list there.
pub fn asked(tray: HWND, bytes: &[u8]) -> bool {
    let Some((what, id)) = request(bytes) else { return false };
    session::listen(tray);
    let id = id.to_string();
    submit(!matches!(what, Do::Copy | Do::CopyRaw), move |s| {
        let result = match what {
            Do::Copy | Do::CopyRaw => text_of(s, &id, what == Do::CopyRaw).map(session::copy),
            Do::Again => session::start_again(s, &id),
            Do::Remove => s.remove(&id),
            Do::Clear => s.clear(),
        };
        result.inspect_err(|e| {
            crate::log!("dictation {what:?}: {e}");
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
pub fn toggle(c: &Ctx) -> Result<(), String> {
    session::toggle(c)
}

/// The action: shows the search window in Dictation mode, or hides it.
pub fn toggle_window(_: &Ctx) -> Result<(), String> {
    crate::spotlight::toggle_mode(crate::spotlight::control::Mode::Dictation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_requests_about_our_ids() {
        assert_eq!(request(b"again\t1766400000000-3"), Some((Do::Again, "1766400000000-3")));
        assert_eq!(request(b"clear\t"), Some((Do::Clear, "")));
        for bad in [&b"again\t"[..], b"remove\t..\\..\\x", b"nothing\t1-1", b"copy", b"\xFF\t1-1"] {
            assert_eq!(request(bad), None, "{bad:?}");
        }
        for (what, name) in NAMES {
            assert_eq!(request(format!("{name}\t1-1").as_bytes()), Some((what, "1-1")));
        }
    }
}
