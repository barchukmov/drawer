//! What the shortcuts do besides the layout swap: text steps on the selection,
//! the snip and opening things. Only copying and pasting take a turn at the
//! clipboard and the keyboard (`core::desk`); a model or a service works beside
//! all else (`core::work`). Opening something waits for other programs
//! (Explorer, a UAC prompt, a new window), so it gets a thread of its own
//! ([`launch`]).

use crate::base::messages::WM_LAUNCH_FAILED;
use crate::base::notices::{Button, Problem};
use crate::platform::shell::LaunchOutcome;
use crate::core::commands::{Ctx, Global, How, Run};
use crate::core::content::{Content, Origin};
use crate::core::delivery::{self, deliver, Baseline, Outcome, Record, Request, To, Why};
use crate::core::text::{Change, Stage, TextStep, Words};
use crate::core::work;
pub use crate::core::work::failed;
use crate::core::{desk, selection, steps};
use crate::platform::window::in_front;
use crate::settings;
use crate::spotlight::{self, history, recent};
use crate::ui::{self, Kind};
use crate::platform::wait::{background, pump_for};
use crate::features::read_text;
use crate::{clip, log, ocr, programs, tools};
use std::sync::Mutex;
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// How long a launch's thread stays around after opening something. The shell
/// may still be talking to the program (DDE), and that needs the thread.
const LINGER_MS: u64 = 2000;
/// The clipboard format of a device-independent bitmap.
const CF_DIB: u32 = 8;

/// What went wrong in launches, for the UI thread to show: toasts and the
/// tray icon belong to it.
static FAILURES: Mutex<Vec<Problem>> = Mutex::new(Vec::new());

/// Runs a global command, at once or in its turn. `from_search`: picked in the
/// bar, so its window goes back in front first. `picked`: see
/// `actions::Asked`.
pub fn run_command(c: Global, ctx: &Ctx, from_search: bool, picked: Option<String>) {
    if !matches!(c.how, How::Exclusive | How::Selection) {
        return run(c, ctx, picked);
    }
    let ctx = *ctx;
    desk::take_soon(ctx.hwnd, &c.meta.id.clone(), move || {
        if from_search && !restore_target(ctx.target) && c.how == How::Selection {
            return ui::notify("Could not return to the original window. Selection left unchanged.", Kind::Error);
        }
        run(c, &ctx, picked);
    });
}

fn restore_target(target: HWND) -> bool {
    spotlight::give_focus_back(target) && in_front(target)
}

/// A failure becomes a toast. `picked`: the search a launch was picked from in
/// the bar, counted once it has opened.
pub(crate) fn run(command: Global, ctx: &Ctx, picked: Option<String>) {
    let Global { meta, run, .. } = command;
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
    if let Err(e) = job(ctx) {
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

/// Leaves the tray icon alone: it may be another job's. Whether there were any.
pub fn show_failures() -> bool {
    let errors = std::mem::take(&mut *FAILURES.lock().unwrap_or_else(|p| p.into_inner()));
    let error = errors.into_iter().reduce(|mut first, next| {
        first.text.push(' ');
        first.text.push_str(&next.text);
        first.button = first.button.or(next.button);
        first
    });
    let any = error.is_some();
    if let Some(error) = error {
        ui::notify(error, Kind::Error);
    }
    any
}

// The actions' entry points (see `actions`).

/// Copies the selection, and pastes over it what the clean-up makes of it. That
/// takes long: this returns once it has begun.
pub fn clean(c: &Ctx) -> Result<(), Problem> {
    let (c, step, since, started) = (*c, steps::clean_up(), Baseline::now(), Instant::now());
    // Twice over the same selection, it would be there twice.
    let what = format!("{} {}", step.meta.id, c.target as usize);
    if work::runs(&what) {
        ui::notify("Still cleaning up\nThe last text in this window isn't done yet", Kind::Hint);
        return Ok(());
    }
    let Some(text) = selected(&c)? else {
        ui::notify("Nothing is selected", Kind::Hint);
        return Ok(());
    };
    let of = text.clone();
    work::start(c.hwnd, what, Stage::CleaningLocal.says(), move |say| steps::run_on(say, |x| (step.run)(&of, x)), move |done| {
        desk::take(c.hwnd, &step.meta.id, move || {
            work::tell(&step.meta.id, started, done.and_then(|change| replace_selected(&c, &text, change, step.words, since)));
        });
    });
    Ok(())
}

pub fn snip_text(c: &Ctx) -> Result<(), Problem> {
    snip_ocr(c.hwnd, None)
}

pub fn snip_text_clean(c: &Ctx) -> Result<(), Problem> {
    snip_ocr(c.hwnd, Some(steps::clean_up().clone()))
}

/// A rectangle or a window of the screen, as a picture on the clipboard.
pub fn screenshot(c: &Ctx) -> Result<(), Problem> {
    let since = Baseline::now();
    let Some(shot) = snip("Select an area, or Ctrl+click a window…")? else { return Ok(()) };
    let png = shot.png()?;
    let cfg = settings::get();
    let file = cfg.screenshot_save.then(|| png.clone());
    let formats = vec![(clip::register("PNG"), png), (CF_DIB, shot.dib())];
    log!("captured {} × {}", shot.w, shot.h);
    let outcome = delivery::copy(c.hwnd, "Screenshot", formats, true, since, Record::History);
    let saved = file.map(|png| background(move || crate::snip::save(&png, settings::folder(&cfg.screenshot_folder))));
    let (notice, kind) = match saved {
        None => outcome.notice("Screenshot copied"),
        Some(Ok(path)) => outcome.notice(Problem::new("Screenshot copied and saved", Button::ShowFile(path))),
        Some(Err(e)) => {
            log!("could not save the capture");
            (outcome.notice("Screenshot copied").0.followed_by(&e), Kind::Error)
        }
    };
    ui::notify(notice, kind);
    Ok(())
}

pub fn terminal(c: &Ctx) -> Result<LaunchOutcome, Problem> {
    Ok(tools::open_terminal(c.target, settings::folder(&settings::get().terminal_folder), &pump_for))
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
    crate::zoom::open_room(&settings::get().zoom_room)
}

pub fn search_bar(_: &Ctx) -> Result<(), Problem> {
    crate::spotlight::toggle().map_err(Into::into)
}

pub fn open_settings(_: &Ctx) -> Result<(), Problem> {
    crate::spotlight::settings(None).map_err(Into::into)
}

/// None: there's no text selected.
fn selected(c: &Ctx) -> Result<Option<String>, Problem> {
    selection::wait_for_target(c)?;
    Ok(selection::copy(c)?.filter(|(t, line)| !line && !t.trim().is_empty()).map(|(t, _)| t))
}

/// Pastes what a step made of the selected `text` over it, and leaves it on the
/// clipboard. The user went on meanwhile: if something else is selected by now,
/// that stays, and the result is only copied. Returns what to say.
fn replace_selected(c: &Ctx, text: &str, change: Change, words: Words, since: Baseline) -> work::Told {
    let new = match change {
        Change::Unchanged => return Ok((format!("{}\nNothing was changed", words.unchanged).into(), Kind::Info)),
        Change::Changed(new) => new,
    };
    let moved_on = in_front(c.target) && !matches!(selected(c), Ok(Some(now)) if now == text);
    let to = if moved_on { To::Copy } else { To::Replace(c.into()) };
    let outcome = deliver(c.hwnd, Request { what: words.result, content: Content::plain(new, Origin::Cleaned), to, since, history: Record::History });
    let more = match outcome {
        Outcome::Copied(Why::CopyRequested) => return Ok((format!("{}\nCopied, not pasted: the selection changed", words.done).into(), Kind::Hint)),
        Outcome::Pasted { on_clipboard: true } => "\nCopied to clipboard",
        _ => "",
    };
    Ok(outcome.notice(format!("{}{more}", words.done)))
}

/// drawer's snip overlay. None = cancelled, or replaced by another shortcut.
/// `busy` is what the tray icon says meanwhile.
fn snip(busy: &str) -> Result<Option<crate::snip::Snip>, String> {
    ui::set_busy(Some(busy));
    let (r, cancelled) = desk::wait_for_user(|cancelled| crate::snip::select(cancelled));
    if cancelled {
        log!("snip cancelled by another shortcut");
    }
    r
}

fn snip_ocr(hwnd: HWND, clean: Option<TextStep>) -> Result<(), Problem> {
    let since = Baseline::now();
    ocr::require_key(&settings::get())?;
    let Some(shot) = snip("Select an area…")? else { return Ok(()) };
    read_text::ocr_png(hwnd, shot.png()?, clean, since, Record::History);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn select(text: &'static str, step: &TextStep) -> work::Told {
        fake::answer_copy(move || fake::copies(EDITOR, text));
        cleaned(step, || {})
    }

    /// `meanwhile` is what happens while it's worked on.
    fn cleaned(step: &TextStep, meanwhile: impl FnOnce()) -> work::Told {
        let since = Baseline::now();
        let Some(text) = selected(&CTX)? else { return Ok(("Nothing is selected".into(), Kind::Hint)) };
        meanwhile();
        let change = steps::run_on(&|_| {}, |x| (step.run)(&text, x))?;
        replace_selected(&CTX, &text, change, step.words, since)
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
        fake::answer_copy(|| fake::copies(EDITOR, "one"));
        let (notice, _) = cleaned(steps::find("test-shout").unwrap(), || fake::copies(OTHER, "newer")).unwrap();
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

    /// They didn't have to wait for it: what they selected since isn't replaced.
    #[test]
    fn another_selection_by_then_is_left_alone() {
        mine();
        fake::answer_copy(|| fake::copies(EDITOR, "one"));
        let went_on = || fake::answer_copy(|| fake::copies(EDITOR, "something else"));
        let (notice, _) = cleaned(steps::find("test-shout").unwrap(), went_on).unwrap();
        assert_eq!(notice.text, "Shouted\nCopied, not pasted: the selection changed");
        assert_eq!((pastes(), fake::text().as_deref()), (0, Some("ONE")));
    }

    #[test]
    fn a_selection_s_window_has_to_come_back() {
        let nowhere: HWND = std::ptr::null_mut();
        assert!(!restore_target(nowhere));
        assert!(delivery::paste_only(nowhere, nowhere, "marker", 0, &settings::Settings::default()).is_err());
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
