//! Clipboard history: everything copied, to find and copy again.
//!
//! - `capture` notices copies, on a thread of the tray's process;
//! - `store` is the list and its files (`picture` scales the images);
//! - `window` shows it, as the search window's Clipboard mode, and asks the tray ([`ask`]) for anything that changes the
//!   list or the clipboard: the tray alone writes the list.

pub mod capture;
pub mod copyq;
pub mod picture;
pub mod store;
pub mod window;

use crate::actions::Ctx;
pub use crate::base::messages::ClipboardVerb as Do;
use crate::base::messages::{to_tray, to_window, Mode, ToTray, ToWindow};
use crate::core::content::Body;
use crate::core::formats::Formats;
use crate::saved_texts::SavedText;
use crate::ui::{self, Kind as Toast};
use crate::{background, clip, spotlight};
use std::collections::VecDeque;
use std::sync::{mpsc, Mutex, OnceLock};
use store::Store;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Starts the search window's process showing the clipboard history.
pub const SHOW: &str = "--show-clipboard";
/// How many requests may wait for their turn.
const MAX_WAITING: usize = 64;

// One owner serializes capture and user edits; the tray never holds a store
// lock or does disk work inside a synchronous window message.
type Work = Box<dyn FnOnce(&mut Store) + Send>;
static WORKER: OnceLock<mpsc::Sender<Work>> = OnceLock::new();
static REQUESTS: Mutex<VecDeque<Request>> = Mutex::new(VecDeque::new());

fn open_store() -> Result<(), String> {
    let mut store = Store::open(store::dir())?;
    let (tx, rx) = mpsc::channel::<Work>();
    std::thread::Builder::new()
        .name("clipboard-store".into())
        .spawn(move || {
            for job in rx {
                job(&mut store);
            }
        })
        .map_err(|e| e.to_string())?;
    WORKER.set(tx).map_err(|_| "Clipboard history already started.".to_owned())
}

fn submit<T: Send + 'static>(
    change: bool,
    f: impl FnOnce(&mut Store) -> Result<T, String> + Send + 'static,
) -> Result<mpsc::Receiver<Result<T, String>>, String> {
    let (tx, rx) = mpsc::channel();
    let worker = WORKER.get().ok_or("Clipboard history isn't available.")?;
    worker
        .send(Box::new(move |s| {
            let result = f(s);
            let changed = change && result.is_ok();
            let _ = tx.send(result);
            if changed {
                to_window(&ToWindow::ClipboardChanged); // it may not be running
            }
        }))
        .map_err(|_| "Clipboard history stopped.")?;
    Ok(rx)
}

/// The tray can keep servicing messages while the store commits.
fn with<T: Send + 'static>(change: bool, f: impl FnOnce(&mut Store) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    crate::receive(submit(change, f)?).ok_or("Clipboard history stopped.")?
}

/// Something to do with an entry, by id.
pub type Request = (Do, String);

/// Acceptance only. A committed edit triggers a refresh; errors are shown by the tray.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    to_tray(&ToTray::Clipboard { what, id: id.into() }).or_refused("That didn't work; the copy may be gone already.")
}

/// The synchronous message only queues a request. The worker looks up each
/// entry in the committed list before reading files or changing anything.
pub fn asked(tray: HWND, what: Do, id: String) -> bool {
    // Saved items are in the settings, not in the history.
    valid(what, &id, &crate::settings::get().saved_texts) && (WORKER.get().is_some() || what == Do::CopySaved) && queue(tray, (what, id))
}

fn valid(what: Do, id: &str, saved: &[SavedText]) -> bool {
    match what {
        Do::Clear | Do::ImportCopyq => id.is_empty(),
        Do::CopySaved => crate::saved_texts::find(saved, id).is_some(),
        Do::Copy | Do::CopyPlain | Do::ReadImage | Do::Pin | Do::Remove => store::is_id(id),
    }
}

fn queue(tray: HWND, request: Request) -> bool {
    let mut queue = REQUESTS.lock().unwrap_or_else(|p| p.into_inner());
    if queue.len() >= MAX_WAITING || unsafe { PostMessageW(tray, crate::WM_CLIPBOARD_ASKED, 0, 0) } == 0 {
        return false;
    }
    queue.push_back(request);
    true
}

pub fn resume(hwnd: HWND) {
    if !REQUESTS.lock().unwrap_or_else(|p| p.into_inner()).is_empty() {
        unsafe { PostMessageW(hwnd, crate::WM_CLIPBOARD_ASKED, 0, 0) };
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
        Do::Clear => return with(true, |s| s.clear()).map_err(Into::into),
        Do::Pin => return with(true, move |s| s.toggle_pin(&id)).map_err(Into::into),
        Do::Remove => return with(true, move |s| s.remove(&id)).map_err(Into::into),
        _ => {}
    }
    enum Output { Formats(Formats), Ocr(Vec<u8>) }
    let (formats, id) = with(false, move |s| {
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
    with(true, move |s| s.touch(&id)).map_err(Into::into)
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
    let (n, kept) = with(true, move |s| Ok((s.import(items, "CopyQ")?, s.unpinned())))?;
    if kept > crate::settings::get().clipboard_limit() {
        crate::settings::edit(|cfg| {
            // Not over a limit that can't be read: it keeps everything.
            if kept > cfg.clipboard_limit() {
                cfg.clip_keep = kept.div_ceil(100) as u32 * 100;
            }
            Ok(())
        })?;
    }
    crate::log!("clipboard: {n} of CopyQ's {found} copies brought over");
    ui::notify(&format!("Brought over {n} copies from CopyQ"), Toast::Info);
    Ok(())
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
    use store::Copied;

    #[test]
    fn only_requests_about_our_ids() {
        let saved = [SavedText::plain("Address", "x")];
        for what in [Do::Copy, Do::CopyPlain, Do::ReadImage, Do::Pin, Do::Remove] {
            assert!(valid(what, "1766400000000-3", &saved));
            for bad in ["", "Address", r"..\..\x", "1 1"] {
                assert!(!valid(what, bad, &saved), "{what:?} {bad}");
            }
        }
        for what in [Do::Clear, Do::ImportCopyq] {
            assert!(valid(what, "", &saved) && !valid(what, "1-1", &saved));
        }
        assert!(valid(Do::CopySaved, "Address", &saved));
        assert!(!valid(Do::CopySaved, "Gone", &saved) && !valid(Do::CopySaved, "", &saved));
        // No history is open here: all of these need it.
        assert!(!asked(std::ptr::null_mut(), Do::Clear, String::new()));
    }

    #[test]
    fn an_unreadable_limit_trims_nothing() {
        let dir = std::env::temp_dir().join(format!("drawer-test-clip-unread-limit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = store::Store::open(dir.clone()).unwrap();
        let text = |t: &str| store::Copied::Text { text: t.into(), html: None, rtf: None };
        s.import((0..600).map(|i| text(&i.to_string())).collect(), "X").unwrap();
        let ini = dir.join("drawer.ini");
        let mut add = |line: &str, new: &str| {
            std::fs::write(&ini, line).unwrap();
            s.add(text(new), "X".into(), crate::settings::load_at(&ini).clipboard_limit()).unwrap();
            s.unpinned()
        };
        // Not the default 500, which stands in for it.
        assert_eq!(add("clipboard_keep=1,000", "a"), 601);
        assert_eq!(add("clipboard_keep=10", "b"), 10);
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_so_many_wait() {
        // Without a window, the messages go to this thread, which ends.
        let here = std::ptr::null_mut();
        for i in 0..MAX_WAITING {
            assert!(queue(here, (Do::Pin, i.to_string())));
        }
        assert!(!queue(here, (Do::Pin, "more".into())));
        assert_eq!(next_request(), Some((Do::Pin, "0".into())));
        assert!(queue(here, (Do::Pin, "more".into())));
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
