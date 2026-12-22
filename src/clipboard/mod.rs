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
use std::sync::Mutex;
use store::{Entry, Kind, Store};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Starts the search window's process showing the clipboard history.
pub const SHOW: &str = "--show-clipboard";
/// WM_COPYDATA tag of a request from the window.
pub const COPYDATA: usize = 0x4452_434C;

static STORE: Mutex<Option<Store>> = Mutex::new(None);
/// Requests that copy or read, waiting for the tray's queue.
static REQUESTS: Mutex<VecDeque<Request>> = Mutex::new(VecDeque::new());

fn open_store() -> Result<(), String> {
    let s = Store::open(store::dir())?;
    *STORE.lock().unwrap_or_else(|p| p.into_inner()) = Some(s);
    Ok(())
}

fn with<T>(f: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, String> {
    match STORE.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        Some(s) => f(s),
        None => Err("The clipboard history isn't available.".into()),
    }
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
}

const NAMES: [(Do, &str); 7] = [
    (Do::Copy, "copy"),
    (Do::CopyPlain, "plain"),
    (Do::ReadImage, "read"),
    (Do::Pin, "pin"),
    (Do::Remove, "remove"),
    (Do::Clear, "clear"),
    (Do::ImportCopyq, "import-copyq"),
];

/// Something to do with an entry, by id.
pub type Request = (Do, String);

/// From the window (or Settings): asks the tray. The list has changed by the
/// time this returns; what goes on the clipboard follows.
pub fn ask(what: Do, id: &str) -> Result<(), String> {
    let name = NAMES.iter().find(|n| n.0 == what).map_or("", |n| n.1);
    if crate::actions::send_tray(COPYDATA, format!("{name}\t{id}").as_bytes())? {
        Ok(())
    } else {
        Err("That didn't work; the copy may be gone already.".into())
    }
}

/// In the tray, on WM_COPYDATA: does what `bytes` asks for, or queues it.
/// Any process can send one, so the entry must be in the list.
pub fn asked(tray: HWND, bytes: &[u8]) -> bool {
    let Some((name, id)) = std::str::from_utf8(bytes).ok().and_then(|s| s.split_once('\t')) else { return false };
    let Some(&(what, _)) = NAMES.iter().find(|n| n.1 == name) else { return false };
    let result = with(|s| {
        if ![Do::Clear, Do::ImportCopyq].contains(&what) && s.get(id).is_none() {
            return Err("no such entry".into());
        }
        match what {
            Do::Pin => s.toggle_pin(id),
            Do::Remove => s.remove(id),
            Do::Clear => s.clear(),
            // These take a while: from our own queue, so the sender isn't kept waiting.
            Do::Copy | Do::CopyPlain | Do::ReadImage | Do::ImportCopyq => {
                REQUESTS.lock().unwrap_or_else(|p| p.into_inner()).push_back((what, id.into()));
                unsafe { PostMessageW(tray, crate::WM_CLIPBOARD_ASKED, 0, 0) };
                Ok(())
            }
        }
    });
    if let Err(e) = &result {
        crate::log!("clipboard {name}: {e}");
    }
    result.is_ok()
}

pub fn next_request() -> Option<Request> {
    REQUESTS.lock().unwrap_or_else(|p| p.into_inner()).pop_front()
}

/// In the tray: copies or reads an entry. Uses the clipboard, so one at a
/// time with the other jobs that do.
pub fn run(hwnd: HWND, (what, id): Request) -> Result<(), String> {
    if what == Do::ImportCopyq {
        return import_copyq();
    }
    let (entry, dir) = with(|s| Ok((s.get(&id).cloned().ok_or("That copy is gone.")?, s.dir().to_path_buf())))?;
    // An image's plain text is the text in it.
    if what == Do::ReadImage || what == Do::CopyPlain && entry.kind == Kind::Image {
        if entry.kind != Kind::Image {
            return Err("There's no image to read.".into());
        }
        let png = std::fs::read(store::file(&dir, &id, "png")).map_err(|e| format!("Could not read the image: {e}"))?;
        return crate::jobs::ocr_png(hwnd, png, false, &crate::settings::get());
    }
    let formats = background(move || formats(&entry, &dir, what == Do::CopyPlain))?;
    if !clip::put(hwnd, &formats) {
        return Err("Could not open the clipboard".into());
    }
    if let Err(e) = with(|s| s.touch(&id)) {
        crate::log!("{e}");
    }
    Ok(())
}

/// CopyQ's history, after ours. Keeps enough copies for all of it.
fn import_copyq() -> Result<(), String> {
    let exe = copyq::exe().ok_or("CopyQ isn't installed where Drawer looks for it.")?;
    let dir = with(|s| Ok(s.dir().join("copyq")))?;
    let items = background(move || copyq::items(&exe, &dir))?;
    let found = items.len();
    let (n, kept) = with(|s| Ok((s.import(items, "CopyQ")?, s.unpinned())))?;
    let mut cfg = crate::settings::get();
    if kept > cfg.clip_keep as usize {
        cfg.clip_keep = kept.div_ceil(100) as u32 * 100;
        crate::settings::save(&cfg).map_err(|e| format!("Could not save the settings: {e}"))?;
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
