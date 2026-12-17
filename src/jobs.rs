//! The hotkey jobs besides the layout swap: cleanup, OCR and the Explorer
//! shortcuts. They run on the UI thread; slow network / model work goes to a
//! worker thread through `crate::background` while messages keep flowing.

use crate::settings::{self, Settings};
use crate::ui::{self, Kind};
use crate::{background, cleanup, clip, keys, log, ocr, process_name, pump_for, pump_until, tools};
use crate::actions::{Action, Ctx};
use crate::PENDING_HOTKEY;
use std::cell::Cell;
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

thread_local! {
    static WAITING: Cell<bool> = const { Cell::new(false) };
}

/// True while a job waits on the user (the snip): another hotkey then
/// cancels the wait instead of being dropped.
pub fn waiting_for_user() -> bool {
    WAITING.get()
}

/// Runs an action on the foreground window; a failure becomes a toast.
pub fn run(action: &Action, ctx: &Ctx) {
    let t = Instant::now();
    let result = (action.run)(ctx);
    ui::set_busy(None);
    if let Err(e) = result {
        let e = cleanup::redact(&e, &settings::get());
        log!("{} failed after {} ms: {e}", action.id, t.elapsed().as_millis());
        ui::notify(&e, Kind::Error);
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

pub fn everything(_: &Ctx) -> Result<(), String> {
    tools::open_everything(&settings::get().everything_exe)
}

pub fn seven_zip(_: &Ctx) -> Result<(), String> {
    tools::zip_or_extract(unsafe { GetForegroundWindow() }, &settings::get().seven_zip).map(|n| log!("7-Zip: {n} job(s) started"))
}

pub fn zed(_: &Ctx) -> Result<(), String> {
    tools::open_zed(unsafe { GetForegroundWindow() }, &settings::get().zed_exe, &pump_for)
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
fn snip() -> Result<Option<Vec<u8>>, String> {
    ui::set_busy(Some("Select a region…"));
    WAITING.set(true);
    let r = crate::snip::select(|| PENDING_HOTKEY.get().0 != 0);
    WAITING.set(false);
    if PENDING_HOTKEY.get().0 != 0 {
        log!("snip cancelled by another shortcut");
    }
    r
}

fn snip_ocr(hwnd: HWND, clean: bool, cfg: &Settings) -> Result<(), String> {
    if !cfg.vision_key.is_set() {
        return Err("Set a Google Cloud Vision API key in Settings first".into());
    }
    let Some(png) = snip()? else { return Ok(()) };
    ui::progress("Reading text…");
    let c = cfg.clone();
    let text = background(move || ocr::vision(&png, &c))?;
    if text.is_empty() {
        ui::notify("No text found in the snip", Kind::Info);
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

/// Windows Terminal in the active Explorer folder. Apps listed in
/// `terminal_skip` keep the shortcut: it's passed through to them. (Picked
/// in the search bar, there's no shortcut to pass.)
pub fn terminal(c: &Ctx) -> Result<(), String> {
    let cfg = settings::get();
    let fg = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    let app = process_name(pid);
    if let Some((id, hk)) = c.via {
        if cfg.terminal_skip.split(',').map(str::trim).any(|s| !s.is_empty() && s.eq_ignore_ascii_case(&app)) {
            log!("{app}: passing the terminal shortcut through");
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(c.hwnd, id) };
            keys::send_hotkey(hk.mods, hk.vk);
            pump_for(100);
            if let Err(e) = crate::register_hotkeys(c.hwnd) {
                log!("{e}");
            }
            return Ok(());
        }
    }
    tools::open_terminal(fg, &pump_for)
}
