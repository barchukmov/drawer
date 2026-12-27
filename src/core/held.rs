//! Results that couldn't be put on the clipboard, as the user had copied
//! something else by then: kept until they're copied, from the toast or the
//! tray's menu. In the tray's memory only, on its thread, and only the last
//! few.
//!
//! What's in them is never logged, or shown in the menu.

use crate::base::notices::{Button, HeldId, Problem};
use crate::clip::{self, Baseline, Record, Saved, Since, Written};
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
/// that failed, or if they copied something else after asking (`since`: at the
/// click, as it may have to wait). Returns what it's from.
pub fn copy(hwnd: HWND, id: HeldId, since: Baseline) -> Result<&'static str, Problem> {
    let held = HELD.with_borrow(|h| h.iter().find(|h| h.id == id).cloned());
    let held = held.ok_or("That result is gone\nIt was copied already, or newer ones took its place")?;
    // Not with the list borrowed: this may wait, and handle messages.
    let kept = match clip::write(hwnd, &held.formats, held.record, true, Since::Asked(since)) {
        Written::Yes => None,
        Written::NewerCopy => Some("Ready to copy\nYou copied something else meanwhile"),
        Written::Failed => Some("Failed to copy to clipboard\nThe result is still kept"),
    };
    if let Some(why) = kept {
        return Err(Problem::new(why, Button::CopyHeld(id)));
    }
    HELD.with_borrow_mut(|h| h.retain(|h| h.id != id));
    Ok(held.what)
}

/// The user doesn't want these. Others may have come since they were listed.
pub fn forget(ids: &[HeldId]) {
    HELD.with_borrow_mut(|h| h.retain(|h| !ids.contains(&h.id)));
}

/// What the user had on the clipboard and couldn't be put back there. None if
/// that was nothing.
pub fn hold_clipboard(was: Saved) -> Option<HeldId> {
    if was.formats.is_empty() {
        return None;
    }
    crate::log!("the clipboard could not be put back, so what was on it is held");
    Some(hold("Your clipboard", was.formats, if was.private { Record::Private } else { Record::Kept }))
}

/// For a notice, with the button that copies what [`hold_clipboard`] kept.
pub const NOT_PUT_BACK: &str = "Your clipboard couldn't be put back";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::fake::{self, OTHER, TRAY};

    /// Asked for now.
    fn copy(hwnd: HWND, id: HeldId) -> Result<&'static str, Problem> {
        super::copy(hwnd, id, Baseline::now())
    }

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

    /// It had to wait, and something else was copied after the click.
    #[test]
    fn a_late_one_replaces_nothing_newer() {
        let (a, b) = (hold_text("a", Record::History), hold_text("b", Record::History));
        let since = Baseline::now();
        copy(TRAY, b).unwrap();
        for newer in ["b", "mine"] {
            if newer == "mine" {
                fake::copies(OTHER, newer);
            }
            let e = super::copy(TRAY, a, since).unwrap_err();
            assert_eq!((e.button, fake::text().as_deref(), ids()), (Some(Button::CopyHeld(a)), Some(newer), vec![a]));
        }
        assert_eq!(copy(TRAY, a), Ok("Test"));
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
    }

    #[test]
    fn only_what_was_listed_is_forgotten() {
        hold_text("a", Record::History);
        hold_text("b", Record::History);
        let listed = ids();
        // One more comes in while the menu is open.
        let late = hold_text("c", Record::History);
        forget(&listed);
        assert_eq!(ids(), [late]);
        forget(&[late]);
        assert!(!any());
    }

    #[test]
    fn a_clipboard_is_held_as_private_as_it_was() {
        let was = |formats, private| Saved { formats, private };
        assert_eq!(hold_clipboard(was(vec![], false)), None);
        let marker = clip::register("ExcludeClipboardContentFromMonitorProcessing");
        for private in [false, true] {
            let id = hold_clipboard(was(vec![(clip::CF_UNICODETEXT, clip::utf16("mine"))], private)).unwrap();
            assert_eq!(copy(TRAY, id), Ok("Your clipboard"));
            // It was copied before, so it's no new copy for the history either way.
            assert_eq!((fake::has(marker), clip::restored()), (private, clip::seq()));
        }
    }
}
