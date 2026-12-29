//! How long each program needs to copy and to paste, learned as the swap of the
//! keyboard language is used. It begins with the waits in Settings, shortens
//! them each time the text landed, and lengthens them once it didn't; what
//! failed isn't tried again for a while.
//!
//! The notes are in `drawer-timing.json`: programs, times and what went wrong,
//! never a text.

#[cfg(not(test))]
use crate::base::storage;
use crate::log;
use crate::settings::Settings;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The longest it waits for a copy and for a paste, in ms, as all numbers here.
const MOST_COPY: u64 = 2000;
const MOST: u64 = 1000;
/// Waits this long before and after pasting are enough for most programs: if it
/// fails with them, it's hardly for want of time.
const PLENTY: (u64, u64) = (400, 300);
/// The clipboard goes back to the user after this long at the least. Too soon,
/// and the program pastes what they had copied instead.
const LEAST_AFTER: u64 = 150;
const LEAST_COPY: u64 = 120;
/// How many answers to Ctrl+C are remembered, and how many it takes to go by them.
const ANSWERS: usize = 8;
const ENOUGH: usize = 3;
/// After so many in a row that landed, it isn't checked each time any more.
const SURE: u32 = 12;
/// After so many, shorter waits are tried again that failed once.
const FORGIVEN: u32 = 40;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Waits {
    /// For an answer to Ctrl+C.
    pub copy: u64,
    /// Between offering the text and Ctrl+V.
    pub before: u64,
    /// After Ctrl+V, until the clipboard is the user's again.
    pub after: u64,
}

#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
struct App {
    /// How long the last answers to Ctrl+C took.
    copied_after: Vec<u64>,
    before: Option<u64>,
    after: Option<u64>,
    /// Not shorter than these: that failed.
    least_before: u64,
    least_after: u64,
    in_a_row: u32,
    landed: u32,
    failed: u32,
    last_failure: String,
}

/// What a swap showed.
#[derive(Default)]
pub struct Seen {
    pub answers: Vec<u64>,
}

type Notes = BTreeMap<String, App>;

impl App {
    fn waits(&self, s: &Settings) -> Waits {
        let copy = match self.copied_after.iter().max() {
            Some(slowest) if self.copied_after.len() >= ENOUGH => (slowest * 3 + 50).clamp(LEAST_COPY, MOST_COPY),
            Some(slowest) => s.copy_ms.max(slowest * 2),
            None => s.copy_ms,
        };
        Waits { copy, before: self.before.unwrap_or(s.ready_ms), after: self.after.unwrap_or(s.post_ms) }
    }

    fn landed(&mut self, used: Waits) {
        self.landed += 1;
        self.in_a_row += 1;
        if self.in_a_row >= FORGIVEN {
            self.in_a_row = 0;
            self.least_before = self.least_before * 3 / 4;
            self.least_after = self.least_after * 3 / 4;
        }
        self.before = Some((used.before * 3 / 4).max(self.least_before));
        self.after = Some((used.after * 4 / 5).max(self.least_after).max(LEAST_AFTER));
    }

    fn failed(&mut self, used: Waits, why: &str) {
        self.failed += 1;
        self.in_a_row = 0;
        self.last_failure = format!("{why} ({} ms before pasting, {} ms after)", used.before, used.after);
        let least = |ms: u64, plenty: u64| (ms * 5 / 4 + 10).min(plenty);
        let longer = |ms: u64| (ms * 3 / 2).clamp(100, MOST);
        (self.least_before, self.least_after) = (least(used.before, PLENTY.0), least(used.after, PLENTY.1));
        (self.before, self.after) = (Some(longer(used.before)), Some(longer(used.after)));
    }

    fn answered(&mut self, seen: &Seen) {
        self.copied_after.extend(&seen.answers);
        let old = self.copied_after.len().saturating_sub(ANSWERS);
        self.copied_after.drain(..old);
    }
}

// ------------------------------------------------------------ the notes ----

#[cfg(not(test))]
fn path() -> Option<std::path::PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name("drawer-timing.json"))
}

/// Notes that can't be read are begun anew: they're only there for speed.
fn parse(text: Option<&str>) -> Notes {
    text.and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default()
}

#[cfg(not(test))]
fn notes() -> Notes {
    parse(path().and_then(|p| storage::read(&p).ok().flatten()).as_deref())
}

#[cfg(not(test))]
fn edit(change: impl FnOnce(&mut Notes)) {
    let Some(path) = path() else { return };
    let written = storage::edit(&path, |old| {
        let mut notes = parse(old);
        change(&mut notes);
        serde_json::to_string_pretty(&notes).map_err(|e| e.to_string())
    });
    if written.is_err() {
        log!("timing: could not save the notes");
    }
}

#[cfg(test)]
thread_local! {
    static NOTES: std::cell::RefCell<Notes> = std::cell::RefCell::default();
}

#[cfg(test)]
fn notes() -> Notes {
    NOTES.with_borrow(Clone::clone)
}

#[cfg(test)]
fn edit(change: impl FnOnce(&mut Notes)) {
    NOTES.with_borrow_mut(change);
}

fn learn(app: &str, change: impl FnOnce(&mut App)) {
    edit(|notes| {
        let known = notes.entry(app.to_lowercase()).or_default();
        change(known);
        log!("{app}: next time {} ms before pasting, {} ms after ({} landed, {} failed)", known.before.unwrap_or_default(), known.after.unwrap_or_default(), known.landed, known.failed);
    });
}

/// How long to wait in this program, and whether it still has to be checked
/// that the text landed.
pub fn waits(app: &str, s: &Settings) -> (Waits, bool) {
    let known = notes().remove(&app.to_lowercase()).unwrap_or_default();
    (known.waits(s), known.in_a_row < SURE)
}

pub fn landed(app: &str, used: Waits, seen: &Seen) {
    learn(app, |a| {
        a.answered(seen);
        a.landed(used);
    });
}

pub fn failed(app: &str, used: Waits, seen: &Seen, why: &str) {
    log!("{app}: {why}, with {} ms before pasting and {} ms after", used.before, used.after);
    learn(app, |a| {
        a.answered(seen);
        a.failed(used, why);
    });
}

/// For Settings: what's known, a program to a line.
pub fn says() -> String {
    let notes = notes();
    if notes.is_empty() {
        return "Nothing yet".into();
    }
    let line = |(app, a): (&String, &App)| {
        let w = a.waits(&crate::settings::get());
        let failed = if a.failed == 0 { String::new() } else { format!(", {} failed. Last: {}", a.failed, a.last_failure) };
        format!("{app}: copy {} ms, before {} ms, after {} ms. {} landed{failed}", w.copy, w.before, w.after, a.landed)
    };
    notes.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// Begins anew with the waits in Settings.
pub fn forget() {
    edit(Notes::clear);
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "Chrome.exe";

    fn now() -> Waits {
        waits(APP, &Settings::default()).0
    }

    #[test]
    fn waits_get_shorter_until_one_fails() {
        let start = now();
        assert_eq!(start, Waits { copy: 400, before: 400, after: 300 });
        for _ in 0..6 {
            landed(APP, now(), &Seen { answers: vec![40] });
        }
        let quick = now();
        assert!(quick.before < 100 && quick.after == LEAST_AFTER && quick.copy == 170, "{quick:?}");
        failed(APP, quick, &Seen::default(), "The paste didn't land");
        let careful = now();
        assert!(careful.before >= 100 && careful.after > quick.after, "{careful:?}");
        // It never gets back to what failed, but for much later.
        for _ in 0..FORGIVEN - 1 {
            landed(APP, now(), &Seen::default());
            assert!(now().before > quick.before && now().after > quick.after);
        }
        for _ in 0..FORGIVEN * 2 {
            landed(APP, now(), &Seen::default());
        }
        assert!(now().before <= quick.before);
        // Each program for itself, whatever the case.
        assert_eq!((waits("zed.exe", &Settings::default()).0, waits("CHROME.EXE", &Settings::default()).0), (start, now()));
        forget();
        assert_eq!(now(), start);
    }

    #[test]
    fn waits_never_run_away() {
        for _ in 0..20 {
            failed(APP, now(), &Seen { answers: vec![1900] }, "The paste didn't land");
        }
        assert_eq!(now(), Waits { copy: MOST_COPY, before: MOST, after: MOST });
        assert!(says().starts_with("chrome.exe: copy 2000 ms") && says().contains("20 failed"));
        // And they come back down soon.
        for _ in 0..6 {
            landed(APP, now(), &Seen::default());
        }
        assert_eq!((now().before, now().after), PLENTY);
    }

    #[test]
    fn it_is_checked_until_it_is_sure() {
        let checks = || waits(APP, &Settings::default()).1;
        for _ in 0..SURE {
            assert!(checks());
            landed(APP, now(), &Seen::default());
        }
        assert!(!checks());
        failed(APP, now(), &Seen::default(), "The paste didn't land");
        assert!(checks());
    }

    #[test]
    fn damaged_notes_are_begun_anew() {
        assert_eq!((parse(Some("{oops")), parse(None)), (Notes::new(), Notes::new()));
        assert_eq!(parse(Some(r#"{"a.exe":{"landed":3}}"#))["a.exe"].landed, 3);
    }
}
