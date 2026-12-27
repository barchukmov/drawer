//! Clipboard history: everything copied, to find and copy again.
//!
//! - `capture` notices copies, on a thread of the tray's process;
//! - `store` is the list and its files (`picture` scales the images, `hash` tells what was copied before);
//! - `window` shows it, as the search window's Clipboard mode, and asks the tray ([`ask`]) for anything that changes the
//!   list or the clipboard: the tray alone writes the list.

pub mod capture;
pub mod copyq;
mod hash;
pub mod picture;
pub mod store;
pub mod window;

use crate::actions::Ctx;
pub use crate::base::messages::ClipboardVerb as Do;
use crate::base::messages::{to_tray, to_window, Mode, ToTray, ToWindow};
use crate::collections::{self, is_id, Change, Outcome, Policy as _, Refusal, Reply, Worker};
use crate::core::content::Body;
use crate::core::formats::Formats;
use crate::saved_texts::SavedText;
use crate::ui::{self, Kind as Toast};
use crate::{background, clip, settings, spotlight};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use store::{Copied, Copies, Edit, Store};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Starts the search window's process showing the clipboard history.
pub const SHOW: &str = "--show-clipboard";
/// How many requests may wait for their turn.
const MAX_WAITING: usize = 64;

// One owner serializes capture and user edits; the tray never holds a store
// lock or does disk work inside a synchronous window message.
static WORKER: OnceLock<Worker<Copies>> = OnceLock::new();
static REQUESTS: Mutex<VecDeque<Request>> = Mutex::new(VecDeque::new());
/// What didn't work of what the worker was asked for, to show on the tray's
/// thread: toasts are its own.
static PROBLEMS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Waits until it's open. If it can't be, what's asked of it later says why.
fn open_store() -> Result<(), Refusal> {
    let changed = || {
        to_window(&ToWindow::ClipboardChanged); // it may not be running
    };
    let (worker, opened) = Worker::start(store::dir(), Copies, changed)?;
    WORKER.set(worker).map_err(|_| "Clipboard history already started.")?;
    opened.wait().whole()
}

fn worker() -> Result<&'static Worker<Copies>, Refusal> {
    WORKER.get().ok_or("Clipboard history isn't available.".into())
}

/// Puts a copy in the history. For the thread that watches the clipboard.
fn record(new: Copied, app: String) -> Result<(), Refusal> {
    // The limit once it's its turn: an import before it may have raised it.
    let add = |s: &mut Store| s.copied(new, app, settings::get().clipboard_limit());
    worker()?.change(add).wait().whole()
}

/// The tray can keep servicing messages while the store commits.
fn wait<T>(reply: Reply<T>) -> Result<T, String> {
    let outcome = crate::receive(reply.into_receiver()).unwrap_or(Outcome::Refused(Refusal::Stopped));
    outcome.whole().map_err(said)
}

fn said(why: Refusal) -> String {
    why.about(&Copies::NAMES)
}

fn look<T: Send + 'static>(f: impl FnOnce(&Store) -> Result<T, Refusal> + Send + 'static) -> Result<T, String> {
    wait(worker().map_err(said)?.read(f))
}

fn change<T: Send + 'static>(f: impl FnOnce(&mut Store) -> Change<T> + Send + 'static) -> Result<T, String> {
    wait(worker().map_err(said)?.change(f))
}

/// Something to do with an entry, by id.
pub type Request = (Do, String);

/// Acceptance only. A committed edit triggers a refresh; errors are shown by the tray.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    to_tray(&ToTray::Clipboard { what, id: id.into() }).or_refused("That didn't work; the copy may be gone already.")
}

/// The synchronous message only queues a request: a change goes to the worker,
/// and what uses the clipboard waits for its turn here. Each entry is looked up
/// in the list then, before anything is read or changed.
pub fn asked(tray: HWND, what: Do, id: String) -> bool {
    let edit = match what {
        Do::Pin => Edit::Pin,
        Do::Remove => Edit::Remove,
        Do::Clear => Edit::Clear,
        // Saved items are in the settings, not in the history.
        _ => return valid(what, &id, &settings::get().saved_texts) && (WORKER.get().is_some() || what == Do::CopySaved) && queue(tray, (what, id)),
    };
    let tray = tray as usize;
    let done = move |outcome: Outcome<()>| {
        if let Some(why) = outcome.problem() {
            crate::log!("clipboard: {what:?} failed: {why:?}");
            PROBLEMS.lock().unwrap_or_else(|p| p.into_inner()).push(why.about(&Copies::NAMES));
            wake(tray as HWND);
        }
    };
    WORKER.get().is_some_and(|w| w.ask(collections::Request { what: edit, id }, done).is_ok())
}

/// In the tray, whatever else it's doing.
pub fn show_problems() {
    let problems = std::mem::take(&mut *PROBLEMS.lock().unwrap_or_else(|p| p.into_inner()));
    problems.into_iter().for_each(|why| ui::notify(why, Toast::Error));
}

fn wake(tray: HWND) -> bool {
    unsafe { PostMessageW(tray, crate::WM_CLIPBOARD_ASKED, 0, 0) != 0 }
}

/// Of what waits here. The worker checks what it's asked for itself.
fn valid(what: Do, id: &str, saved: &[SavedText]) -> bool {
    match what {
        Do::ImportCopyq => id.is_empty(),
        Do::CopySaved => crate::saved_texts::find(saved, id).is_some(),
        Do::Copy | Do::CopyPlain | Do::ReadImage => is_id(id),
        Do::Pin | Do::Remove | Do::Clear => false,
    }
}

fn queue(tray: HWND, request: Request) -> bool {
    let mut queue = REQUESTS.lock().unwrap_or_else(|p| p.into_inner());
    if queue.len() >= MAX_WAITING || !wake(tray) {
        return false;
    }
    queue.push_back(request);
    true
}

pub fn resume(hwnd: HWND) {
    if !REQUESTS.lock().unwrap_or_else(|p| p.into_inner()).is_empty() {
        wake(hwnd);
    }
}

pub fn next_request() -> Option<Request> {
    REQUESTS.lock().unwrap_or_else(|p| p.into_inner()).pop_front()
}

/// In the tray: copies or reads an entry. Uses the clipboard, so one at a
/// time with the other jobs that do.
pub fn run(hwnd: HWND, (what, id): Request) -> Result<(), crate::base::notices::Problem> {
    match what {
        Do::ImportCopyq => return import_copyq().map_err(Into::into),
        Do::CopySaved => return copy_saved(hwnd, &id).map_err(Into::into),
        Do::Pin | Do::Remove | Do::Clear => return Err("That can't be done now.".into()), // the worker's
        Do::Copy | Do::CopyPlain | Do::ReadImage => {}
    }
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
        Output::Ocr(png) => return crate::jobs::ocr_png(hwnd, png, false, &crate::settings::get()),
    };
    if !clip::put(hwnd, &formats) {
        return Err("Could not write the clipboard".into());
    }
    change(move |s| s.touch(&id)).map_err(Into::into)
}

/// Not a copy for any history: it has a place of its own, and may be a key.
fn copy_saved(hwnd: HWND, name: &str) -> Result<(), String> {
    let list = crate::settings::get().saved_texts;
    let t = crate::saved_texts::find(&list, name).filter(|t| t.is_set()).ok_or("That saved item is gone.")?;
    let content = t.content();
    if let Body::Files(files) = &content.body {
        let paths = files.clone();
        if !background(move || paths.iter().any(|f| f.exists())) {
            let files: Vec<_> = files.iter().map(|f| f.to_string_lossy()).collect();
            return Err(format!("{} is gone.", files.join(", ")));
        }
    }
    let formats = background(move || content.formats(false))?;
    if !clip::put_private(hwnd, &formats) {
        return Err("Could not write the clipboard".into());
    }
    ui::notify(&format!("Copied\n{}", t.name), Toast::Info);
    Ok(())
}

/// CopyQ's history, after ours. Keeps enough copies for all of it.
fn import_copyq() -> Result<(), String> {
    let exe = copyq::exe().ok_or("CopyQ isn't installed where Drawer looks for it.")?;
    let dir = store::dir().join("copyq");
    let items = background(move || copyq::items(&exe, &dir))?;
    let found = items.len();
    let n = change(move |s| s.import(items, "CopyQ", keep_at_least))?;
    crate::log!("clipboard: {n} of CopyQ's {found} copies brought over");
    ui::notify(&format!("Brought over {n} copies from CopyQ"), Toast::Info);
    Ok(())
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

/// The action: shows the search window in Clipboard mode, or hides it if it
/// shows that already.
pub fn toggle(_: &Ctx) -> Result<(), String> {
    spotlight::toggle_mode(Mode::Clipboard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::content::{Content, Origin};
    use std::path::PathBuf;

    #[test]
    fn only_requests_about_our_ids() {
        let saved = [SavedText::plain("Address", "x")];
        for what in [Do::Copy, Do::CopyPlain, Do::ReadImage] {
            assert!(valid(what, "1766400000000-3", &saved));
            for bad in ["", "Address", r"..\..\x", "1 1"] {
                assert!(!valid(what, bad, &saved), "{what:?} {bad}");
            }
        }
        assert!(valid(Do::ImportCopyq, "", &saved) && !valid(Do::ImportCopyq, "1-1", &saved));
        assert!(valid(Do::CopySaved, "Address", &saved));
        assert!(!valid(Do::CopySaved, "Gone", &saved) && !valid(Do::CopySaved, "", &saved));
        // No history is open here: all of these need it.
        for (what, id) in [(Do::Clear, ""), (Do::Pin, "1-1"), (Do::Remove, "1-1"), (Do::Copy, "1-1"), (Do::ImportCopyq, "")] {
            assert!(!asked(std::ptr::null_mut(), what, id.into()));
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
    fn only_so_many_wait() {
        // Without a window, the messages go to this thread, which ends.
        let here = std::ptr::null_mut();
        for i in 0..MAX_WAITING {
            assert!(queue(here, (Do::Copy, i.to_string())));
        }
        assert!(!queue(here, (Do::Copy, "more".into())));
        assert_eq!(next_request(), Some((Do::Copy, "0".into())));
        assert!(queue(here, (Do::Copy, "more".into())));
        REQUESTS.lock().unwrap().clear();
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
            assert_eq!((text_of(&all), text_of(&plain)), (text.clone(), text));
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
