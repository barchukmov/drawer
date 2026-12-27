//! The hotkey jobs besides the layout swap: cleanup, OCR and opening things.
//! Cleanup and OCR run on the UI thread; their slow network / model work goes
//! to a worker thread through `crate::background` while messages keep
//! flowing. Opening something waits for other programs (Explorer, a UAC
//! prompt, a new window), so it gets a thread of its own ([`launch`]).

use crate::base::notices::Problem;
use crate::platform::shell::LaunchOutcome;
use crate::actions::{self, Action, Ctx, How, Run};
use crate::settings::{self, Settings};
use crate::spotlight::{history, recent};
use crate::ui::{self, Kind};
use crate::{background, cleanup, clip, log, ocr, programs, pump_for, tools};
use crate::{PENDING_HOTKEY, WM_LAUNCH_FAILED};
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

/// Runs an action; a failure becomes a toast. `picked`: the search a launch
/// was picked from in the bar, counted once it has opened.
pub fn run(action: &'static Action, ctx: &Ctx, picked: Option<String>) {
    let job = match action.run {
        Run::Job(job) => job,
        Run::Launch(open) => {
            let c = *ctx;
            return launch(c.hwnd, action.id.into(), move || {
                let c = c; // all of it, so its Send counts
                let outcome = open(&c)?;
                if let Some(query) = picked {
                    record_open(&outcome, || record_pick(&query, &actions::item_id(action)));
                }
                Ok(outcome)
            });
        }
    };
    let t = Instant::now();
    let result = job(ctx);
    if matches!(action.how, How::Exclusive | How::Selection) {
        ui::set_busy(None); // else the busy icon is another job's
    }
    if let Err(e) = result {
        ui::notify(failed(action.id, t, e), Kind::Error);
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
fn failed(what: &str, since: Instant, e: Problem) -> Problem {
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

// The actions' entry points (see `actions::ALL`).

pub fn clean(c: &Ctx) -> Result<(), Problem> {
    clean_selection(c, &settings::get())
}

pub fn snip_text(c: &Ctx) -> Result<(), Problem> {
    snip_ocr(c.hwnd, false, &settings::get())
}

pub fn snip_text_clean(c: &Ctx) -> Result<(), Problem> {
    snip_ocr(c.hwnd, true, &settings::get())
}

/// A rectangle or a window of the screen, as a picture on the clipboard.
pub fn screenshot(c: &Ctx) -> Result<(), Problem> {
    let Some(shot) = snip("Drag a region, or Ctrl+click a window…")? else { return Ok(()) };
    let formats = [(clip::register("PNG"), shot.png()?), (CF_DIB, shot.dib())];
    if !clip::copy(c.hwnd, &formats) {
        return Err("Failed to copy to clipboard".into());
    }
    log!("captured {} × {}", shot.w, shot.h);
    ui::notify("Captured\nCopied", Kind::Info);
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

/// Cleans `text` with the configured engine, loading the local model first if needed.
fn clean_text(text: &str, cfg: &Settings) -> Result<String, Problem> {
    let t = Instant::now();
    let (text_owned, c) = (text.to_string(), cfg.clone());
    let cloud = cleanup::use_cloud(text, cfg);
    let out = if cloud {
        ui::progress("Cleaning up (cloud)…");
        background(move || cleanup::cloud(&text_owned, &c))?
    } else {
        let c2 = c.clone();
        if !background(move || cleanup::healthy(&c2)) {
            ui::progress("Loading the cleanup model…");
            let c3 = c.clone();
            background(move || cleanup::start_server(&c3))?;
        }
        ui::progress("Cleaning up…");
        background(move || cleanup::local(&text_owned, &c))?
    };
    log!("cleanup ({}) {} -> {} chars in {} ms", if cloud { "cloud" } else { "local" }, text.chars().count(), out.chars().count(), t.elapsed().as_millis());
    if out.is_empty() {
        return Err("Cleanup returned nothing. Text left unchanged.".into());
    }
    Ok(out)
}

/// Copies the selection, cleans it and pastes it back over the selection.
fn clean_selection(c: &Ctx, cfg: &Settings) -> Result<(), Problem> {
    crate::wait_for_target(c)?;
    let Some((text, _)) = crate::copy_selection(c)?.filter(|(t, line)| !line && !t.trim().is_empty()) else {
        ui::notify("Nothing is selected", Kind::Hint);
        return Ok(());
    };
    crate::require_target(c.target)?;
    let cleaned = clean_text(&text, cfg)?;
    if cleaned == text {
        ui::notify("Already clean\nNothing was changed", Kind::Info);
        return Ok(());
    }
    let lcid = if cleanup::has_hebrew(&cleaned) { 0x040D } else { 0x0409 };
    crate::paste_text(c.hwnd, c.target, &cleaned, lcid, cfg)?;
    // Pasting borrowed the clipboard and gave it back: now it's a copy, too.
    let copied = clip::set_text(c.hwnd, &cleaned);
    ui::notify(if copied { "Cleaned up\nCopied to clipboard" } else { "Cleaned up\nFailed to copy to clipboard" }, Kind::Info);
    Ok(())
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

fn snip_ocr(hwnd: HWND, clean: bool, cfg: &Settings) -> Result<(), Problem> {
    ocr::require_key(cfg)?;
    let Some(shot) = snip("Select a region…")? else { return Ok(()) };
    ocr_png(hwnd, shot.png()?, clean, cfg)
}

fn raw_fallback(error: Problem, copied: bool) -> Problem {
    error.followed_by(if copied { "The raw text was copied." } else { "Failed to copy the raw text." })
}

/// Reads the text in an image, puts it on the clipboard and says so.
pub fn ocr_png(hwnd: HWND, png: Vec<u8>, clean: bool, cfg: &Settings) -> Result<(), Problem> {
    ui::progress("Reading text…");
    let c = cfg.clone();
    let text = background(move || ocr::vision(&png, &c))?;
    if text.is_empty() {
        ui::notify("No text found in image", Kind::Hint);
        return Ok(());
    }
    log!("OCR: {} chars", text.chars().count());
    let text = if clean {
        match clean_text(&text, cfg) {
            Ok(t) => t,
            Err(e) => return Err(raw_fallback(e, clip::set_text(hwnd, &text))),
        }
    } else {
        text
    };
    if !clip::set_text(hwnd, &text) {
        return Err("Failed to copy to clipboard".into());
    }
    ui::notify(if clean { "Text copied\nCleaned up" } else { "Text copied" }, Kind::Info);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_copy_outcome_preserves_the_cleanup_button() {
        use crate::base::{messages::Page, notices::Button};
        let e = cleanup::cloud("hello", &Settings::default()).unwrap_err();
        for copied in [true, false] {
            let error = raw_fallback(e.clone(), copied);
            assert_eq!(error.button, Some(Button::Settings(Page::Refinement)));
            assert!(error.text.contains(if copied { "was copied" } else { "Failed to copy" }));
        }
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
