//! Results that couldn't be put on the clipboard, as the user had copied
//! something else by then: kept until they're copied, from the toast or the
//! tray's menu. In the tray's memory only, on its thread, and only the last
//! few.
//!
//! What's in them is never logged, or shown in the menu.

use crate::base::notices::{Button, HeldId, Problem};
use crate::clip::{self, Record, Written};
use crate::core::formats::Formats;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;

const KEPT: usize = 5;

struct Held {
    id: HeldId,
    /// The job it's from, as the menu says it.
    what: &'static str,
    formats: Formats,
    record: Record,
    since: Instant,
}

thread_local! {
    /// The oldest first.
    static HELD: RefCell<Vec<Rc<Held>>> = const { RefCell::new(Vec::new()) };
    static LAST: Cell<u64> = const { Cell::new(0) };
}

/// Keeps a result; the oldest goes if there are too many.
pub fn hold(what: &'static str, formats: Formats, record: Record) -> HeldId {
    let id = HeldId(LAST.get() + 1);
    LAST.set(id.0);
    HELD.with_borrow_mut(|h| {
        h.push(Rc::new(Held { id, what, formats, record, since: Instant::now() }));
        let over = h.len().saturating_sub(KEPT);
        h.drain(..over);
    });
    id
}

/// There are some, which a restart would lose.
pub fn any() -> bool {
    HELD.with_borrow(|h| !h.is_empty())
}

/// Each with what it's from and how long ago, the newest first.
pub fn list() -> Vec<(HeldId, String)> {
    HELD.with_borrow(|h| h.iter().rev().map(|h| (h.id, format!("{}, {}", h.what, ago(h.since.elapsed().as_secs() / 60)))).collect())
}

fn ago(minutes: u64) -> String {
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        _ => format!("{} h ago", minutes / 60),
    }
}

/// Puts one on the clipboard, as the user asked, and lets it go. It stays if
/// that failed. Returns what it's from.
pub fn copy(hwnd: HWND, id: HeldId) -> Result<&'static str, Problem> {
    let held = HELD.with_borrow(|h| h.iter().find(|h| h.id == id).cloned());
    let held = held.ok_or("That result is gone\nIt was copied already, or newer ones took its place")?;
    // Not with the list borrowed: this may wait, and handle messages.
    if clip::write(hwnd, &held.formats, held.record, true, None) != Written::Yes {
        return Err(Problem::new("Failed to copy to clipboard\nThe result is still kept", Button::CopyHeld(id)));
    }
    HELD.with_borrow_mut(|h| h.retain(|h| h.id != id));
    Ok(held.what)
}

/// The user doesn't want them.
pub fn forget_all() {
    HELD.with_borrow_mut(Vec::clear);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::fake::{self, OTHER, TRAY};

    fn hold_text(text: &str, record: Record) -> HeldId {
        hold("Test", vec![(clip::CF_UNICODETEXT, clip::utf16(text))], record)
    }

    fn ids() -> Vec<HeldId> {
        list().into_iter().map(|l| l.0).collect()
    }

    #[test]
    fn the_sixth_takes_the_place_of_the_oldest() {
        let held: Vec<HeldId> = (0..6).map(|i| hold_text(&i.to_string(), Record::History)).collect();
        assert_eq!(ids(), held[1..].iter().rev().copied().collect::<Vec<_>>());
        fake::copies(OTHER, "mine");
        // The toast of the first is still up: it says so, and copies nothing.
        assert!(copy(TRAY, held[0]).unwrap_err().text.contains("gone"));
        assert_eq!(fake::text().as_deref(), Some("mine"));
        assert_eq!(ids().len(), 5);
    }

    #[test]
    fn each_button_copies_its_own_once() {
        let (a, b) = (hold_text("a", Record::History), hold_text("b", Record::History));
        let copies = clip::user_copies();
        assert_eq!(copy(TRAY, a), Ok("Test"));
        assert_eq!(fake::text().as_deref(), Some("a"));
        // From here on it's what the user copied last.
        assert_eq!(clip::user_copies(), copies + 1);
        assert!(copy(TRAY, a).is_err());
        assert_eq!(ids(), [b]);
        assert_eq!(copy(TRAY, b), Ok("Test"));
        assert_eq!(fake::text().as_deref(), Some("b"));
        assert!(!any());
    }

    #[test]
    fn a_failed_copy_keeps_it() {
        let id = hold_text("a", Record::History);
        fake::copies(OTHER, "mine");
        fake::lock(true);
        let e = copy(TRAY, id).unwrap_err();
        assert_eq!(e.button, Some(Button::CopyHeld(id)));
        fake::lock(false);
        assert_eq!((fake::text().as_deref(), ids()), (Some("mine"), vec![id]));
        assert_eq!(copy(TRAY, id), Ok("Test"));
    }

    #[test]
    fn a_private_one_stays_private() {
        let marker = clip::register("ExcludeClipboardContentFromMonitorProcessing");
        for (record, private) in [(Record::Private, true), (Record::History, false)] {
            copy(TRAY, hold_text("secret", record)).unwrap();
            assert_eq!(fake::has(marker), private);
            assert_eq!(clip::restored() == clip::seq(), private); // the history skips it
        }
    }

    #[test]
    fn the_menu_says_what_and_when_not_the_text() {
        hold_text("secret", Record::History);
        assert_eq!(list()[0].1, "Test, just now");
        assert_eq!((ago(5), ago(150)), ("5 min ago".into(), "2 h ago".into()));
        forget_all();
        assert!(!any());
    }
}
