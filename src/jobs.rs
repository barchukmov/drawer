//! The hotkey jobs besides the layout swap: text steps on the selection, OCR
//! and opening things. The first two run on the UI thread; their slow network
//! and model work goes to a worker thread while messages keep flowing, and
//! what comes of it to the user through `core::delivery`. Opening something waits for other programs (Explorer, a UAC
//! prompt, a new window), so it gets a thread of its own ([`launch`]).

use crate::base::messages::WM_LAUNCH_FAILED;
use crate::base::notices::{Button, Problem};
use crate::platform::shell::LaunchOutcome;
use crate::core::commands::{Ctx, Global, How, Run};
use crate::core::content::{Content, Origin};
use crate::core::delivery::{self, deliver, Baseline, Outcome, Record, Request, To, Why};
use crate::core::text::{Change, Stage, TextStep};
use crate::core::{selection, steps};
use crate::settings;
use crate::spotlight::{history, recent};
use crate::ui::{self, Kind};
use crate::{background, clip, log, ocr, programs, pump_for, tools};
use crate::PENDING_HOTKEY;
use std::cell::Cell;
use std::sync::Mutex;
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// How long a launch's thread stays around after opening something. The shell
/// may still be talking to the program (DDE), and that needs the thread.
const LINGER_MS: u64 = 2000;
/// The clipboard format of a device-independent bitmap.
const CF_DIB: u32 = 8;

thread_local! {
    /// While a job waits on the user (the snip): the window it's for.
    static WAITING: Cell<Option<HWND>> = const { Cell::new(None) };
    static CANCEL_WAIT: Cell<bool> = const { Cell::new(false) };
}

/// What went wrong in launches, for the UI thread to show: toasts and the
/// tray icon belong to it.
static FAILURES: Mutex<Vec<Problem>> = Mutex::new(Vec::new());

/// While a job waits on the user (the snip), the window that was in front
/// before: another hotkey then cancels the wait instead of being dropped.
pub fn waiting_for_user() -> Option<HWND> {
    WAITING.get()
}

/// Cancels the snip for a launch, which doesn't wait for it to be gone.
pub fn cancel_wait() {
    CANCEL_WAIT.set(true);
}

/// Runs a global command; a failure becomes a toast. `picked`: the search a
/// launch was picked from in the bar, counted once it has opened.
pub fn run(command: Global, ctx: &Ctx, picked: Option<String>) {
    let Global { meta, how, run } = command;
    let job = match run {
        Run::Job(job) => job,
        Run::Launch(open) => {
            let c = *ctx;
            return launch(c.hwnd, meta.id.clone(), move || {
                let c = c; // all of it, so its Send counts
                let outcome = open(&c)?;
                if let Some(query) = picked {
                    record_open(&outcome, || record_pick(&query, &meta.id));
                }
                Ok(outcome)
            });
        }
    };
    let t = Instant::now();
    let result = job(ctx);
    if matches!(how, How::Exclusive | How::Selection) {
        ui::set_busy(None); // else the busy icon is another job's
    }
    if let Err(e) = result {
        ui::notify(failed(&meta.id, t, e), Kind::Error);
    }
}

/// Counts a pick, only if it opened something: declined or failed, it's none.
pub fn record_open(outcome: &LaunchOutcome, record: impl FnOnce()) {
    if *outcome == LaunchOutcome::Opened {
        record();
    }
}

/// An item picked for this search: it ranks higher, and the search is one of
/// the recent ones. Either process may write those files, in turn.
pub fn record_pick(query: &str, id: &str) {
    history::record(query, id);
    recent::remember(query);
}

/// An action's or a launch's error, fit to show. It may name a file, a link or
/// a saved item, so the log gets only what failed and after how long.
pub fn failed(what: &str, since: Instant, e: Problem) -> Problem {
    log!("{what} failed after {} ms", since.elapsed().as_millis());
    Problem { text: crate::base::redact::text(&e.text), ..e }
}

/// Opens something on its own thread, so shortcuts and the search bar keep
/// working meanwhile, however long it takes. `f` may use COM (Explorer, the
/// shell); `pump_for` in it pumps that thread's own messages, as an STA must.
/// An error comes back to the `tray` window as WM_LAUNCH_FAILED.
pub fn launch(tray: HWND, what: String, f: impl FnOnce() -> Result<LaunchOutcome, Problem> + Send + 'static) {
    let tray = tray as isize;
    let spawned = std::thread::Builder::new().name("launch".into()).spawn(move || {
        let t = Instant::now();
        let _com = crate::platform::com::ComApartment::enter();
        let error = match f() {
            Ok(LaunchOutcome::Opened) => return pump_for(LINGER_MS),
            Ok(LaunchOutcome::Declined) => return,
            Ok(LaunchOutcome::Failed(e)) => e.into(),
            Err(e) => e,
        };
        let e = failed(&what, t, error);
        FAILURES.lock().unwrap_or_else(|p| p.into_inner()).push(e);
        unsafe { PostMessageW(tray as HWND, WM_LAUNCH_FAILED, 0, 0) };
    });
    if let Err(e) = spawned {
        ui::notify(&format!("Could not start: {e}"), Kind::Error);
    }
}

/// [`launch`] for the windowed processes (search bar, clipboard): the result
/// comes back through the receiver, for the window to act on. Never call the
/// shell on a GPUI thread: starting a Store app pumps its messages, GPUI then
/// runs a task inside the update that is waiting, and the process aborts.
pub fn launch_then(what: String, f: impl FnOnce() -> LaunchOutcome + Send + 'static) -> futures::channel::oneshot::Receiver<LaunchOutcome> {
    let (tx, rx) = futures::channel::oneshot::channel();
    // If the thread can't start, `tx` is dropped and the receiver says so.
    let _ = std::thread::Builder::new().name("launch".into()).spawn(move || {
        let t = Instant::now();
        let _com = crate::platform::com::ComApartment::enter();
        let outcome = match f() {
            LaunchOutcome::Failed(e) => LaunchOutcome::Failed(failed(&what, t, e.into()).text),
            other => other,
        };
        let opened = outcome == LaunchOutcome::Opened;
        let _ = tx.send(outcome);
        if opened {
            pump_for(LINGER_MS);
        }
    });
    rx
}

/// What a [`launch_then`] receiver gave, as one result.
pub fn launched(r: Result<LaunchOutcome, futures::channel::oneshot::Canceled>) -> LaunchOutcome {
    r.unwrap_or_else(|_| LaunchOutcome::Failed("Could not start a thread to open it.".into()))
}

/// On WM_LAUNCH_FAILED. Leaves the tray icon alone: it may be another job's.
pub fn show_failures() {
    let errors = std::mem::take(&mut *FAILURES.lock().unwrap_or_else(|p| p.into_inner()));
    if let Some(error) = errors.into_iter().reduce(|mut first, next| {
        first.text.push(' ');
        first.text.push_str(&next.text);
        first.button = first.button.or(next.button);
        first
    }) {
        ui::notify(error, Kind::Error);
    }
}

// The actions' entry points (see `actions`).

pub fn clean(c: &Ctx) -> Result<(), Problem> {
    let (notice, kind) = on_selection(c, steps::clean_up(), &show)?;
    ui::notify(notice, kind);
    Ok(())
}

pub fn snip_text(c: &Ctx) -> Result<(), Problem> {
    snip_ocr(c.hwnd, None)
}

pub fn snip_text_clean(c: &Ctx) -> Result<(), Problem> {
    snip_ocr(c.hwnd, Some(steps::clean_up()))
}

/// A rectangle or a window of the screen, as a picture on the clipboard.
pub fn screenshot(c: &Ctx) -> Result<(), Problem> {
    let since = Baseline::now();
    let Some(shot) = snip("Drag a region, or Ctrl+click a window…")? else { return Ok(()) };
    let formats = vec![(clip::register("PNG"), shot.png()?), (CF_DIB, shot.dib())];
    log!("captured {} × {}", shot.w, shot.h);
    let (notice, kind) = delivery::copy(c.hwnd, "Screenshot", formats, true, since, Record::History).notice("Captured\nCopied");
    ui::notify(notice, kind);
    Ok(())
}

pub fn terminal(c: &Ctx) -> Result<LaunchOutcome, Problem> {
    Ok(tools::open_terminal(c.target, &pump_for))
}

pub fn zed(c: &Ctx) -> Result<LaunchOutcome, Problem> {
    let exe = programs::ZED.find(&settings::get())?;
    Ok(tools::open_zed(c.target, &exe.to_string_lossy(), &pump_for))
}

pub fn seven_zip(c: &Ctx) -> Result<LaunchOutcome, Problem> {
    let exe = programs::SEVEN_ZIP.find(&settings::get())?;
    let n = tools::zip_or_extract(c.target, &exe.to_string_lossy())?;
    log!("7-Zip: {n} job(s) started");
    Ok(LaunchOutcome::Opened)
}

pub fn zoom_room(_: &Ctx) -> Result<LaunchOutcome, Problem> {
    Ok(crate::zoom::open_room())
}

pub fn search_bar(_: &Ctx) -> Result<(), Problem> {
    crate::spotlight::toggle().map_err(Into::into)
}

pub fn open_settings(_: &Ctx) -> Result<(), Problem> {
    crate::spotlight::settings(None).map_err(Into::into)
}

/// How far a step is.
fn show(stage: Stage) {
    ui::progress(stage.says());
}

/// Copies the selection, does the step to it, and pastes the result over it.
/// Returns what to say.
fn on_selection(c: &Ctx, step: &TextStep, say: &dyn Fn(Stage)) -> Result<(Problem, Kind), Problem> {
    let since = Baseline::now();
    selection::wait_for_target(c)?;
    let Some((text, _)) = selection::copy(c)?.filter(|(t, line)| !line && !t.trim().is_empty()) else {
        return Ok(("Nothing is selected".into(), Kind::Hint));
    };
    let (run, words) = (step.run.clone(), step.words);
    let new = match steps::on_worker(say, move |x| run(&text, x))? {
        Change::Unchanged => return Ok((format!("{}\nNothing was changed", words.unchanged).into(), Kind::Info)),
        Change::Changed(new) => new,
    };
    let outcome = deliver(c.hwnd, Request { what: words.result, content: Content::plain(new, Origin::Cleaned), to: To::Replace(c.into()), since, history: Record::History });
    let copied = outcome == Outcome::Pasted { on_clipboard: true };
    Ok(outcome.notice(format!("{}{}", words.done, if copied { "\nCopied to clipboard" } else { "" })))
}

/// drawer's snip overlay. None = cancelled, or replaced by another shortcut.
/// `busy` is what the tray icon says meanwhile.
fn snip(busy: &str) -> Result<Option<crate::snip::Snip>, String> {
    ui::set_busy(Some(busy));
    CANCEL_WAIT.set(false);
    WAITING.set(Some(unsafe { GetForegroundWindow() }));
    let cancelled = || CANCEL_WAIT.get() || PENDING_HOTKEY.get().0 != 0;
    let r = crate::snip::select(cancelled);
    WAITING.set(None);
    if cancelled() {
        log!("snip cancelled by another shortcut");
    }
    r
}

fn snip_ocr(hwnd: HWND, clean: Option<&TextStep>) -> Result<(), Problem> {
    let since = Baseline::now();
    ocr::require_key(&settings::get())?;
    let Some(shot) = snip("Select a region…")? else { return Ok(()) };
    ocr_png(hwnd, shot.png()?, clean, since)
}

/// Reads the text in an image, puts it on the clipboard and says so. `clean`:
/// what's done to it before. `since`: when the user asked.
pub fn ocr_png(hwnd: HWND, png: Vec<u8>, clean: Option<&TextStep>, since: Baseline) -> Result<(), Problem> {
    ui::progress("Reading text…");
    let cfg = settings::get();
    let (notice, kind) = copy_read(hwnd, move || ocr::vision(&png, &cfg), clean, since, &show)?;
    ui::notify(notice, kind);
    Ok(())
}

/// [`ocr_png`], with what `read` recognises. Returns what to say.
fn copy_read(hwnd: HWND, read: impl FnOnce() -> Result<String, Problem> + Send + 'static, clean: Option<&TextStep>, since: Baseline, say: &dyn Fn(Stage)) -> Result<(Problem, Kind), Problem> {
    let raw = background(read)?;
    if raw.is_empty() {
        return Ok(("No text found in image".into(), Kind::Hint));
    }
    log!("OCR: {} chars", raw.chars().count());
    let copy = |what, text, origin| deliver(hwnd, Request { what, content: Content::plain(text, origin), to: To::Copy, since, history: Record::History });
    let copy_raw = |raw| copy("Text from the screen", raw, Origin::Screen);
    let Some(step) = clean else { return Ok(copy_raw(raw).notice("Text copied")) };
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
    use crate::core::held;
    use crate::core::steps::tests::{cleans_to, cut_off, CUT_OFF};
    use crate::platform::fake::{self, EDITOR, OTHER, TRAY};

    const CTX: Ctx = Ctx { hwnd: TRAY, target: EDITOR, vk: 0 };

    /// What the user had copied before.
    fn mine() -> Vec<(u32, Vec<u8>)> {
        let had = vec![(clip::CF_UNICODETEXT, clip::utf16("mine")), (clip::register("HTML Format"), b"<b>mine".to_vec())];
        fake::copies_formats(OTHER, had.clone(), false);
        had
    }

    /// The step on this selection.
    fn select(text: &'static str, step: &TextStep) -> Result<(Problem, Kind), Problem> {
        fake::answer_copy(move || fake::copies(EDITOR, text));
        on_selection(&CTX, step, &|_| {})
    }

    fn pastes() -> usize {
        fake::pressed(b'V' as u16)
    }

    // A clean-up of the selection.

    #[test]
    fn an_unchanged_selection_is_left_alone() {
        let had = mine();
        // The engine only knows bare line feeds: that's no change.
        for (text, answer) in [("One.\r\nTwo.", "One.\nTwo."), ("  One.\r\n\r\n", "One.")] {
            let (notice, kind) = select(text, &cleans_to(answer)).unwrap();
            assert_eq!((notice.text.as_str(), notice.button, kind), ("Already clean\nNothing was changed", None, Kind::Info));
            assert_eq!((fake::on_clipboard(), pastes()), (had.clone(), 0));
        }
        assert!(!held::any());
    }

    #[test]
    fn a_changed_selection_is_replaced() {
        mine();
        let (notice, kind) = select("  um one\r\ntwo\r\n", &cleans_to("One\ntwo.")).unwrap();
        assert_eq!((notice.text.as_str(), kind), ("Cleaned up\nCopied to clipboard", Kind::Info));
        let new = "  One\r\ntwo.\r\n";
        assert_eq!((fake::pasted(), fake::text().as_deref()), (vec![Some(new.into())], Some(new)));
    }

    #[test]
    fn a_failed_clean_up_leaves_the_selection_and_the_clipboard() {
        let had = mine();
        assert_eq!(select("um one", &cut_off()), Err(CUT_OFF.into()));
        assert_eq!((fake::on_clipboard(), pastes(), held::any()), (had, 0, false));
    }

    /// It counts from the shortcut, so also what was copied while the engine
    /// was at work.
    #[test]
    fn a_copy_made_during_the_clean_up_stays() {
        mine();
        let step = steps::find("test-shout").unwrap();
        fake::answer_copy(|| fake::copies(EDITOR, "one"));
        let copied = std::cell::Cell::new(false);
        let slow = TextStep { run: std::sync::Arc::new(|_, x| {
            (x.progress)(Stage::CleaningLocal);
            Ok(Change::Changed("ONE".into()))
        }), ..step.clone() };
        let (notice, _) = on_selection(&CTX, &slow, &|_| {
            copied.set(true);
            fake::copies(OTHER, "newer");
        }).unwrap();
        assert!(copied.get());
        assert_eq!((fake::pasted(), fake::text().as_deref()), (vec![Some("ONE".into())], Some("newer")));
        assert_eq!(notice.text, "Shouted"); // and not that it's copied
    }

    #[test]
    fn nothing_selected_is_only_said() {
        let had = mine();
        assert_eq!(select(" \r\n", steps::clean_up()).unwrap(), ("Nothing is selected".into(), Kind::Hint));
        assert_eq!((fake::on_clipboard(), pastes()), (had, 0));
    }

    /// Any step of the list works on a selection, by its entry alone.
    #[test]
    fn a_step_only_has_to_be_listed() {
        let shout = steps::find("test-shout").unwrap();
        assert_eq!(select("one", shout).unwrap().0.text, "Shouted\nCopied to clipboard");
        assert_eq!(fake::pasted(), [Some("ONE".into())]);
        assert_eq!(select("ONE", shout).unwrap().0.text, "Loud already\nNothing was changed");
        assert!(select("fail", shout).is_err());
        assert_eq!(pastes(), 1);
    }

    // The text in an image.

    /// The recogniser reads this.
    fn read(text: &'static str, clean: Option<&TextStep>, since: Baseline) -> Result<(Problem, Kind), Problem> {
        copy_read(TRAY, move || Ok(text.into()), clean, since, &|_| {})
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
        assert_eq!(copy_read(TRAY, || Err("HTTP 500".into()), None, Baseline::now(), &|_| {}), Err("HTTP 500".into()));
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

    /// A launch's error may name a saved item: the user sees it, the log doesn't.
    #[test]
    fn a_failed_launch_is_shown_but_its_text_is_not_logged() {
        crate::log::init();
        let what = format!("test launch {}", std::process::id());
        let error = format!("Could not open Secret plans {} (error 2).", std::process::id());
        let outcome = LaunchOutcome::Failed(error.clone());
        let done = launch_then(what.clone(), move || outcome);
        assert_eq!(launched(futures::executor::block_on(done)), LaunchOutcome::Failed(error));
        let log = std::env::current_exe().unwrap().with_file_name("drawer.log");
        let log = String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
        assert!(log.contains(&format!("{what} failed after ")));
        assert!(!log.contains("Secret plans"));
    }

    /// The same for a job, whose error may name a program's path.
    #[test]
    fn a_failed_job_s_text_is_not_logged() {
        crate::log::init();
        let what = format!("test job {}", std::process::id());
        let error = format!(r"Cleanup model not found: C:\Hidden folder {}\a.gguf.", std::process::id());
        assert_eq!(failed(&what, Instant::now(), error.clone().into()).text, error);
        let log = std::env::current_exe().unwrap().with_file_name("drawer.log");
        let log = String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
        assert!(log.contains(&format!("{what} failed after ")));
        assert!(!log.contains("Hidden folder"));
    }

    #[test]
    fn only_what_opened_is_a_pick() {
        let picks = |outcome| {
            let mut n = 0;
            record_open(&outcome, || n += 1);
            n
        };
        assert_eq!([LaunchOutcome::Opened, LaunchOutcome::Declined, LaunchOutcome::Failed("no".into())].map(picks), [1, 0, 0]);
    }

    #[test]
    fn launches_run_side_by_side_off_this_thread() {
        use windows_sys::Win32::System::Com::{CoGetApartmentType, APTTYPE_MAINSTA, APTTYPE_STA};
        let me = std::thread::current().id();
        let (tx, rx) = std::sync::mpsc::channel();
        // Each waits for the other, so this only ends if neither blocks.
        let both = std::sync::Arc::new(std::sync::Barrier::new(2));
        for _ in 0..2 {
            let (tx, both) = (tx.clone(), both.clone());
            launch(std::ptr::null_mut(), "test".into(), move || {
                both.wait();
                let (mut apt, mut q) = (-1, 0);
                unsafe { CoGetApartmentType(&mut apt, &mut q) };
                let _ = tx.send((std::thread::current().id(), apt));
                Ok(LaunchOutcome::Failed("failed".into()))
            });
        }
        for _ in 0..2 {
            let (id, apt) = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("a launch blocked");
            assert_ne!(id, me);
            assert!(apt == APTTYPE_STA || apt == APTTYPE_MAINSTA, "apartment {apt}");
        }
        // Both errors wait for the UI thread.
        let end = Instant::now() + std::time::Duration::from_secs(10);
        while FAILURES.lock().unwrap().len() < 2 && Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(std::mem::take(&mut *FAILURES.lock().unwrap()), [Problem::from("failed"), Problem::from("failed")]);
    }
}
