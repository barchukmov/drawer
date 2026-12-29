//! The text in a picture, a snip or a copied one, goes to the clipboard.

use crate::base::notices::{Button, Kind, Problem};
use crate::core::content::{Content, Origin};
use crate::core::delivery::{deliver, Baseline, Outcome, Record, Request, To, Why};
use crate::core::text::{Change, Stage, TextStep, Words};
use crate::core::{desk, steps, work};
use crate::{log, ocr, settings};
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;

/// Reads the text in an image, puts it on the clipboard and says so. `step`:
/// what's done to it before. `since`: when the user asked. `history`: what
/// becomes of it in the History. Returns at once: it takes long.
pub fn ocr_png(hwnd: HWND, png: Vec<u8>, step: Option<TextStep>, since: Baseline, history: Record) {
    let (cfg, started) = (settings::get(), Instant::now());
    let words = step.as_ref().map(|s| s.words);
    work::start(hwnd, WHAT.into(), "Reading text…", move |say| read(|| ocr::vision(&png, &cfg), step.as_ref(), say), move |done| {
        desk::take(hwnd, WHAT, move || work::tell(WHAT, started, done.and_then(|done| copy_read(hwnd, done, words, since, history))));
    });
}

const WHAT: &str = "read text";

/// What was read, and what the step made of it.
struct Read {
    raw: String,
    step: Option<Result<Change, Problem>>,
}

fn read(ocr: impl FnOnce() -> Result<String, Problem>, step: Option<&TextStep>, say: &dyn Fn(Stage)) -> Result<Read, Problem> {
    let raw = ocr()?;
    log!("OCR: {} chars", raw.chars().count());
    let step = step.filter(|_| !raw.is_empty()).map(|step| steps::run_on(say, |x| (step.run)(&raw, x)));
    Ok(Read { raw, step })
}

/// Returns what to say.
fn copy_read(hwnd: HWND, Read { raw, step }: Read, words: Option<Words>, since: Baseline, history: Record) -> work::Told {
    if raw.is_empty() {
        return Ok(("No text found in image".into(), Kind::Hint));
    }
    let copy = |what, text, origin| deliver(hwnd, Request { what, content: Content::plain(text, origin), to: To::Copy, since, history });
    let copy_raw = |raw| copy("Text from the screen", raw, Origin::Screen);
    let (Some(done), Some(words)) = (step, words) else { return Ok(copy_raw(raw).notice("Text copied")) };
    match done {
        Ok(Change::Unchanged) => Ok(copy_raw(raw).notice(format!("Text copied\n{}", words.unchanged))),
        Ok(Change::Changed(new)) => Ok(copy(words.result, new, Origin::Cleaned).notice(format!("Text copied\n{}", words.done))),
        Err(e) => Err(raw_fallback(e, copy_raw(raw))),
    }
}

/// The text as it was read went out instead: like this.
fn raw_fallback(error: Problem, raw: Outcome) -> Problem {
    match raw {
        Outcome::Copied(Why::CopyRequested) => error.followed_by("The original text was copied."),
        // One button only: the error's own becomes words.
        Outcome::Held(id, _) => Problem::new(error.to_string(), Button::CopyHeld(id)).followed_by("The original text is not copied yet."),
        _ => error.followed_by("Could not copy the original text."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip;
    use crate::core::held;
    use crate::core::steps::tests::{cleans_to, cut_off, CUT_OFF};
    use crate::platform::fake::{self, OTHER, TRAY};

    /// What the user had copied before.
    fn mine() -> Vec<(u32, Vec<u8>)> {
        let had = vec![(clip::CF_UNICODETEXT, clip::utf16("mine")), (clip::register("HTML Format"), b"<b>mine".to_vec())];
        fake::copies_formats(OTHER, had.clone(), false);
        had
    }

    fn pastes() -> usize {
        fake::pressed(b'V' as u16)
    }

    /// The recogniser reads this.
    fn read(text: &'static str, clean: Option<&TextStep>, since: Baseline) -> work::Told {
        copy_read(TRAY, super::read(|| Ok(text.into()), clean, &|_| {})?, clean.map(|s| s.words), since, Record::History)
    }

    #[test]
    fn a_read_text_is_copied_as_read_or_cleaned() {
        for (step, copied, says) in [
            (None, "um one\r\ntwo", "Text copied"),
            (Some(cleans_to("um one\ntwo")), "um one\r\ntwo", "Text copied\nAlready clean"),
            (Some(cleans_to("One\ntwo.")), "One\r\ntwo.", "Text copied\nCleaned up"),
        ] {
            mine();
            let (notice, kind) = read("um one\r\ntwo", step.as_ref(), Baseline::now()).unwrap();
            assert_eq!((notice.text.as_str(), kind), (says, Kind::Info));
            assert_eq!((fake::text().as_deref(), pastes()), (Some(copied), 0));
        }
    }

    #[test]
    fn a_read_text_that_cannot_be_cleaned_is_copied_raw() {
        mine();
        let e = read("um one", Some(&cut_off()), Baseline::now()).unwrap_err();
        assert_eq!(e.text, format!("{CUT_OFF}. The original text was copied."));
        assert_eq!(fake::text().as_deref(), Some("um one"));
        // Something else was copied meanwhile: then it's kept for its button.
        let since = Baseline::now();
        let had = mine();
        let e = read("um one", Some(&cut_off()), since).unwrap_err();
        assert!(e.text.ends_with("The original text is not copied yet."), "{e}");
        assert_eq!(fake::on_clipboard(), had);
        let Some(Button::CopyHeld(id)) = e.button else { panic!() };
        held::copy(TRAY, id, Baseline::now()).unwrap();
        assert_eq!(fake::text().as_deref(), Some("um one"));
    }

    #[test]
    fn an_image_that_cannot_be_read_leaves_the_clipboard() {
        let had = mine();
        assert_eq!(super::read(|| Err("HTTP 500".into()), None, &|_| {}).err(), Some("HTTP 500".into()));
        assert_eq!(read("", None, Baseline::now()).unwrap(), ("No text found in image".into(), Kind::Hint));
        assert_eq!(fake::on_clipboard(), had);
    }
}
