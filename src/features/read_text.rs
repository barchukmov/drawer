//! The text in a picture, a snip or a copied one, goes to the clipboard.

use crate::base::notices::{Button, Kind, Problem};
use crate::base::show;
use crate::core::content::{Content, Origin};
use crate::core::delivery::{deliver, Baseline, Outcome, Record, Request, To, Why};
use crate::core::steps;
use crate::core::text::{Change, Stage, TextStep};
use crate::platform::wait::background;
use crate::{log, ocr, settings};
use windows_sys::Win32::Foundation::HWND;

/// Reads the text in an image, puts it on the clipboard and says so. `step`:
/// what's done to it before. `since`: when the user asked. `history`: what
/// becomes of it in the History.
pub fn ocr_png(hwnd: HWND, png: Vec<u8>, step: Option<&TextStep>, since: Baseline, history: Record) -> Result<(), Problem> {
    show::progress("Reading text…");
    let cfg = settings::get();
    let (notice, kind) = copy_read(hwnd, move || ocr::vision(&png, &cfg), step, since, history, &|stage| show::progress(stage.says()))?;
    show::notify(notice, kind);
    Ok(())
}

/// [`ocr_png`], with what `read` recognises. Returns what to say.
fn copy_read(hwnd: HWND, read: impl FnOnce() -> Result<String, Problem> + Send + 'static, step: Option<&TextStep>, since: Baseline, history: Record, say: &dyn Fn(Stage)) -> Result<(Problem, Kind), Problem> {
    let raw = background(read)?;
    if raw.is_empty() {
        return Ok(("No text found in image".into(), Kind::Hint));
    }
    log!("OCR: {} chars", raw.chars().count());
    let copy = |what, text, origin| deliver(hwnd, Request { what, content: Content::plain(text, origin), to: To::Copy, since, history });
    let copy_raw = |raw| copy("Text from the screen", raw, Origin::Screen);
    let Some(step) = step else { return Ok(copy_raw(raw).notice("Text copied")) };
    let (run, text) = (step.run.clone(), raw.clone());
    match steps::on_worker(say, move |x| run(&text, x)) {
        Ok(Change::Unchanged) => Ok(copy_raw(raw).notice(format!("Text copied\n{}", step.words.unchanged))),
        Ok(Change::Changed(new)) => Ok(copy(step.words.result, new, Origin::Cleaned).notice(format!("Text copied\n{}", step.words.done))),
        Err(e) => Err(raw_fallback(e, copy_raw(raw))),
    }
}

/// The text as it was read went out instead: like this.
fn raw_fallback(error: Problem, raw: Outcome) -> Problem {
    match raw {
        Outcome::Copied(Why::CopyRequested) => error.followed_by("The raw text was copied."),
        // One button only: the error's own becomes words.
        Outcome::Held(id, _) => Problem::new(error.to_string(), Button::CopyHeld(id)).followed_by("The raw text is ready to copy."),
        _ => error.followed_by("Failed to copy the raw text."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::messages::Page;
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
    fn read(text: &'static str, clean: Option<&TextStep>, since: Baseline) -> Result<(Problem, Kind), Problem> {
        copy_read(TRAY, move || Ok(text.into()), clean, since, Record::History, &|_| {})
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
        assert_eq!(e.text, format!("{CUT_OFF}. The raw text was copied."));
        assert_eq!(fake::text().as_deref(), Some("um one"));
        // Something else was copied meanwhile: then it's kept for its button.
        let since = Baseline::now();
        let had = mine();
        let e = read("um one", Some(&cut_off()), since).unwrap_err();
        assert!(e.text.ends_with("The raw text is ready to copy."), "{e}");
        assert_eq!(fake::on_clipboard(), had);
        let Some(Button::CopyHeld(id)) = e.button else { panic!() };
        held::copy(TRAY, id, Baseline::now()).unwrap();
        assert_eq!(fake::text().as_deref(), Some("um one"));
    }

    #[test]
    fn an_image_that_cannot_be_read_leaves_the_clipboard() {
        let had = mine();
        assert_eq!(copy_read(TRAY, || Err("HTTP 500".into()), None, Baseline::now(), Record::History, &|_| {}), Err("HTTP 500".into()));
        assert_eq!(read("", None, Baseline::now()).unwrap(), ("No text found in image".into(), Kind::Hint));
        assert_eq!(fake::on_clipboard(), had);
    }

    #[test]
    fn the_raw_text_s_fate_keeps_the_error_s_guidance() {
        let e = || Problem::new("No key.", Button::Settings(Page::Refinement));
        let copied = raw_fallback(e(), Outcome::Copied(Why::CopyRequested));
        assert_eq!((copied.button, copied.text.as_str()), (e().button, "No key. The raw text was copied."));
        let failed = raw_fallback(e(), Outcome::Failed("x".into()));
        assert_eq!((failed.button, failed.text.as_str()), (e().button, "No key. Failed to copy the raw text."));
        let id = crate::base::notices::HeldId(7);
        let held = raw_fallback(e(), Outcome::Held(id, Why::NewerCopy));
        assert_eq!((held.button, held.text.as_str()), (Some(Button::CopyHeld(id)), "No key. See Settings → Text refinement. The raw text is ready to copy."));
    }
}
