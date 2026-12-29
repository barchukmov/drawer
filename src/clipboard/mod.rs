//! What's copied: noticed, kept as the History's copies, and copied again.
//!
//! - `capture` notices copies, on a thread of the tray's process;
//! - `store` is the list and its files (`picture` scales the images, `hash` tells what was copied before);
//! - `imports` brings another program's over (`copyq`), on a thread of its own;
//! - `ui::history` shows it, with the dictations, and asks the tray ([`ask`])
//!   for anything that changes the list or the clipboard: the tray alone writes
//!   the list.

pub mod capture;
pub mod copyq;
mod hash;
mod imports;
pub mod picture;
pub mod store;

use crate::clip::Made;
pub use crate::base::messages::ClipboardVerb as Do;
use crate::base::messages::{changed, to_tray, List, Request, ToTray, MAX_WAITING, WM_CLIPBOARD_ASKED};
use crate::base::notices::{Kind as Toast, Problem};
use crate::base::show;
use crate::collections::{is_id, Change, Outcome, Owned, Policy as _, Refusal, Reply, Worker};
use crate::core::content::{web_address, Body, Content, Origin};
use crate::core::delivery::{self, deliver, Baseline, Record, To, Why};
use crate::core::formats::Formats;
use crate::core::steps;
use crate::core::text::{Stage, TextStep};
use crate::platform::wait::{background, receive};
use crate::saved_texts::{self, SavedId, SavedItem};
use crate::{features::read_text, settings};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;
use store::{Copied, Copies, Edit, Store};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

// One owner serializes capture and user edits; the tray never holds a store
// lock or does disk work inside a synchronous window message.
static HISTORY: Owned<Copies> = Owned::new();
/// What to say of what the history was asked for, on the tray's thread: toasts
/// are its own.
static NEWS: Mutex<Vec<(String, Toast)>> = Mutex::new(Vec::new());
static IMPORTS: imports::Imports = imports::Imports::new();
/// How long quitting waits for an import at most. Less than a Drawer that starts
/// meanwhile waits for this one to be gone (`update::wait_for_old`).
const QUIT_MS: u64 = 10_000;

thread_local! {
    /// What needs the clipboard, on the tray's thread, oldest first.
    static REQUESTS: RefCell<VecDeque<Waiting>> = const { RefCell::new(VecDeque::new()) };
}

/// In the tray, once: from here on, what's copied is kept.
pub fn start() {
    capture::start(capture::Keeper {
        open: || open_store().inspect_err(|why| crate::log!("could not open the copies: {why:?}")).is_ok(),
        wants: || settings::get().clip_history,
        keep: |copied, ours, app| {
            if let Err(why) = record(copied, ours, app) {
                crate::log!("could not save clipboard entry: {why:?}");
            }
        },
    });
}

/// Waits until it's open. If it can't be, what's asked of it later says why.
fn open_store() -> Result<(), Refusal> {
    HISTORY.open(store::dir(), Copies, || changed(List::Clipboard))?.wait().whole()
}

/// Where a copy came from. `ours`: as what Drawer put it there, if it did.
fn origin(ours: Option<Record>, app: impl FnOnce() -> String) -> Origin {
    match ours {
        Some(Record::Made(Made::Screen)) => Origin::Screen,
        Some(Record::Made(Made::Dictation)) => Origin::Dictation,
        Some(Record::Made(Made::Cleaned)) => Origin::Cleaned,
        Some(Record::History | Record::Kept | Record::Private) => store::DRAWER.into(),
        None => app().into(),
    }
}

/// Puts a copy in the history. For the thread that watches the clipboard.
fn record(new: Copied, ours: Option<Record>, app: impl FnOnce() -> String) -> Result<(), Refusal> {
    let from = origin(ours, app);
    // The limit once it's its turn: an import before it may have raised it.
    let add = |s: &mut Store| s.copied(new, from, settings::get().clipboard_limit());
    HISTORY.worker()?.change(add).wait().whole()
}

/// What the thread that watches the clipboard does with what's on it now, which
/// `app` put there if Drawer didn't.
#[cfg(test)]
pub(crate) fn notice(s: &mut Store, app: &str) {
    if let Some((new, ours)) = capture::to_keep(crate::platform::fake::TRAY) {
        s.copied(new, origin(ours, || app.into()), None).outcome.whole().unwrap();
    }
}

/// The tray can keep servicing messages while the store commits.
fn wait<T>(reply: Reply<T>) -> Result<T, String> {
    let outcome = receive(reply.into_receiver()).unwrap_or(Outcome::Refused(Refusal::Stopped));
    outcome.whole().map_err(|why| Copies::says(&why))
}

fn look<T: Send + 'static>(f: impl FnOnce(&Store) -> Result<T, Refusal> + Send + 'static) -> Result<T, String> {
    wait(HISTORY.worker().map_err(|why| Copies::says(&why))?.read(f))
}

fn change<T: Send + 'static>(f: impl FnOnce(&mut Store) -> Change<T> + Send + 'static) -> Result<T, String> {
    wait(HISTORY.worker().map_err(|why| Copies::says(&why))?.change(f))
}

/// A request that uses the clipboard, until no other job does.
pub struct Waiting {
    pub request: Request<Do>,
    /// The user's last copy as they asked.
    since: Baseline,
}

/// Acceptance only. A committed edit triggers a refresh; errors are shown by the tray.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    to_tray(&ToTray::Clipboard(Request { what, id: id.into() })).or_refused("That didn't work; the copy may be gone already.")
}

/// The synchronous message only queues a request. What uses the clipboard waits
/// for its turn here; what only changes the list goes to a thread of its own,
/// so it's done whatever job has the clipboard, and whatever waits for that.
/// Each entry is looked up in the list then, before anything is read or changed.
pub fn asked(tray: HWND, request: Request<Do>) -> bool {
    asked_of(&HISTORY, tray, request)
}

pub(crate) fn asked_of(history: &Owned<Copies>, tray: HWND, request: Request<Do>) -> bool {
    let edit = match request.what {
        Do::Pin => Edit::Pin,
        Do::Unpin => Edit::Unpin,
        Do::Remove => Edit::Remove,
        Do::Clear => Edit::Clear,
        Do::ImportCopyq => return valid(&request) && history.worker().is_ok_and(|w| start_import(tray, w.clone())),
        _ => {
            // Saved items are in a list of their own, not in the history.
            let without = matches!(request.what, Do::CopySaved | Do::CopySavedLink(_) | Do::StepSaved(_) | Do::CopyUrl);
            return valid(&request) && (without || history.worker().is_ok()) && queue(tray, Waiting { request, since: Baseline::now() });
        }
    };
    let tray = tray as usize;
    history.asked(Request { what: edit, id: request.id }, move |why| tell(tray as HWND, why, Toast::Error))
}

/// From any thread: the tray shows it as soon as it can.
pub(crate) fn tell(tray: HWND, text: String, kind: Toast) {
    NEWS.lock().unwrap_or_else(|p| p.into_inner()).push((text, kind));
    wake(tray);
}

/// In the tray, whatever else it's doing. Whether there was any.
pub fn show_news() -> bool {
    let news = std::mem::take(&mut *NEWS.lock().unwrap_or_else(|p| p.into_inner()));
    let any = !news.is_empty();
    news.into_iter().for_each(|(text, kind)| show::notify(text, kind));
    any
}

fn wake(tray: HWND) -> bool {
    unsafe { PostMessageW(tray, WM_CLIPBOARD_ASKED, 0, 0) != 0 }
}

/// Of what waits here. The history checks what it's asked for itself, and `run`
/// says if a saved item is gone, as that takes reading them.
fn valid(Request { what, id }: &Request<Do>) -> bool {
    let is_saved = || SavedId::parse(id).is_some();
    match what {
        Do::ImportCopyq => id.is_empty(),
        Do::CopySaved | Do::CopySavedLink(_) => is_saved(),
        Do::CopyUrl => web_address(id).is_some(),
        Do::Copy | Do::CopyPlain | Do::ReadImage => is_id(id),
        Do::Step(step) => step_of(step).is_ok() && is_id(id),
        Do::StepSaved(step) => step_of(step).is_ok() && is_saved(),
        Do::Pin | Do::Unpin | Do::Remove | Do::Clear => false,
    }
}

/// One that works on something kept.
fn step_of(id: &str) -> Result<&'static TextStep, &'static str> {
    steps::for_kept().map(|(s, _)| s).find(|s| s.meta.id == id).ok_or("There's no such command")
}

fn queue(tray: HWND, request: Waiting) -> bool {
    REQUESTS.with_borrow_mut(|queue| {
        if queue.len() >= MAX_WAITING || !wake(tray) {
            return false;
        }
        queue.push_back(request);
        true
    })
}

pub fn resume(hwnd: HWND) {
    if REQUESTS.with_borrow(|queue| !queue.is_empty()) {
        wake(hwnd);
    }
}

pub fn next_request() -> Option<Waiting> {
    REQUESTS.with_borrow_mut(VecDeque::pop_front)
}

/// In the tray: does what waited here. It uses the clipboard, so one at a time
/// with the other jobs that do.
pub fn run(hwnd: HWND, Waiting { request: Request { what, id }, since }: Waiting) -> Result<(), Problem> {
    let say = |stage: Stage| show::progress(stage.says());
    let notice = match what {
        Do::Pin | Do::Unpin | Do::Remove | Do::Clear | Do::ImportCopyq => return Err("That can't be done now.".into()), // it never waits here
        Do::Copy | Do::CopyPlain | Do::ReadImage => copy(hwnd, what, id, since)?,
        Do::CopyUrl => copy_url(hwnd, &id, since)?,
        Do::CopySaved => Some(copy_saved(hwnd, &saved(&id)?, since)?),
        Do::CopySavedLink(link) => {
            let item = saved(&id)?;
            saved_texts::same_link(&item, link)?;
            Some(copy_saved(hwnd, &item, since)?)
        }
        Do::Step(step) => {
            let content = look(move |s| Ok(s.get(&id).ok_or("That copy is gone.")?.content.clone()))?;
            step_on(hwnd, step_of(&step)?, content, false, since, &say)?
        }
        Do::StepSaved(step) => step_on(hwnd, step_of(&step)?, saved(&id)?.content(), true, since, &say)?,
    };
    if let Some((notice, kind)) = notice {
        show::notify(notice, kind);
    }
    Ok(())
}

/// Returns what's left to say.
fn copy(hwnd: HWND, what: Do, id: String, since: Baseline) -> Result<Option<(Problem, Toast)>, Problem> {
    enum Output { Formats(Formats), Ocr(Vec<u8>) }
    let (formats, id) = look(move |s| {
        let entry = s.get(&id).ok_or("That copy is gone.")?;
        // Plain text for images is OCR. Read the file on the store worker,
        // then release the worker before waiting for the network.
        match &entry.content.body {
            Body::Image(i) if matches!(what, Do::ReadImage | Do::CopyPlain) => {
                let png = std::fs::read(&i.png).map_err(|e| format!("Could not read the image: {e}"))?;
                return Ok((Output::Ocr(png), id));
            }
            _ if what == Do::ReadImage => return Err("There's no image to read.".into()),
            _ => {}
        }
        Ok((Output::Formats(entry.content.formats(what == Do::CopyPlain)?), id))
    })?;
    let formats = match formats {
        Output::Formats(formats) => formats,
        Output::Ocr(png) => return read_text::ocr_png(hwnd, png, None, since, Record::History).map(|()| None),
    };
    let notice = unless_copied(delivery::copy(hwnd, "Clipboard entry", formats, true, since, Record::Kept));
    if notice.is_none() {
        change(move |s| s.touch(&id))?;
    }
    Ok(notice)
}

/// What to say of something picked: nothing, if it's on the clipboard.
fn unless_copied(outcome: delivery::Outcome) -> Option<(Problem, Toast)> {
    (outcome != delivery::Outcome::Copied(Why::CopyRequested)).then(|| outcome.notice(""))
}

fn copy_url(hwnd: HWND, url: &str, since: Baseline) -> Result<Option<(Problem, Toast)>, Problem> {
    let url = web_address(url).ok_or("That's no web address")?;
    let content = Content::plain(url.into(), Origin::Unknown);
    Ok(unless_copied(deliver(hwnd, delivery::Request { what: "Web address", content, to: To::Pick, since, history: Record::History })))
}

fn saved(id: &str) -> Result<SavedItem, Problem> {
    let now = background(saved_texts::now)?;
    let item = SavedId::parse(id).and_then(|id| now.get(&id).cloned());
    Ok(item.filter(SavedItem::is_set).ok_or("That saved item is gone.")?)
}

/// Not a copy for any history: it has a place of its own, and may be a key.
/// Returns what to say.
fn copy_saved(hwnd: HWND, t: &SavedItem, since: Baseline) -> Result<(Problem, Toast), Problem> {
    let content = t.content();
    if let Body::Files(files) = &content.body {
        let paths = files.clone();
        if !background(move || paths.iter().any(|f| f.exists())) {
            let files: Vec<_> = files.iter().map(|f| f.to_string_lossy()).collect();
            return Err(format!("{} is gone.", files.join(", ")).into());
        }
    }
    let outcome = deliver(hwnd, delivery::Request { what: "Saved item", content, to: To::Pick, since, history: Record::Private });
    Ok(outcome.notice(format!("Copied\n{}", t.name)))
}

/// Copies what a step makes of something kept, which stays as it is. Nothing
/// is copied if the step fails, but for a picture: then the text as it was read
/// is. `private`: the result is, too. Returns what's left to say.
fn step_on(hwnd: HWND, step: &TextStep, content: Content, private: bool, since: Baseline, say: &dyn Fn(Stage)) -> Result<Option<(Problem, Toast)>, Problem> {
    if let Body::Image(i) = &content.body {
        let png = i.png.clone();
        let png = background(move || std::fs::read(png)).map_err(|e| format!("Could not read the image: {e}"))?;
        let history = if private { Record::Private } else { Record::History };
        return read_text::ocr_png(hwnd, png, Some(step), since, history).map(|()| None);
    }
    let run = step.clone();
    let content = Content { origin: Origin::Unknown, ..content }; // tells a changed one
    let content = steps::on_worker(say, move |x| run.on(&content, x))?;
    let changed = content.origin == Origin::Cleaned;
    let history = match (private, changed) {
        (true, _) => Record::Private,
        (false, true) => Record::History,
        (false, false) => Record::Kept, // the history has it
    };
    let done = if changed { step.words.done } else { step.words.unchanged };
    Ok(Some(deliver(hwnd, delivery::Request { what: step.words.result, content, to: To::Copy, since, history }).notice(format!("Text copied\n{done}"))))
}

/// Brings CopyQ's history over. False if it won't be done.
fn start_import(tray: HWND, history: Worker<Copies>) -> bool {
    let tray = tray as usize;
    IMPORTS.add(move |canceled| {
        let (text, kind) = match import_copyq(&history, canceled) {
            Ok(n) => (format!("Brought over {n} copies from CopyQ"), Toast::Info),
            Err(e) => {
                crate::log!("clipboard: ImportCopyq failed, or Drawer quit"); // `e` may name a file
                (e, Toast::Error)
            }
        };
        tell(tray as HWND, text, kind);
    })
}

/// Whether CopyQ's history is being brought over, so not the moment to restart
/// for an update.
pub fn importing() -> bool {
    IMPORTS.busy()
}

/// As the tray begins to quit: from here on nothing that's copied is kept, and
/// an import gives up, unless its copies are being saved already.
pub fn stop() {
    capture::stop();
    IMPORTS.stop();
}

/// Then waits for the import that ran, though not forever: one cut off leaves
/// the list as it was. Whether it's over.
pub fn finish_imports() -> bool {
    IMPORTS.finish(QUIT_MS)
}

fn import_copyq(history: &Worker<Copies>, canceled: &dyn Fn() -> bool) -> Result<usize, String> {
    let exe = copyq::exe().ok_or("CopyQ isn't installed where Drawer looks for it.")?;
    bring_over(history, &exe, &store::dir().join("copyq"), copyq::EXPORT_TIME, canceled)
}

/// CopyQ's history, after ours. Keeps enough copies for all of it. Returns how
/// many there are. The list only changes once CopyQ handed all of it over.
fn bring_over(history: &Worker<Copies>, exe: &Path, dir: &Path, time: Duration, canceled: &dyn Fn() -> bool) -> Result<usize, String> {
    let items = copyq::items(exe, dir, time, canceled)?;
    let found = items.len();
    let n = history.change(move |s| s.import(items, "CopyQ", keep_at_least)).wait().whole().map_err(|why| Copies::says(&why))?;
    crate::log!("clipboard: {n} of CopyQ's {found} copies brought over");
    Ok(n)
}

/// Raises the limit if it's lower. One that can't be read stays: it keeps
/// everything.
fn keep_at_least(count: usize) -> Result<(), String> {
    if raised(&settings::get(), count).is_none() {
        return Ok(());
    }
    settings::edit(|cfg| {
        cfg.clip_keep = raised(cfg, count).unwrap_or(cfg.clip_keep);
        Ok(())
    })
    .map(|_| ())
}

/// The limit to have instead, to keep so many; None if it does.
fn raised(cfg: &settings::Settings, count: usize) -> Option<u32> {
    cfg.clipboard_limit().filter(|limit| count > *limit).map(|_| u32::try_from(count.div_ceil(100) * 100).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::notices::Button;
    use crate::clip;
    use crate::core::held;
    use crate::core::steps::tests::{cleans_to, cut_off, CUT_OFF};
    use crate::platform::fake::{self, OTHER, TRAY};
    use crate::platform::process::fake::LIMIT;
    use std::path::PathBuf;

    #[test]
    fn only_requests_about_our_ids() {
        let valid = |what: &Do, id: &str| valid(&Request { what: what.clone(), id: id.into() });
        for what in [Do::Copy, Do::CopyPlain, Do::ReadImage] {
            assert!(valid(&what, "1766400000000-3"));
            for bad in ["", "Address", r"..\..\x", "1 1"] {
                assert!(!valid(&what, bad), "{what:?} {bad}");
            }
        }
        assert!(valid(&Do::ImportCopyq, "") && !valid(&Do::ImportCopyq, "1-1"));
        assert!(valid(&Do::CopySaved, "1-1"));
        assert!(!valid(&Do::CopySaved, "Address") && !valid(&Do::CopySaved, ""));
        let link = Do::CopySavedLink(crate::base::messages::LinkMark::of("https://a.b"));
        assert!(valid(&link, "1-1") && !valid(&link, "Address"));
        assert!(valid(&Do::CopyUrl, "https://a.b/c"));
        for bad in ["", "a.b", "steam://run/1", "file:///C:/x", "https://a.b\r\nmore"] {
            assert!(!valid(&Do::CopyUrl, bad), "{bad}");
        }
        // Only steps that need no keyboard.
        for (step, ok) in [(steps::CLEAN, true), ("test-shout", true), ("action:layout-swap", false), ("nope", false)] {
            assert_eq!((valid(&Do::Step(step.into()), "1-1"), valid(&Do::StepSaved(step.into()), "1-1")), (ok, ok), "{step}");
        }
        assert!(!valid(&Do::Step(steps::CLEAN.into()), "Address") && !valid(&Do::StepSaved(steps::CLEAN.into()), "Address"));
        // No history is open here: all of these need it.
        for (what, id) in [(Do::Clear, ""), (Do::Pin, "1-1"), (Do::Unpin, "1-1"), (Do::Remove, "1-1"), (Do::Copy, "1-1"), (Do::Step(steps::CLEAN.into()), "1-1"), (Do::ImportCopyq, "")] {
            assert!(!asked(std::ptr::null_mut(), Request { what, id: id.into() }));
        }
    }

    #[test]
    fn an_unreadable_limit_trims_nothing() {
        let dir = std::env::temp_dir().join(format!("drawer-test-clip-unread-limit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Store::open(dir.clone(), Copies).unwrap();
        let text = |t: &str| Copied::Text { text: t.into(), html: None, rtf: None };
        s.import((0..600).map(|i| text(&i.to_string())).collect(), "X", |_| Ok(())).outcome.whole().unwrap();
        let ini = dir.join("drawer.ini");
        let mut add = |line: &str, new: &str| {
            std::fs::write(&ini, line).unwrap();
            s.copied(text(new), "X".into(), settings::load_at(&ini).clipboard_limit()).outcome.whole().unwrap();
            s.entries().len()
        };
        // Not the default 500, which stands in for it.
        assert_eq!(add("clipboard_keep=1,000", "a"), 601);
        assert_eq!(add("clipboard_keep=10", "b"), 10);
        drop(s);

        // What an import needs is asked of a known limit only.
        let raise = |line: &str, count: usize| {
            std::fs::write(&ini, line).unwrap();
            raised(&settings::load_at(&ini), count)
        };
        assert_eq!([500, 501, 600, 601].map(|n| raise("clipboard_keep=500", n)), [None, Some(600), Some(600), Some(700)]);
        assert_eq!([raise("clipboard_keep=1,000", 5000), raise("clipboard_keep=5000", 5000)], [None, None]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_edit_is_told_and_the_window_keeps_what_it_shows() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = Temp(std::env::temp_dir().join(format!("drawer-test-clip-failed-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&t.0);
        let (history, (tell, told)) = (Owned::new(), std::sync::mpsc::channel());
        history.open(t.0.clone(), Copies, move || tell.send(()).unwrap()).unwrap().wait().whole().unwrap();
        let w = history.worker().unwrap();
        w.change(|s| s.copied(Copied::Text { text: "a".into(), html: None, rtf: None }, "Zed".into(), None)).wait().whole().unwrap();
        told.recv().unwrap();
        let before = store::read(&t.0).unwrap();
        let ask = |what| {
            let (tx, rx) = std::sync::mpsc::channel();
            assert!(history.asked(Request { what, id: before[0].id.clone() }, move |why| tx.send(why).unwrap()));
            rx.recv().ok()
        };
        let held = std::fs::File::options().read(true).share_mode(1).open(t.0.join("history.jsonl")).unwrap();
        for what in [Edit::Pin, Edit::Remove] {
            assert!(ask(what).unwrap().starts_with("Could not save the copies"));
        }
        w.read(|_| Ok(())).wait().whole().unwrap();
        assert!(told.try_recv().is_err() && store::read(&t.0).unwrap() == before);
        drop(held);
        assert_eq!(ask(Edit::Pin), None);
        told.recv().unwrap();
        assert!(store::read(&t.0).unwrap()[0].pinned);
    }

    #[test]
    fn only_so_many_wait() {
        // Without a window, the messages go to this thread, which ends.
        let here = std::ptr::null_mut();
        let copy = |id: &str| Waiting { request: Request { what: Do::Copy, id: id.into() }, since: Baseline::now() };
        for i in 0..MAX_WAITING {
            assert!(queue(here, copy(&i.to_string())));
        }
        assert!(!queue(here, copy("more")));
        assert_eq!(next_request().unwrap().request.id, "0");
        assert!(queue(here, copy("more")));
    }

    #[test]
    fn an_import_that_fails_leaves_the_list_as_it_was() {
        let t = Temp(std::env::temp_dir().join(format!("drawer-test-bring-over-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&t.0);
        let history = Owned::new();
        history.open(t.0.clone(), Copies, || {}).unwrap().wait().whole().unwrap();
        let w = history.worker().unwrap();
        for text in ["one", "ours"] {
            w.change(move |s| s.copied(Copied::Text { text: text.into(), html: None, rtf: None }, "Zed".into(), None)).wait().whole().unwrap();
        }
        let tool = copyq::tests::fake_copyq_in("copyq-import");
        let import = |time, canceled: &dyn Fn() -> bool| bring_over(w, &tool.exe(), &t.0.join("copyq"), time, canceled);
        // All that's there but the locks.
        let files = || {
            let paths = std::fs::read_dir(&t.0).unwrap().map(|f| f.unwrap().path()).filter(|p| p.extension().is_none_or(|e| e != "lock"));
            let mut all: Vec<_> = paths.map(|p| (p.clone(), std::fs::read(p).unwrap())).collect();
            all.sort();
            all
        };
        let (before, on_disk) = (store::read(&t.0).unwrap(), files());
        assert_eq!(before.len(), 2);
        tool.hang_at(1);
        assert_eq!(import(LIMIT * 2, &|| tool.hangs()), Err("Canceled".into()));
        assert_eq!(import(Duration::ZERO, &|| false), Err("CopyQ took too long".into()));
        assert!(import(LIMIT, &|| true).is_err());
        assert_eq!(files(), on_disk);
        // Then only what's new, after ours.
        assert_eq!(import(LIMIT, &|| false), Ok(1));
        let after = store::read(&t.0).unwrap();
        assert_eq!((&after[..2], after.len()), (&before[..], 3));
    }

    // What a command on an entry or a saved item leaves on the clipboard.

    fn is_private() -> bool {
        fake::has(clip::register("ExcludeClipboardContentFromMonitorProcessing")) && clip::restored() == clip::seq()
    }

    fn long(start: &str) -> String {
        format!("{start}\r\n{}", "ש".repeat(16 << 10))
    }

    #[test]
    fn a_step_on_an_entry_copies_what_it_makes_of_all_of_it() {
        let (shout, dir) = (step_of("test-shout").unwrap(), std::env::temp_dir().join(format!("drawer-test-clip-steps-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir);
        let _t = Temp(dir.clone());
        let mut store = Store::open(dir, Copies).unwrap();
        for (step, text, result) in [
            (cleans_to("One.\nTwo."), "One.\r\nTwo.".to_string(), Ok(("One.\r\nTwo.".to_string(), "Text copied\nAlready clean"))),
            (cleans_to("One.\nTwo."), "um one\r\ntwo".into(), Ok(("One.\r\nTwo.".into(), "Text copied\nCleaned up"))),
            (cut_off(), "um one".into(), Err(CUT_OFF)),
            (shout.clone(), long("ONE"), Ok((long("ONE"), "Text copied\nLoud already"))),
            (shout.clone(), long("one"), Ok((long("ONE"), "Text copied\nShouted"))),
            (shout.clone(), long("fail"), Err("It didn't work")),
        ] {
            store.copied(Copied::Text { text: text.clone(), html: Some(b"<b>".to_vec()), rtf: None }, "Zed".into(), Some(100)).outcome.whole().unwrap();
            let id = store::read(store.dir()).unwrap()[0].id.clone();
            let entry = store.get(&id).unwrap().clone();
            fake::copies(OTHER, "mine");
            // get, clean, deliver
            let content = store.get(&id).unwrap().content.clone();
            let done = step_on(TRAY, &step, content, false, Baseline::now(), &|_| {});
            match result {
                Ok((copied, says)) => {
                    assert_eq!(done, Ok(Some((says.into(), Toast::Info))));
                    assert!(fake::text() == Some(copied) && !is_private());
                    // Without the formatting, which is the other text's.
                    assert!(!fake::has(clip::register("HTML Format")));
                }
                Err(e) => {
                    assert_eq!(done, Err(e.into()));
                    assert_eq!(fake::text().as_deref(), Some("mine"));
                }
            }
            assert_eq!(store.get(&id), Some(&entry));
            assert_eq!(entry.content.text().unwrap().unwrap(), text);
        }
        assert_eq!(fake::pressed(b'V' as u16), 0);
    }

    #[test]
    fn a_step_s_result_waits_for_its_button_after_a_newer_copy() {
        let since = Baseline::now();
        fake::copies(OTHER, "newer");
        let (notice, _) = step_on(TRAY, step_of("test-shout").unwrap(), Content::plain("one".into(), Origin::Unknown), false, since, &|_| {}).unwrap().unwrap();
        assert_eq!(fake::text().as_deref(), Some("newer"));
        let Some(Button::CopyHeld(id)) = notice.button else { panic!() };
        assert_eq!(held::copy(TRAY, id, Baseline::now()), Ok("Shouted text"));
        assert_eq!(fake::text().as_deref(), Some("ONE"));
    }

    #[test]
    fn a_saved_item_stays_private_and_out_of_the_history() {
        let item = saved_texts::tests::items(&[("Key", "um one")]).remove(0);
        fake::copies(OTHER, "mine");
        assert_eq!(copy_saved(TRAY, &item, Baseline::now()).unwrap().0.text, "Copied\nKey");
        assert!(fake::text().as_deref() == Some("um one") && is_private());
        for (answer, copied) in [("um one", "um one"), ("One.", "One.")] {
            step_on(TRAY, &cleans_to(answer), item.content(), true, Baseline::now(), &|_| {}).unwrap();
            assert!(fake::text().as_deref() == Some(copied) && is_private(), "{copied}");
        }
        fake::copies(OTHER, "mine");
        assert_eq!(step_on(TRAY, &cut_off(), item.content(), true, Baseline::now(), &|_| {}), Err(CUT_OFF.into()));
        assert_eq!(fake::text().as_deref(), Some("mine"));
        // Also after it had to wait.
        let since = Baseline::now();
        fake::copies(OTHER, "newer");
        let (notice, _) = copy_saved(TRAY, &item, since).unwrap();
        assert!(!notice.text.contains("Key") && fake::text().as_deref() == Some("newer"));
        let Some(Button::CopyHeld(id)) = notice.button else { panic!() };
        held::copy(TRAY, id, Baseline::now()).unwrap();
        assert!(fake::text().as_deref() == Some("um one") && is_private());
    }

    #[test]
    fn a_web_address_is_copied_without_a_word() {
        let (since, copies) = (Baseline::now(), clip::user_copies());
        assert_eq!(copy_url(TRAY, " https://a.b/c ", since), Ok(None));
        assert!(fake::text().as_deref() == Some("https://a.b/c") && !is_private());
        assert!(copy_url(TRAY, "steam://run/1", since).is_err());
        // The user copied it, so an older job's result doesn't replace it.
        assert!(clip::user_copies() != copies);
        fake::copies(OTHER, "newer");
        let (notice, _) = copy_url(TRAY, "https://a.b", since).unwrap().unwrap();
        assert!(matches!(notice.button, Some(Button::CopyHeld(_))) && fake::text().as_deref() == Some("newer"));
    }

    // What an entry puts on the clipboard (`core::formats`).

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The content of an entry with its files in a folder of the test's.
    fn kept(name: &str, new: Copied) -> (Temp, Content) {
        let dir = std::env::temp_dir().join(format!("drawer-test-formats-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Temp(dir.clone()), store::write_to(new, dir).unwrap().content)
    }

    fn text_of(f: &Formats) -> String {
        assert_eq!(f[0].0, clip::CF_UNICODETEXT);
        clip::text_of(&f[0].1)
    }

    #[test]
    fn texts_whole_with_or_without_their_formatting() {
        for text in ["one\r\nשתיים".to_string(), format!("{}\r\nend", "ש".repeat(16 << 10))] {
            let (_t, c) = kept(&text.len().to_string(), Copied::Text { text: text.clone(), html: Some(b"<b>".to_vec()), rtf: None });
            let (all, plain) = (c.formats(false).unwrap(), c.formats(true).unwrap());
            assert_eq!((text_of(&all), text_of(&plain)), (text.clone(), text.clone()));
            assert_eq!(unless_copied(delivery::copy(TRAY, "Clipboard entry", all.clone(), true, Baseline::now(), Record::Kept)), None);
            assert!(fake::text() == Some(text) && fake::has(clip::register("HTML Format")));
            assert_eq!((&all[1..], plain.len()), (&[(clip::register("HTML Format"), b"<b>".to_vec())][..], 1));
        }
        let c = Content::plain("x".into(), Origin::Cleaned);
        assert_eq!(c.formats(false).unwrap(), c.formats(true).unwrap());
    }

    #[test]
    fn what_cannot_be_read_is_not_left_out() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_t, c) = kept("held", Copied::Text { text: "a".into(), html: Some(b"<b>".to_vec()), rtf: None });
        let Body::Text(t) = &c.body else { panic!() };
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(t.html.as_ref().unwrap()).unwrap();
        assert!(c.formats(false).is_err() && c.formats(true).is_ok());
        drop(held);
        assert_eq!(c.formats(false).unwrap().len(), 2);

        // a long text without its file isn't its start
        let (_t, c) = kept("gone", Copied::Text { text: "a".repeat(20_000), html: None, rtf: None });
        let Body::Text(t) = &c.body else { panic!() };
        std::fs::remove_file(t.full.as_ref().unwrap()).unwrap();
        assert!(c.formats(true).unwrap_err().starts_with("Could not read the text"));
    }

    #[test]
    fn files_and_images_as_formats() {
        let files = vec![r"C:\a b\ג.mov".to_string(), "D:\\".into()];
        let (_t, c) = kept("files", Copied::Files(files.clone()));
        let all = c.formats(false).unwrap();
        assert_eq!(all, [(capture::CF_HDROP, capture::drop_files(&files)), (clip::register("Preferred DropEffect"), vec![1, 0, 0, 0])]);
        assert_eq!(text_of(&c.formats(true).unwrap()), "C:\\a b\\ג.mov\r\nD:\\");

        let png = include_bytes!("../../assets/logo.png");
        let (_t, c) = kept("image", store::tests::picture_of(png));
        let all = c.formats(false).unwrap();
        assert_eq!(all[0], (clip::register("PNG"), png.to_vec()));
        assert_eq!(all[1], (capture::CF_DIB, picture::Picture::from_png(png).unwrap().to_dib()));
    }
}
