//! Clipboard history: everything copied, to find and copy again.
//!
//! - `capture` notices copies, on a thread of the tray's process;
//! - `store` is the list and its files (`picture` scales the images);
//! - `window` shows it, as the search window's Clipboard mode, and asks the tray ([`ask`]) for anything that changes the
//!   list or the clipboard: the tray alone writes the list.

pub mod capture;
pub mod copyq;
mod picture;
pub mod store;
pub mod window;

use crate::actions::Ctx;
use crate::ui::{self, Kind as Toast};
use crate::{background, clip, spotlight};
use std::collections::VecDeque;
use std::sync::{mpsc, Mutex, OnceLock};
use store::{Entry, Kind, Store};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Starts the search window's process showing the clipboard history.
pub const SHOW: &str = "--show-clipboard";
/// WM_COPYDATA tag of a request from the window.
pub const COPYDATA: usize = 0x4452_434C;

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
            if change && result.is_ok() {
                spotlight::control::clipboard_changed();
            }
            let _ = tx.send(result);
        }))
        .map_err(|_| "Clipboard history stopped.")?;
    Ok(rx)
}

/// The tray can keep servicing messages while the store commits.
fn with<T: Send + 'static>(change: bool, f: impl FnOnce(&mut Store) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    crate::receive(submit(change, f)?).ok_or("Clipboard history stopped.")?
}

/// What the window can ask of the tray.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Do {
    Copy,
    /// Text without its formatting, files as their paths, an image's text.
    CopyPlain,
    /// The text in an image goes to the clipboard.
    ReadImage,
    Pin,
    Remove,
    Clear,
    /// CopyQ's history comes in.
    ImportCopyq,
    /// One of the user's saved items (`crate::saved_texts`), by name.
    CopySaved,
}

const NAMES: [(Do, &str); 8] = [
    (Do::Copy, "copy"),
    (Do::CopyPlain, "plain"),
    (Do::ReadImage, "read"),
    (Do::Pin, "pin"),
    (Do::Remove, "remove"),
    (Do::Clear, "clear"),
    (Do::ImportCopyq, "import-copyq"),
    (Do::CopySaved, "saved"),
];

/// Something to do with an entry, by id.
pub type Request = (Do, String);

/// Acceptance only. A committed edit triggers a refresh; errors are shown by the tray.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    let name = NAMES.iter().find(|n| n.0 == what).map_or("", |n| n.1);
    if crate::actions::send_tray(COPYDATA, format!("{name}\t{id}").as_bytes())? {
        Ok(())
    } else {
        Err("That didn't work; the copy may be gone already.".into())
    }
}

/// The synchronous message only queues a request. The worker looks up each
/// entry in the committed list before reading files or changing anything.
pub fn asked(tray: HWND, bytes: &[u8]) -> bool {
    let Some((name, id)) = std::str::from_utf8(bytes).ok().and_then(|s| s.split_once('\t')) else { return false };
    let Some(&(what, _)) = NAMES.iter().find(|n| n.1 == name) else { return false };
    let valid = match what {
        Do::Clear | Do::ImportCopyq => id.is_empty(),
        Do::CopySaved => crate::saved_texts::find(&crate::settings::get().saved_texts, id).is_some(),
        _ => store::is_id(id),
    };
    // Saved items are in the settings, not in the history.
    if !valid || WORKER.get().is_none() && what != Do::CopySaved {
        return false;
    }
    let mut queue = REQUESTS.lock().unwrap_or_else(|p| p.into_inner());
    if queue.len() >= 64 || unsafe { PostMessageW(tray, crate::WM_CLIPBOARD_ASKED, 0, 0) } == 0 {
        return false;
    }
    queue.push_back((what, id.into()));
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
pub fn run(hwnd: HWND, (what, id): Request) -> Result<(), String> {
    match what {
        Do::ImportCopyq => return import_copyq(),
        Do::CopySaved => return copy_saved(hwnd, &id),
        Do::Clear => return with(true, |s| s.clear()),
        Do::Pin => return with(true, move |s| s.toggle_pin(&id)),
        Do::Remove => return with(true, move |s| s.remove(&id)),
        _ => {}
    }
    enum Output { Formats(Vec<(u32, Vec<u8>)>), Ocr(Vec<u8>) }
    let (formats, id) = with(false, move |s| {
        let entry = s.get(&id).ok_or("That copy is gone.")?;
        // Plain text for images is OCR. Read the file on the store worker,
        // then release the worker before waiting for the network.
        if what == Do::ReadImage || what == Do::CopyPlain && entry.kind == Kind::Image {
            if entry.kind != Kind::Image {
                return Err("There's no image to read.".into());
            }
            let png = std::fs::read(store::file(s.dir(), &id, "png")).map_err(|e| format!("Could not read the image: {e}"))?;
            return Ok((Output::Ocr(png), id));
        }
        Ok((Output::Formats(formats(entry, s.dir(), what == Do::CopyPlain)?), id))
    })?;
    let formats = match formats {
        Output::Formats(formats) => formats,
        Output::Ocr(png) => return crate::jobs::ocr_png(hwnd, png, false, &crate::settings::get()),
    };
    if !clip::put(hwnd, &formats) {
        return Err("Could not write the clipboard".into());
    }
    with(true, move |s| s.touch(&id))
}

/// Not a copy for the history: it has a place of its own.
fn copy_saved(hwnd: HWND, name: &str) -> Result<(), String> {
    let list = crate::settings::get().saved_texts;
    let t = crate::saved_texts::find(&list, name).filter(|t| t.is_set()).ok_or("That saved item is gone.")?;
    let formats = match t.entry() {
        None => vec![(clip::CF_UNICODETEXT, utf16(&t.to_copy()))],
        Some(e) if e.kind == Kind::Files && !background({ let files = e.files.clone(); move || files.iter().any(|f| std::path::Path::new(f).exists()) }) => {
            return Err(format!("{} is gone.", e.files.join(", ")));
        }
        Some(e) => background(move || formats(&e, &crate::saved_texts::dir(), false))?,
    };
    if !clip::put(hwnd, &formats) {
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
    if kept > crate::settings::get().clip_keep as usize {
        let (cfg, ()) = crate::settings::edit(|cfg| {
            cfg.clip_keep = cfg.clip_keep.max(kept.div_ceil(100) as u32 * 100);
            Ok(())
        })?;
        crate::settings::set(cfg);
    }
    crate::log!("clipboard: {n} of CopyQ's {found} copies brought over");
    ui::notify(&format!("Brought over {n} copies from CopyQ"), Toast::Info);
    Ok(())
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// An entry as clipboard formats. `plain`: text without its formatting, and
/// files as their paths.
fn formats(e: &Entry, dir: &std::path::Path, plain: bool) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let read = |what: &str| std::fs::read(store::file(dir, &e.id, what));
    Ok(match e.kind {
        Kind::Text => {
            let text = match e.long {
                true => String::from_utf8_lossy(&read("txt").map_err(|e| format!("Could not read the text: {e}"))?).into_owned(),
                false => e.text.clone(),
            };
            let mut v = vec![(clip::CF_UNICODETEXT, utf16(&text))];
            if !plain {
                for (what, name) in [("html", "HTML Format"), ("rtf", "Rich Text Format")] {
                    v.extend(read(what).ok().map(|b| (clip::register(name), b)));
                }
            }
            v
        }
        Kind::Files if plain => vec![(clip::CF_UNICODETEXT, utf16(&e.files.join("\r\n")))],
        // To copy, even if they were cut then.
        Kind::Files => vec![(capture::CF_HDROP, capture::drop_files(&e.files)), (clip::register("Preferred DropEffect"), 1u32.to_le_bytes().into())],
        Kind::Image => {
            let png = read("png").map_err(|e| format!("Could not read the image: {e}"))?;
            let dib = picture::Picture::from_png(&png).ok_or("The image can't be read any more.")?.to_dib();
            vec![(clip::register("PNG"), png), (capture::CF_DIB, dib)]
        }
    })
}

/// The action: shows the search window in Clipboard mode, or hides it if it
/// shows that already.
pub fn toggle(_: &Ctx) -> Result<(), String> {
    spotlight::toggle_mode(spotlight::control::Mode::Clipboard)
}
