//! The hotkey jobs besides the layout swap: cleanup, OCR and the Explorer
//! shortcuts. They run on the UI thread; slow network / model work goes to a
//! worker thread through `crate::background` while messages keep flowing.

use crate::settings::{self, Settings};
use crate::ui::{self, Kind};
use crate::{background, cleanup, clip, keys, log, ocr, process_name, pump_for, pump_until, tools};
use crate::{HOTKEY_CLEAN, HOTKEY_EVERYTHING, HOTKEY_OCR, HOTKEY_OCR_CLEAN, HOTKEY_TERMINAL, HOTKEY_ZIP, PENDING_HOTKEY};
use std::cell::Cell;
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// How long to wait for the user to finish a snip.
const SNIP_TIMEOUT_MS: u64 = 60_000;

thread_local! {
    static WAITING: Cell<bool> = const { Cell::new(false) };
}

/// True while a job waits on the user (the snip): another hotkey then
/// cancels the wait instead of being dropped.
pub fn waiting_for_user() -> bool {
    WAITING.get()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn run(hwnd: HWND, id: i32, vk: u32) {
    let cfg = settings::get();
    let t = Instant::now();
    let result = match id {
        HOTKEY_CLEAN => clean_selection(hwnd, vk, &cfg),
        HOTKEY_OCR => snip_ocr(hwnd, false, &cfg),
        HOTKEY_OCR_CLEAN => snip_ocr(hwnd, true, &cfg),
        HOTKEY_TERMINAL => terminal(hwnd, &cfg),
        HOTKEY_EVERYTHING => tools::open_everything(&cfg.everything_exe),
        HOTKEY_ZIP => tools::zip_or_extract(unsafe { GetForegroundWindow() }, &cfg.seven_zip).map(|n| log!("7-Zip: {n} job(s) started")),
        _ => Ok(()),
    };
    ui::set_busy(None);
    if let Err(e) = result {
        let e = cleanup::redact(&e, &cfg);
        log!("job {id} failed after {} ms: {e}", t.elapsed().as_millis());
        ui::notify(&e, Kind::Error);
    }
}

/// Cleans `text` with the configured engine, loading the local model first if needed.
fn clean_text(text: &str, cfg: &Settings) -> Result<String, String> {
    let t = Instant::now();
    let (text_owned, c) = (text.to_string(), cfg.clone());
    let cloud = cleanup::use_cloud(text, cfg);
    let out = if cloud {
        ui::set_busy(Some("Cleaning up (cloud)…"));
        background(move || cleanup::cloud(&text_owned, &c))?
    } else {
        let c2 = c.clone();
        if !background(move || cleanup::healthy(&c2)) {
            ui::set_busy(Some("Loading the cleanup model…"));
            ui::notify("Loading the cleanup model…", Kind::Info);
            let c3 = c.clone();
            background(move || cleanup::start_server(&c3))?;
        }
        ui::set_busy(Some("Cleaning up…"));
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
    Ok(())
}

/// Starts the Windows snipping overlay and waits for its image.
/// None = cancelled / timed out / replaced by another hotkey.
fn snip(hwnd: HWND) -> Result<Option<Vec<u8>>, String> {
    let seq = clip::seq();
    let (verb, target) = (wide("open"), wide("ms-screenclip:"));
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    if r as isize <= 32 {
        return Err("Could not start the Windows snipping tool".into());
    }
    ui::set_busy(Some("Snip a region…"));
    WAITING.set(true);
    let got = pump_until(SNIP_TIMEOUT_MS, || PENDING_HOTKEY.get().0 != 0 || (clip::seq() != seq && clip::has_image()));
    WAITING.set(false);
    if PENDING_HOTKEY.get().0 != 0 {
        log!("snip wait cancelled by another shortcut");
        return Ok(None);
    }
    if !got {
        log!("snip: no image within {} s", SNIP_TIMEOUT_MS / 1000);
        return Ok(None);
    }
    pump_for(50); // let the snipping tool finish writing its formats
    clip::image_png(hwnd).map(Some)
}

fn snip_ocr(hwnd: HWND, clean: bool, cfg: &Settings) -> Result<(), String> {
    if !cfg.vision_key.is_set() {
        return Err("Set a Google Cloud Vision API key in Settings first".into());
    }
    let Some(png) = snip(hwnd)? else { return Ok(()) };
    ui::set_busy(Some("Reading text…"));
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
    ui::notify(&format!("Copied {} characters", text.chars().count()), Kind::Info);
    Ok(())
}

/// Windows Terminal in the active Explorer folder. Apps listed in
/// `terminal_skip` keep the shortcut: it's passed through to them.
fn terminal(hwnd: HWND, cfg: &Settings) -> Result<(), String> {
    let fg = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    let app = process_name(pid);
    if cfg.terminal_skip.split(',').map(str::trim).any(|s| !s.is_empty() && s.eq_ignore_ascii_case(&app)) {
        log!("{app}: passing the terminal shortcut through");
        unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(hwnd, HOTKEY_TERMINAL) };
        keys::send_hotkey(cfg.terminal.mods, cfg.terminal.vk);
        pump_for(100);
        if let Err(e) = crate::register_hotkeys(hwnd) {
            log!("{e}");
        }
        return Ok(());
    }
    tools::open_terminal(fg, &pump_for)
}
