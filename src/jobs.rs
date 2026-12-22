//! The hotkey jobs besides the layout swap: cleanup, OCR and opening things.
//! Cleanup and OCR run on the UI thread; their slow network / model work goes
//! to a worker thread through `crate::background` while messages keep
//! flowing. Opening something waits for other programs (Explorer, a UAC
//! prompt, a new window), so it gets a thread of its own ([`launch`]).

use crate::actions::{Action, Ctx, How};
use crate::settings::{self, Settings};
use crate::ui::{self, Kind};
use crate::{background, cleanup, clip, keys, log, ocr, process_name, pump_for, pump_until, tools};
use crate::{PENDING_HOTKEY, WM_LAUNCH_FAILED};
use std::cell::Cell;
use std::sync::Mutex;
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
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
static FAILURES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// While a job waits on the user (the snip), the window that was in front
/// before: another hotkey then cancels the wait instead of being dropped.
pub fn waiting_for_user() -> Option<HWND> {
    WAITING.get()
}

/// Cancels the snip for a launch, which doesn't wait for it to be gone.
pub fn cancel_wait() {
    CANCEL_WAIT.set(true);
}

/// Runs an action; a failure becomes a toast.
pub fn run(action: &'static Action, ctx: &Ctx) {
    if action.how == How::Launch {
        let c = *ctx;
        return launch(c.hwnd, action.id.into(), move || {
            let c = c; // all of it, so its Send counts
            (action.run)(&c)
        });
    }
    let t = Instant::now();
    let result = (action.run)(ctx);
    if action.how == How::Exclusive {
        ui::set_busy(None); // else the busy icon is another job's
    }
    if let Err(e) = result {
        ui::notify(&failed(action.id, t, &e), Kind::Error);
    }
}

/// Logs an error and returns it fit to show.
fn failed(what: &str, since: Instant, e: &str) -> String {
    let e = cleanup::redact(e, &settings::get());
    log!("{what} failed after {} ms: {e}", since.elapsed().as_millis());
    e
}

/// Opens something on its own thread, so shortcuts and the search bar keep
/// working meanwhile, however long it takes. `f` may use COM (Explorer, the
/// shell); `pump_for` in it pumps that thread's own messages, as an STA must.
/// An error comes back to the `tray` window as WM_LAUNCH_FAILED.
pub fn launch(tray: HWND, what: String, f: impl FnOnce() -> Result<(), String> + Send + 'static) {
    let tray = tray as isize;
    let spawned = std::thread::Builder::new().name("launch".into()).spawn(move || {
        let t = Instant::now();
        let _com = crate::spotlight::sources::apps::ComApartment::enter();
        match f() {
            Ok(()) => pump_for(LINGER_MS),
            Err(e) => {
                let e = failed(&what, t, &e);
                FAILURES.lock().unwrap_or_else(|p| p.into_inner()).push(e);
                unsafe { PostMessageW(tray as HWND, WM_LAUNCH_FAILED, 0, 0) };
            }
        }
    });
    if let Err(e) = spawned {
        ui::notify(&format!("Could not start: {e}"), Kind::Error);
    }
}

/// [`launch`] for the windowed processes (search bar, clipboard): the result
/// comes back through the receiver, for the window to act on. Never call the
/// shell on a GPUI thread: starting a Store app pumps its messages, GPUI then
/// runs a task inside the update that is waiting, and the process aborts.
pub fn launch_then(what: String, f: impl FnOnce() -> Result<(), String> + Send + 'static) -> futures::channel::oneshot::Receiver<Result<(), String>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    // If the thread can't start, `tx` is dropped and the receiver says so.
    let _ = std::thread::Builder::new().name("launch".into()).spawn(move || {
        let t = Instant::now();
        let _com = crate::spotlight::sources::apps::ComApartment::enter();
        let r = f().map_err(|e| failed(&what, t, &e));
        let ok = r.is_ok();
        let _ = tx.send(r);
        if ok {
            pump_for(LINGER_MS);
        }
    });
    rx
}

/// What a [`launch_then`] receiver gave, as one result.
pub fn launched(r: Result<Result<(), String>, futures::channel::oneshot::Canceled>) -> Result<(), String> {
    r.unwrap_or_else(|_| Err("Could not start a thread to open it.".into()))
}

/// On WM_LAUNCH_FAILED. Leaves the tray icon alone: it may be another job's.
pub fn show_failures() {
    let errors = std::mem::take(&mut *FAILURES.lock().unwrap_or_else(|p| p.into_inner()));
    if !errors.is_empty() {
        ui::notify(&errors.join(" "), Kind::Error);
    }
}

// The actions' entry points (see `actions::ALL`).

pub fn clean(c: &Ctx) -> Result<(), String> {
    clean_selection(c.hwnd, c.vk, &settings::get())
}

pub fn snip_text(c: &Ctx) -> Result<(), String> {
    snip_ocr(c.hwnd, false, &settings::get())
}

pub fn snip_text_clean(c: &Ctx) -> Result<(), String> {
    snip_ocr(c.hwnd, true, &settings::get())
}

/// A rectangle or a window of the screen, as a picture on the clipboard.
pub fn screenshot(c: &Ctx) -> Result<(), String> {
    let Some(shot) = snip("Drag a region, or Ctrl+click a window…")? else { return Ok(()) };
    let formats = [(clip::register("PNG"), shot.png()?), (CF_DIB, shot.dib())];
    if !copy_formats(c.hwnd, &formats) {
        return Err("Could not put the picture on the clipboard".into());
    }
    log!("captured {} × {}", shot.w, shot.h);
    ui::notify(&format!("✓ Captured {} × {}, copied", shot.w, shot.h), Kind::Info);
    Ok(())
}

/// A copy of the user's own, which the clipboard history keeps: what
/// `clip::put` puts there, it leaves alone.
fn copy_formats(hwnd: HWND, formats: &[(u32, Vec<u8>)]) -> bool {
    clip::give_back();
    // Another program may hold the clipboard for a moment.
    if !pump_until(1000, || unsafe { OpenClipboard(hwnd) } != 0) {
        return false;
    }
    unsafe {
        EmptyClipboard();
        let mut ok = true;
        for (format, bytes) in formats {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            let p = if h.is_null() { std::ptr::null_mut() } else { GlobalLock(h) };
            if p.is_null() {
                ok = false;
                continue;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p as *mut u8, bytes.len());
            GlobalUnlock(h);
            ok &= !SetClipboardData(*format, h).is_null();
        }
        CloseClipboard();
        ok
    }
}

pub fn terminal(c: &Ctx) -> Result<(), String> {
    tools::open_terminal(c.target, &pump_for)
}

pub fn zed(c: &Ctx) -> Result<(), String> {
    tools::open_zed(c.target, &settings::get().zed_exe, &pump_for)
}

pub fn seven_zip(c: &Ctx) -> Result<(), String> {
    tools::zip_or_extract(c.target, &settings::get().seven_zip).map(|n| log!("7-Zip: {n} job(s) started"))
}

pub fn search_bar(_: &Ctx) -> Result<(), String> {
    crate::spotlight::toggle()
}

pub fn open_settings(_: &Ctx) -> Result<(), String> {
    ui::open_settings();
    Ok(())
}

/// Cleans `text` with the configured engine, loading the local model first if needed.
fn clean_text(text: &str, cfg: &Settings) -> Result<String, String> {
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
        return Err("Cleanup returned nothing; text left unchanged".into());
    }
    Ok(out)
}

/// Copies the selection, cleans it and pastes it back over the selection.
fn clean_selection(hwnd: HWND, vk: u32, cfg: &Settings) -> Result<(), String> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() {
        return Ok(());
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    let app = process_name(pid);
    if !pump_until(3000, || !keys::any_held(vk)) {
        log!("{app}: modifiers still held after 3s, aborting");
        return Ok(());
    }
    let saved = clip::save(hwnd).ok_or("Could not open the clipboard")?;
    let Some((text, _)) = crate::copy_selection(hwnd).filter(|(t, _)| !t.trim().is_empty()) else {
        clip::restore(hwnd, &saved);
        ui::notify("Select some text to clean up first", Kind::Info);
        return Ok(());
    };
    log!("{app}: cleaning {} chars", text.chars().count());
    let cleaned = match clean_text(&text, cfg) {
        Ok(c) => c,
        Err(e) => {
            clip::restore(hwnd, &saved);
            return Err(e);
        }
    };
    if cleaned == text {
        clip::restore(hwnd, &saved);
        ui::notify("✓ Already clean, nothing changed", Kind::Info);
        return Ok(());
    }
    if unsafe { GetForegroundWindow() } != fg {
        // The user moved on while we worked; don't paste into the wrong window.
        clip::set_text(hwnd, &cleaned);
        ui::notify("The window changed, so the cleaned text was copied instead of pasted", Kind::Info);
        return Ok(());
    }
    let lcid = if cleanup::has_hebrew(&cleaned) { 0x040D } else { 0x0409 };
    if let Some(ready) = crate::paste_text(hwnd, &cleaned, lcid, pid, cfg) {
        log!("{app}: pasted cleaned text (target read before paste: {ready})");
    }
    clip::restore(hwnd, &saved);
    clip::forget();
    ui::notify("✓ Cleaned up", Kind::Info);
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

fn snip_ocr(hwnd: HWND, clean: bool, cfg: &Settings) -> Result<(), String> {
    if !cfg.vision_key.is_set() {
        return Err("Set a Google Cloud Vision API key in Settings first".into());
    }
    let Some(shot) = snip("Select a region…")? else { return Ok(()) };
    ocr_png(hwnd, shot.png()?, clean, cfg)
}

/// Reads the text in an image, puts it on the clipboard and says so.
pub fn ocr_png(hwnd: HWND, png: Vec<u8>, clean: bool, cfg: &Settings) -> Result<(), String> {
    ui::progress("Reading text…");
    let c = cfg.clone();
    let text = background(move || ocr::vision(&png, &c))?;
    if text.is_empty() {
        ui::notify("No text found in the image", Kind::Info);
        return Ok(());
    }
    log!("OCR: {} chars", text.chars().count());
    let text = if clean {
        match clean_text(&text, cfg) {
            Ok(t) => t,
            Err(e) => {
                clip::set_text(hwnd, &text);
                return Err(format!("{e}. The raw OCR text was copied."));
            }
        }
    } else {
        text
    };
    if !clip::set_text(hwnd, &text) {
        return Err("Could not put the text on the clipboard".into());
    }
    let n = text.chars().count();
    ui::notify(&if clean { format!("✓ Read, cleaned and copied ({n} characters)") } else { format!("✓ Text copied ({n} characters)") }, Kind::Info);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
                Err("failed".into())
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
        assert_eq!(std::mem::take(&mut *FAILURES.lock().unwrap()), ["failed", "failed"]);
    }
}
