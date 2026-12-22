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
pub mod session;
pub mod store;
mod wav;
pub mod window;

use crate::actions::Ctx;
use std::sync::Mutex;
use store::Store;
use windows_sys::Win32::Foundation::HWND;

/// Starts the search window's process showing the dictations.
pub const SHOW: &str = "--show-dictation";
/// WM_COPYDATA tag of a request from the window.
pub const COPYDATA: usize = 0x4452_4454;

static STORE: Mutex<Option<Store>> = Mutex::new(None);

/// In the tray, once: the list, with what a crash or a restart cut off.
pub fn open_store() {
    match Store::open(store::dir()) {
        Ok(s) => *STORE.lock().unwrap_or_else(|p| p.into_inner()) = Some(s),
        Err(e) => crate::log!("{e}"),
    }
}

fn with<T>(f: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, String> {
    match STORE.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        Some(s) => f(s),
        None => Err("The dictation history isn't available.".into()),
    }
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

/// From the window (or Settings): asks the tray. `Again` only starts here;
/// the entry's `state` says how it goes.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    let name = NAMES.iter().find(|n| n.0 == what).map_or("", |n| n.1);
    if crate::actions::send_tray(COPYDATA, format!("{name}\t{id}").as_bytes())? {
        return Ok(());
    }
    Err(match what {
        Do::Copy | Do::CopyRaw => "There's no text to copy.",
        Do::Again => "It's being transcribed already, or is gone.",
        Do::Remove => "It can't be removed while it's transcribed or played.",
        Do::Clear => "A recording is in use, so not all could be cleared.",
    }
    .into())
}

/// In the tray, on WM_COPYDATA: does what `bytes` asks for. Any process can
/// send one, so it must be about an entry in the list.
pub fn asked(tray: HWND, bytes: &[u8]) -> bool {
    let Some((what, id)) = request(bytes) else { return false };
    let result = match what {
        Do::Copy | Do::CopyRaw => with(|s| {
            let e = s.get(id).ok_or("no such dictation")?;
            let text = if what == Do::CopyRaw || e.text.is_empty() { &e.raw } else { &e.text };
            if text.is_empty() { Err("it has no text".into()) } else { Ok(text.clone()) }
        })
        // From our own queue, so the sender isn't kept waiting.
        .map(|text| session::copy(tray, text)),
        Do::Again => session::start_again(id),
        Do::Remove => with(|s| if s.get(id).is_some() { s.remove(id) } else { Err("no such dictation".into()) }),
        Do::Clear => with(|s| s.clear()),
    };
    if let Err(e) = &result {
        crate::log!("dictation {what:?}: {e}");
    }
    result.is_ok()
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
