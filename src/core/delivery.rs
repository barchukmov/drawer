//! The one way a job's result gets to the user: over the selection it's for,
//! on the clipboard, or, if the user copied something else after asking for
//! it, held until they want it (`held`). Nothing the user copied later is ever
//! replaced, and no paste is tried twice: a program that didn't seem to read
//! one may only be slow.
//!
//! | | Nothing newer copied | Something newer copied |
//! |---|---|---|
//! | Pasted | The text stays on the clipboard | The user's copy is put back |
//! | Not pasted | Copied | Held |
//! | Only to copy | Copied | Held |
//!
//! On the tray's thread, in a job that has the clipboard and the keyboard to
//! itself (`core::desk`).

use super::content::{Body, Content, Origin};
use super::formats::Formats;
use super::held;
use crate::core::commands::Ctx;
use crate::base::notices::{Button, HeldId, Kind, Problem};
pub use crate::clip::{Baseline, Record};
use crate::clip::{self, Loan, Made, Refusal, Saved, Since, Written};
use crate::platform::wait::{background, pump_for, pump_until};
use crate::platform::window::in_front;
use crate::settings::{self, Settings};
use crate::{keys, log};
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;

/// Max wait for Ctrl+V to read our text; only reached if the paste never happens.
const PASTE_TIMEOUT_MS: u64 = if cfg!(test) { 30 } else { 2500 };
/// Max wait for the user to let go of the keys.
const RELEASE_MS: u64 = if cfg!(test) { 10 } else { 3000 };

pub struct Request {
    /// The job, for the list of held results: "Cleaned text", say.
    pub what: &'static str,
    pub content: Content,
    pub to: To,
    pub since: Baseline,
    /// What becomes of it in the History. Decided here, once: it goes
    /// with the result also if that's held and copied much later.
    pub history: Record,
}

/// For the history, what the content's origin is.
fn recorded(history: Record, origin: &Origin) -> Record {
    match (history, origin) {
        (Record::History, Origin::Screen) => Record::Made(Made::Screen),
        (Record::History, Origin::Dictation) => Record::Made(Made::Dictation),
        (Record::History, Origin::Cleaned) => Record::Made(Made::Cleaned),
        _ => history,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    /// Pasted over the selection. Stays on the clipboard, or if it couldn't
    /// be pasted, goes there.
    Replace(Target),
    /// Pasted over the selection, and the clipboard given back as it was,
    /// whatever happens. For what's in this language (`HKL`'s low word).
    Swap(Target, u32),
    /// Only copied: the result of a job.
    Copy,
    /// Only copied, as the user picked it to be (from a history, say): from
    /// then on it's their own last copy.
    Pick,
}

/// The original foreground window, and the key that started the job there,
/// which mustn't be down as Ctrl+V is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub window: isize,
    pub key: u32,
}

impl From<&Ctx> for Target {
    fn from(c: &Ctx) -> Target {
        Target { window: c.target as isize, key: c.vk }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// `on_clipboard`: the text is there too. Else it's what the user copied.
    Pasted { on_clipboard: bool },
    Copied(Why),
    Held(HeldId, Why),
    Failed(Problem),
    /// It went as the second says, but what the user had on the clipboard
    /// couldn't be put back, and is held.
    Owing(HeldId, Box<Outcome>),
}

/// Why it wasn't pasted, or not even copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    CopyRequested,
    FocusMoved,
    /// Windows didn't let the keys through.
    PasteRefused,
    /// Ctrl+V was sent, but the text wasn't fetched in time.
    NotRead,
    /// The user kept a key down, which would mix with Ctrl+V.
    KeyHeld,
    NewerCopy,
    /// Another program kept it open, or what's on it can't be put back.
    ClipboardBusy,
}

impl Why {
    pub fn says(self) -> &'static str {
        match self {
            Why::CopyRequested => "",
            Why::FocusMoved => "You switched to another window",
            Why::PasteRefused => "The app didn't accept the paste",
            Why::NotRead => "The app was too slow to paste",
            Why::KeyHeld => "A key was held down",
            Why::NewerCopy => "You copied something else meanwhile",
            Why::ClipboardBusy => "The clipboard was in use",
        }
    }
}

impl From<Refusal> for Why {
    fn from(r: Refusal) -> Why {
        match r {
            Refusal::NotInFront => Why::FocusMoved,
            Refusal::Unavailable => Why::ClipboardBusy,
        }
    }
}

impl Outcome {
    /// Whether the text is where the selection was, whatever became of the
    /// clipboard.
    pub fn pasted(&self) -> bool {
        match self {
            Outcome::Pasted { .. } => true,
            Outcome::Owing(_, rest) => rest.pasted(),
            _ => false,
        }
    }

    /// What to tell the user: `done` if it went as they asked. Held, it has the
    /// button to copy it.
    pub fn notice(self, done: impl Into<Problem>) -> (Problem, Kind) {
        match self {
            Outcome::Pasted { .. } | Outcome::Copied(Why::CopyRequested) => (done.into(), Kind::Info),
            Outcome::Copied(why) => (format!("Copied, not pasted\n{}", why.says()).into(), Kind::Hint),
            Outcome::Held(id, why) => (Problem::new(format!("Not copied yet\n{}", why.says()), Button::CopyHeld(id)), Kind::Hint),
            Outcome::Failed(e) => (e, Kind::Error),
            Outcome::Owing(id, rest) if rest.pasted() => {
                let done = done.into().text;
                let title = done.lines().next().unwrap_or_default();
                (Problem::new(format!("{title}\n{}", held::NOT_PUT_BACK), Button::CopyHeld(id)), Kind::Error)
            }
            // The button is for the result; the tray's menu has both.
            Outcome::Owing(_, rest) => {
                let (p, _) = rest.notice(done);
                (Problem { text: format!("{}. {}. Right-click the tray icon to copy it", p.text, held::NOT_PUT_BACK), ..p }, Kind::Error)
            }
        }
    }
}

/// Delivers it. Services messages while it waits for the program.
pub fn deliver(hwnd: HWND, r: Request) -> Outcome {
    deliver_with(hwnd, r, &settings::get(), &|| {})
}

/// [`deliver`] with the waits of these settings. `sent` is called as soon as
/// Ctrl+V is on its way, before the wait for what comes of it.
pub fn deliver_with(hwnd: HWND, r: Request, cfg: &Settings, sent: &dyn Fn()) -> Outcome {
    let formats = match formats(&r.content) {
        Ok(f) => f,
        Err(e) => return Outcome::Failed(e.into()),
    };
    let record = recorded(r.history, &r.content.origin);
    let (target, lcid, swap) = match r.to {
        To::Copy | To::Pick => return copy(hwnd, r.what, formats, r.to == To::Pick, r.since, record),
        To::Replace(t) => (t, None, false),
        To::Swap(t, lcid) => (t, Some(lcid), true),
    };
    let Some(text) = formats.iter().find(|f| f.0 == clip::CF_UNICODETEXT).map(|f| clip::text_of(&f.1)).filter(|_| matches!(r.content.body, Body::Text(_))) else {
        return Outcome::Failed("There's no text to paste".into());
    };
    let lcid = lcid.unwrap_or_else(|| clip::locale_of(&text));
    let mut loan = None;
    let window = target.window as HWND;
    let landed = if in_front(window) && !pump_until(RELEASE_MS, || !keys::any_held(target.key)) {
        Err(Why::KeyHeld)
    } else {
        // Without a newer copy the text is there to stay, and nothing is owed.
        paste(hwnd, window, &text, lcid, (!swap).then_some(r.since), cfg, sent, &mut loan)
    };
    let outcome = settle(hwnd, r.what, formats, record, landed, loan, swap, r.since);
    log!("{}: {} characters, {}", r.what, text.chars().count(), logged(&outcome));
    outcome
}

/// After the one attempt to paste: leaves on the clipboard what belongs there.
#[allow(clippy::too_many_arguments)]
fn settle(hwnd: HWND, what: &'static str, formats: Formats, record: Record, landed: Result<(), Why>, loan: Option<Loan>, swap: bool, since: Baseline) -> Outcome {
    let mut owing = None;
    let copied = match loan {
        Some(loan) if loan.is_owed() => {
            owing = clip::finish(hwnd, loan).err().and_then(held::hold_clipboard);
            false
        }
        _ if swap => false,
        // The same text again if it was offered, now for everyone to keep.
        loan => clip::write(hwnd, &formats, record, false, loan.map_or(Since::Asked(since), |l| Since::Copies(l.copies))) == Written::Yes,
    };
    clip::give_back();
    let outcome = match landed {
        Ok(()) => Outcome::Pasted { on_clipboard: copied },
        Err(why) if copied => Outcome::Copied(why),
        Err(why) => Outcome::Held(held::hold(what, formats, record), why),
    };
    match owing {
        Some(id) => Outcome::Owing(id, Box::new(outcome)),
        None => outcome,
    }
}

/// Puts what's in hand on the clipboard: as [`deliver`] for [`To::Copy`] and
/// (`pick`) [`To::Pick`]. Neither is stopped by something the user picked
/// before asking for it, even if that had to wait and only got there now.
pub fn copy(hwnd: HWND, what: &'static str, formats: Formats, pick: bool, since: Baseline, record: Record) -> Outcome {
    let why = match clip::write(hwnd, &formats, record, pick, Since::Asked(since)) {
        Written::Yes => return Outcome::Copied(Why::CopyRequested),
        Written::NewerCopy => Why::NewerCopy,
        Written::Failed => Why::ClipboardBusy,
    };
    Outcome::Held(held::hold(what, formats, record), why)
}

fn formats(content: &Content) -> Result<Formats, String> {
    match &content.body {
        Body::Text(t) if t.full.is_none() && t.html.is_none() && t.rtf.is_none() => content.formats(false),
        _ => {
            let content = content.clone(); // it reads files
            background(move || content.formats(false))
        }
    }
}

fn logged(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Pasted { on_clipboard } => format!("pasted{}", if *on_clipboard { " and copied" } else { "" }),
        Outcome::Copied(why) => format!("copied ({why:?})"),
        Outcome::Held(_, why) => format!("held ({why:?})"),
        Outcome::Failed(_) => "failed".into(),
        Outcome::Owing(_, rest) => format!("{}, the clipboard not put back", logged(rest)),
    }
}

/// Borrows the clipboard and sends one Ctrl+V. `loan` is what was borrowed, if
/// it came to that, also after an error.
fn paste(hwnd: HWND, target: HWND, text: &str, lcid: u32, since: Option<Baseline>, cfg: &Settings, sent: &dyn Fn(), loan: &mut Option<Loan>) -> Result<(), Why> {
    if !in_front(target) {
        return Err(Why::FocusMoved);
    }
    let loan = loan.insert(clip::offer_text(hwnd, target, text, lcid, since)?);
    // Clipboard listeners may cache text before Ctrl+V.
    pump_until(cfg.ready_ms, clip::target_read);
    if clip::user_copies() != loan.copies {
        return Err(Why::NewerCopy); // that's what would be pasted
    }
    if !in_front(target) {
        return Err(Why::FocusMoved);
    }
    if !keys::paste() {
        return Err(Why::PasteRefused);
    }
    sent();
    // The paste reads the clipboard asynchronously. While our text is still
    // unrendered, that read is the signal that it's done. If someone already
    // fetched it (a clipboard listener caching it ahead of time), the paste
    // read is invisible and only a fixed wait is left.
    let t = Instant::now();
    if clip::rendered() {
        pump_for(cfg.post_ms);
    } else if pump_until(PASTE_TIMEOUT_MS, clip::rendered) {
        log!("paste read the clipboard after {} ms", t.elapsed().as_millis());
    } else {
        return Err(Why::NotRead);
    }
    Ok(())
}

/// Only the paste, with these waits, and the clipboard given back: for the
/// calibration, which measures them. After an error, what couldn't be put back
/// comes with it (see `clip::finish`).
pub fn paste_only(hwnd: HWND, target: HWND, text: &str, lcid: u32, cfg: &Settings) -> Result<(), (String, Option<Saved>)> {
    let mut loan = None;
    let landed = paste(hwnd, target, text, lcid, None, cfg, &|| {}, &mut loan);
    let back = loan.map_or(Ok(Written::Yes), |l| clip::finish(hwnd, l));
    let e = match landed {
        Err(why) => why.says(),
        Ok(()) if back == Ok(Written::Yes) => return Ok(()),
        Ok(()) => "Clipboard changed or could not be restored",
    };
    Err((e.into(), back.err()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::content::Origin;
    use crate::platform::fake::{self, When, EDITOR, OTHER, TRAY};

    const THERE: Target = Target { window: 20, key: 0 }; // EDITOR
    const PRIVATE: &str = "ExcludeClipboardContentFromMonitorProcessing";

    /// What the user had copied before asking: with formatting.
    fn mine(text: &str) -> Vec<(u32, Vec<u8>)> {
        let had = vec![(clip::CF_UNICODETEXT, clip::utf16(text)), (clip::register("HTML Format"), b"<b>".to_vec())];
        fake::copies_formats(OTHER, had.clone(), false);
        had
    }

    fn request(to: To, since: Baseline) -> Request {
        Request { what: "Test", content: Content::plain("result".into(), Origin::Cleaned), to, since, history: Record::History }
    }

    fn run(to: To, since: Baseline) -> Outcome {
        let cfg = Settings { ready_ms: 5, post_ms: 5, ..Settings::default() };
        let outcome = deliver_with(TRAY, request(to, since), &cfg, &|| {});
        assert!(!clip::borrowed());
        outcome
    }

    fn pick(text: &str, since: Baseline) -> Outcome {
        copy(TRAY, "Test", vec![(clip::CF_UNICODETEXT, clip::utf16(text))], true, since, Record::Kept)
    }

    fn once() -> Vec<Option<String>> {
        vec![Some("result".into())]
    }

    /// Copying it from its button gets the result.
    fn held_is_result(outcome: Outcome, why: Why) {
        let Outcome::Held(id, because) = outcome else { panic!("{outcome:?}") };
        assert_eq!(because, why);
        let (notice, _) = Outcome::Held(id, why).notice("");
        assert_eq!(notice.button, Some(Button::CopyHeld(id)));
        assert!(!notice.text.contains("result"));
        held::copy(TRAY, id, Baseline::now()).unwrap();
        assert_eq!(fake::text().as_deref(), Some("result"));
    }

    // The table: a paste, in front.

    #[test]
    fn in_front_unchanged_pastes_once_and_stays() {
        mine("before");
        let copies = clip::user_copies();
        assert_eq!(run(To::Replace(THERE), Baseline::now()), Outcome::Pasted { on_clipboard: true });
        assert_eq!(fake::pasted(), once());
        assert_eq!(fake::text().as_deref(), Some("result"));
        // A copy like any other now: for the history and other programs.
        assert!(!fake::has(clip::register(PRIVATE)) && clip::restored() != clip::seq());
        assert_eq!(clip::user_copies(), copies); // but not the user's
    }

    #[test]
    fn in_front_with_a_newer_copy_pastes_once_and_gives_it_back() {
        mine("before");
        let since = Baseline::now();
        let newer = mine("newer");
        assert_eq!(run(To::Replace(THERE), since), Outcome::Pasted { on_clipboard: false });
        assert_eq!((fake::pasted(), fake::on_clipboard()), (once(), newer));
        assert_eq!(clip::restored(), clip::seq());
    }

    #[test]
    fn a_newer_copy_just_before_the_clipboard_opens_counts() {
        mine("before");
        let since = Baseline::now();
        fake::at(fake::next_open(1), || drop(mine("newer")));
        assert_eq!(run(To::Replace(THERE), since), Outcome::Pasted { on_clipboard: false });
        assert_eq!((fake::pasted(), fake::text().as_deref()), (once(), Some("newer")));
    }

    #[test]
    fn a_copy_right_after_the_paste_stays() {
        mine("before");
        let since = Baseline::now();
        fake::at(fake::next_open(2), || fake::copies(OTHER, "newer"));
        assert_eq!(run(To::Replace(THERE), since), Outcome::Pasted { on_clipboard: false });
        assert_eq!((fake::pasted(), fake::text().as_deref()), (once(), Some("newer")));
    }

    /// The text is on offer: Ctrl+V would paste what the user copied.
    #[test]
    fn a_copy_right_before_the_paste_stops_it() {
        mine("before");
        let since = Baseline::now();
        fake::at(fake::next_close(1), || fake::copies(OTHER, "newer"));
        let outcome = run(To::Replace(THERE), since);
        assert_eq!((fake::pasted(), fake::text().as_deref()), (vec![], Some("newer")));
        held_is_result(outcome, Why::NewerCopy);
    }

    // The focus moved, before the text was offered or after.

    #[test]
    fn focus_moved_unchanged_copies() {
        for flip in [None, Some(1)] {
            mine("before");
            fake::set_front(if flip.is_none() { OTHER } else { EDITOR });
            if let Some(n) = flip {
                fake::at(fake::next_close(n), || fake::set_front(OTHER));
            }
            let since = Baseline::now();
            let outcome = run(To::Replace(THERE), since);
            assert_eq!(outcome, Outcome::Copied(Why::FocusMoved));
            assert!(fake::pasted().is_empty());
            assert_eq!(fake::text().as_deref(), Some("result"));
            assert!(!fake::has(clip::register(PRIVATE)) && clip::restored() != clip::seq());
            assert_eq!(outcome.notice("").0.text, "Copied, not pasted\nYou switched to another window");
        }
    }

    #[test]
    fn focus_moved_with_a_newer_copy_holds() {
        for flip in [None, Some(1)] {
            mine("before");
            let since = Baseline::now();
            let newer = mine("newer");
            fake::set_front(if flip.is_none() { OTHER } else { EDITOR });
            if let Some(n) = flip {
                fake::at(fake::next_close(n), || fake::set_front(OTHER));
            }
            let outcome = run(To::Replace(THERE), since);
            assert_eq!((fake::pasted(), fake::on_clipboard()), (vec![], newer));
            held_is_result(outcome, Why::FocusMoved);
        }
    }

    // Windows refuses the keys.

    #[test]
    fn refused_unchanged_copies_after_one_attempt() {
        mine("before");
        fake::refuse_keys();
        assert_eq!(run(To::Replace(THERE), Baseline::now()), Outcome::Copied(Why::PasteRefused));
        assert_eq!((fake::pressed(b'V' as u16), fake::text().as_deref()), (1, Some("result")));
    }

    #[test]
    fn refused_with_a_newer_copy_holds_after_one_attempt() {
        mine("before");
        let since = Baseline::now();
        let newer = mine("newer");
        fake::refuse_keys();
        let outcome = run(To::Replace(THERE), since);
        assert_eq!((fake::pressed(b'V' as u16), fake::on_clipboard()), (1, newer));
        held_is_result(outcome, Why::PasteRefused);
    }

    // Only to copy.

    #[test]
    fn copy_only_unchanged_writes_the_text_and_its_language() {
        mine("before");
        let content = Content::plain("שלום".into(), Origin::Screen);
        let r = Request { content, ..request(To::Copy, Baseline::now()) };
        assert_eq!(deliver(TRAY, r), Outcome::Copied(Why::CopyRequested));
        assert_eq!(fake::on_clipboard(), [(clip::CF_LOCALE, 0x040Du32.to_le_bytes().to_vec()), (clip::CF_UNICODETEXT, clip::utf16("שלום"))]);
        assert!(clip::restored() != clip::seq() && fake::pressed(b'V' as u16) == 0);
    }

    #[test]
    fn copy_only_with_a_newer_copy_holds() {
        // Copied while the job ran, or just as the clipboard is opened.
        for late in [false, true] {
            mine("before");
            let since = Baseline::now();
            if late {
                fake::at(fake::next_open(1), || drop(mine("newer")));
            } else {
                mine("newer");
            }
            let outcome = run(To::Copy, since);
            assert_eq!((fake::text().as_deref(), fake::on_clipboard().len()), (Some("newer"), 2));
            held_is_result(outcome, Why::NewerCopy);
        }
    }

    /// It says so also after it was held.
    #[test]
    fn the_history_hears_what_a_result_is() {
        let run = |origin, history| {
            let since = Baseline::now();
            let request = |to| Request { content: Content::plain("result".into(), Clone::clone(&origin)), history, ..request(to, since) };
            deliver(TRAY, request(To::Copy));
            let copied = clip::written();
            mine("newer");
            assert_eq!(clip::written(), None);
            let Outcome::Held(id, _) = deliver(TRAY, request(To::Copy)) else { panic!() };
            assert_eq!(clip::written(), None);
            held::copy(TRAY, id, Baseline::now()).unwrap();
            assert_eq!(clip::written(), copied);
            copied.unwrap()
        };
        for (origin, made) in [(Origin::Screen, Made::Screen), (Origin::Dictation, Made::Dictation), (Origin::Cleaned, Made::Cleaned)] {
            assert_eq!(run(origin.clone(), Record::History), Record::Made(made));
            for other in [Record::Kept, Record::Private] {
                assert_eq!(run(origin.clone(), other), other);
            }
        }
        assert_eq!(run(Origin::Unknown, Record::History), Record::History);
    }

    // What isn't a newer copy, and what is.

    #[test]
    fn what_drawer_does_itself_is_no_newer_copy() {
        mine("before");
        let (since, copies) = (Baseline::now(), clip::user_copies());
        // It copies the selection, gives the clipboard back, pastes something
        // else meanwhile, and leaves another job's result there.
        fake::answer_copy(|| fake::copies(EDITOR, "selected"));
        let c = Ctx { hwnd: TRAY, target: EDITOR, vk: 0 };
        crate::core::selection::copy_timed(&c, 50).unwrap().unwrap();
        run(To::Swap(THERE, 0x0409), since);
        assert_eq!(run(To::Copy, since), Outcome::Copied(Why::CopyRequested));
        assert_eq!(clip::user_copies(), copies);
        assert_eq!(run(To::Replace(THERE), since), Outcome::Pasted { on_clipboard: true });
    }

    #[test]
    fn what_the_user_copies_through_drawer_is() {
        let since = Baseline::now();
        assert_eq!(run(To::Pick, Baseline::now()), Outcome::Copied(Why::CopyRequested));
        assert!(matches!(run(To::Copy, since), Outcome::Held(_, Why::NewerCopy)));
        assert_eq!(run(To::Copy, Baseline::now()), Outcome::Copied(Why::CopyRequested));
    }

    /// Picked, and then something else asked for, while a job ran: both are
    /// made, the last one last.
    #[test]
    fn nothing_is_stopped_by_a_pick_asked_for_before_it() {
        for (to, outcome) in [
            (To::Pick, Outcome::Copied(Why::CopyRequested)),
            (To::Copy, Outcome::Copied(Why::CopyRequested)),
            (To::Replace(THERE), Outcome::Pasted { on_clipboard: true }),
        ] {
            mine("before");
            let (first, second) = (Baseline::now(), Baseline::now());
            assert_eq!(pick("first", first), Outcome::Copied(Why::CopyRequested));
            assert_eq!(run(to, second), outcome);
            assert_eq!(fake::text().as_deref(), Some("result"));
            // But by what's copied elsewhere, as ever.
            mine("newer");
            assert!(!matches!(run(to, second), Outcome::Copied(_)));
            assert_eq!(fake::text().as_deref(), Some("newer"));
        }
    }

    /// The later one got there first: a dictation picked in its window goes
    /// before the entries that wait, say.
    #[test]
    fn a_pick_never_replaces_one_asked_for_after_it() {
        mine("before");
        let (first, second) = (Baseline::now(), Baseline::now());
        assert_eq!(pick("second", second), Outcome::Copied(Why::CopyRequested));
        let outcome = run(To::Pick, first);
        assert_eq!(fake::text().as_deref(), Some("second"));
        held_is_result(outcome, Why::NewerCopy);
    }

    /// The same with one that was held, which is nowhere else any more.
    #[test]
    fn a_pick_never_replaces_a_held_one_copied_after_it() {
        mine("before");
        let entry = Baseline::now();
        let was = Saved { formats: vec![(clip::CF_UNICODETEXT, clip::utf16("mine"))], private: true };
        let id = held::hold_clipboard(was).unwrap();
        held::copy(TRAY, id, Baseline::now()).unwrap();
        let outcome = run(To::Pick, entry);
        assert_eq!(fake::text().as_deref(), Some("mine"));
        held_is_result(outcome, Why::NewerCopy);
    }

    /// The history reads what was copied, which makes the program produce it.
    #[test]
    fn reading_a_copy_does_not_make_it_a_new_one() {
        fake::copies_formats(OTHER, vec![(clip::CF_UNICODETEXT, clip::utf16("mine"))], true);
        let (copies, before) = (clip::user_copies(), clip::seq());
        let open = clip::open_waiting(TRAY).unwrap();
        clip::data(clip::CF_UNICODETEXT).unwrap();
        drop(open);
        assert!(clip::seq() != before && clip::user_copies() == copies);
    }

    // What else can go wrong.

    #[test]
    fn a_program_that_does_not_read_it_gets_no_second_paste() {
        mine("before");
        fake::be_slow();
        assert_eq!(run(To::Replace(THERE), Baseline::now()), Outcome::Copied(Why::NotRead));
        // One Ctrl+V, and if it's read after all, it's the same text.
        assert_eq!((fake::pasted(), fake::text().as_deref()), (vec![None], Some("result")));

        let since = Baseline::now();
        let newer = mine("newer");
        let outcome = run(To::Replace(THERE), since);
        assert_eq!((fake::pasted(), fake::on_clipboard()), (vec![None, None], newer));
        held_is_result(outcome, Why::NotRead);
    }

    #[test]
    fn a_listener_may_read_it_first() {
        mine("before");
        fake::at(fake::next_close(1), || drop(fake::text()));
        assert_eq!(run(To::Replace(THERE), Baseline::now()), Outcome::Pasted { on_clipboard: true });
        assert_eq!(fake::pasted(), once());
    }

    #[test]
    fn a_key_that_stays_down_stops_the_paste() {
        mine("before");
        fake::hold_a_key(true);
        assert_eq!(run(To::Replace(THERE), Baseline::now()), Outcome::Copied(Why::KeyHeld));
        assert_eq!((fake::pressed(b'V' as u16), fake::text().as_deref()), (0, Some("result")));
    }

    #[test]
    fn a_locked_clipboard_loses_nothing() {
        let had = mine("before");
        let since = Baseline::now();
        for to in [To::Copy, To::Replace(THERE)] {
            fake::lock(true);
            let outcome = run(to, since);
            fake::lock(false);
            assert_eq!((fake::on_clipboard(), fake::pasted()), (had.clone(), vec![]));
            assert!(matches!(outcome, Outcome::Held(_, Why::ClipboardBusy)), "{outcome:?}");
        }
    }

    #[test]
    fn a_private_text_is_never_offered_to_anyone_to_keep() {
        let private = |to, since| Request { history: Record::Private, ..request(to, since) };
        for to in [To::Copy, To::Replace(THERE)] {
            deliver_with(TRAY, private(to, Baseline::now()), &Settings { ready_ms: 0, post_ms: 0, ..Settings::default() }, &|| {});
            assert!(fake::has(clip::register(PRIVATE)) && clip::restored() == clip::seq(), "{to:?}");
        }
        // Nor after it was held.
        let since = Baseline::now();
        mine("newer");
        let Outcome::Held(id, _) = deliver(TRAY, private(To::Pick, since)) else { panic!() };
        held::copy(TRAY, id, Baseline::now()).unwrap();
        assert!(fake::has(clip::register(PRIVATE)) && clip::restored() == clip::seq());
    }

    #[test]
    fn a_swap_always_gives_the_clipboard_back() {
        let had = mine("before");
        let swap = To::Swap(THERE, 0x040D);
        assert_eq!(run(swap, Baseline::now()), Outcome::Pasted { on_clipboard: false });
        assert_eq!((fake::pasted(), fake::on_clipboard()), (once(), had.clone()));

        fake::set_front(OTHER);
        let outcome = run(swap, Baseline::now());
        assert_eq!((fake::pasted(), fake::on_clipboard()), (once(), had));
        held_is_result(outcome, Why::FocusMoved);
    }

    /// Another program keeps the clipboard open from the paste on.
    #[test]
    fn a_clipboard_that_cannot_be_given_back_is_held() {
        for swap in [true, false] {
            let had = mine("before");
            let since = Baseline::now();
            let newer = if swap { had } else { mine("newer") };
            fake::at(When::Pasted, || fake::lock(true));
            let outcome = run(if swap { To::Swap(THERE, 0x0409) } else { To::Replace(THERE) }, since);
            fake::lock(false);
            assert!(outcome.pasted());
            let (notice, kind) = outcome.notice("Done\nCopied");
            assert_eq!((notice.text.as_str(), kind), ("Done\nCould not restore your clipboard", Kind::Error));
            let Some(Button::CopyHeld(id)) = notice.button else { panic!() };
            assert_eq!(held::copy(TRAY, id, Baseline::now()), Ok("Your clipboard"));
            let there = fake::on_clipboard();
            assert!(newer.iter().all(|f| there.contains(f)));
        }
        assert_eq!(fake::pasted().len(), 2);
    }

    #[test]
    fn a_result_and_the_clipboard_can_both_be_held() {
        mine("before");
        fake::at(fake::next_close(1), || {
            fake::set_front(OTHER);
            fake::lock(true);
        });
        let outcome = run(To::Swap(THERE, 0x0409), Baseline::now());
        fake::lock(false);
        assert!(!outcome.pasted() && fake::pasted().is_empty());
        let (notice, _) = outcome.notice("");
        assert!(notice.text.starts_with("Not copied yet") && notice.text.contains(held::NOT_PUT_BACK), "{notice}");
        let Some(Button::CopyHeld(id)) = notice.button else { panic!() };
        assert_eq!(held::copy(TRAY, id, Baseline::now()), Ok("Test"));
        assert_eq!(held::copy(TRAY, held::list()[0].0, Baseline::now()), Ok("Your clipboard"));
        assert_eq!(fake::text().as_deref(), Some("before"));
    }

    #[test]
    fn only_a_text_is_pasted() {
        let had = mine("before");
        let content = Content { body: Body::Files(vec!["C:\\x".into()]), origin: Origin::Unknown };
        let r = Request { content, ..request(To::Replace(THERE), Baseline::now()) };
        assert!(matches!(deliver(TRAY, r), Outcome::Failed(_)));
        assert_eq!((fake::on_clipboard(), fake::pressed(b'V' as u16)), (had, 0));
    }

    #[test]
    fn a_calibration_s_paste_gives_the_sentinel_back() {
        let had = mine("before");
        let cfg = Settings { ready_ms: 0, post_ms: 0, ..Settings::default() };
        let loan = clip::begin_calibration(TRAY, EDITOR, "sentinel").unwrap();
        assert!(clip::still_ours(TRAY));
        paste_only(TRAY, EDITOR, "token", 0x0409, &cfg).unwrap();
        assert_eq!((fake::pasted(), fake::text().as_deref()), (vec![Some("token".into())], Some("sentinel")));
        fake::set_front(OTHER);
        assert!(paste_only(TRAY, EDITOR, "token", 0x0409, &cfg).is_err());
        assert_eq!(fake::text().as_deref(), Some("sentinel"));
        assert_eq!(clip::finish(TRAY, loan), Ok(Written::Yes));
        assert_eq!(fake::on_clipboard(), had);
    }
}
