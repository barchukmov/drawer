//! Screen snip -> PNG -> Google Cloud Vision DOCUMENT_TEXT_DETECTION.

use crate::http;
use crate::settings::Settings;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::core::GUID;
use windows_sys::Win32::Graphics::Gdi::HBITMAP;
use windows_sys::Win32::Graphics::GdiPlus::{GdipCreateBitmapFromHBITMAP, GdipDisposeImage, GdipSaveImageToFile, GdiplusStartup, GdiplusStartupInput, GpBitmap, GpImage};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::Foundation::SYSTEMTIME;

const VISION_URL: &str = "https://vision.googleapis.com/v1/images:annotate?fields=responses(fullTextAnnotation/text,error)";
/// GDI+ PNG encoder.
const PNG_CLSID: GUID = GUID::from_u128(0x557CF406_1A04_11D3_9A73_0000F81EF32E);

static GDIPLUS: AtomicUsize = AtomicUsize::new(0);

fn gdiplus() {
    if GDIPLUS.load(Ordering::SeqCst) != 0 {
        return;
    }
    let mut token = 0usize;
    let input = GdiplusStartupInput { GdiplusVersion: 1, DebugEventCallback: 0, SuppressBackgroundThread: 0, SuppressExternalCodecs: 0 };
    unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
    GDIPLUS.store(token.max(1), Ordering::SeqCst);
}

/// Encodes a GDI bitmap as PNG bytes (through a temp file; GDI+ has no
/// simpler flat API for in-memory output without COM streams).
pub fn hbitmap_to_png(hbm: HBITMAP) -> Result<Vec<u8>, String> {
    gdiplus();
    let path = std::env::temp_dir().join(format!("drawer-snip-{}.png", std::process::id()));
    let wpath: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    unsafe {
        let mut bmp: *mut GpBitmap = std::ptr::null_mut();
        let st = GdipCreateBitmapFromHBITMAP(hbm, std::ptr::null_mut(), &mut bmp);
        if st != 0 || bmp.is_null() {
            return Err(format!("Could not read the snipped image (GDI+ status {st})"));
        }
        let st = GdipSaveImageToFile(bmp as *mut GpImage, wpath.as_ptr(), &PNG_CLSID, std::ptr::null());
        GdipDisposeImage(bmp as *mut GpImage);
        if st != 0 {
            return Err(format!("Could not encode PNG (GDI+ status {st})"));
        }
    }
    let data = std::fs::read(&path).map_err(|e| format!("Could not read PNG: {e}"));
    let _ = std::fs::remove_file(&path);
    data
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

// ------------------------------------------------------------- usage ----

fn usage_path() -> std::path::PathBuf {
    std::env::current_exe()
        .map(|p| p.with_file_name("drawer-usage.ini"))
        .unwrap_or_else(|_| "drawer-usage.ini".into())
}

fn this_month() -> String {
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    format!("{:04}-{:02}", t.wYear, t.wMonth)
}

/// The counter langswap (drawer's old name) kept, for as long as there's no
/// drawer-usage.ini; empty if there's none either.
fn legacy_usage(path: &std::path::Path) -> Result<String, String> {
    let old = crate::base::storage::read(&path.with_file_name("langswap-usage.ini")).map_err(|e| e.to_string())?;
    Ok(old.unwrap_or_default())
}

/// The calls counted in `month`. None yet is 0; a count that isn't a number
/// is an error, as it would start again from there.
fn calls_in(text: &str, month: &str) -> Result<u32, String> {
    match text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == month) {
        Some((_, n)) => n.trim().parse().map_err(|_| format!("The number of Vision calls in {month} can't be read from the usage file.")),
        None => Ok(0),
    }
}

/// Vision calls made this month, from the local counter. To show: 0 if it
/// can't be read.
pub fn used_this_month() -> u32 {
    let path = usage_path();
    let text = match crate::base::storage::read(&path) {
        Ok(Some(text)) => Ok(text),
        Ok(None) => legacy_usage(&path),
        Err(e) => Err(e.to_string()),
    };
    text.and_then(|t| calls_in(&t, &this_month())).unwrap_or(0)
}

/// Counts one Vision call against the monthly cap, or refuses past it. A
/// call that can't be counted isn't made, as the cap is there to avoid costs.
fn reserve_call(limit: u32) -> Result<u32, String> {
    reserve_at(&usage_path(), &this_month(), limit)
}

fn reserve_at(path: &std::path::Path, month: &str, limit: u32) -> Result<u32, String> {
    let mut n = 0;
    crate::base::storage::edit(path, |own| {
        let old = own.map_or_else(|| legacy_usage(path), |t| Ok(t.to_string()))?;
        let used = calls_in(&old, month)?;
        if used >= limit {
            return Err(format!("Monthly Vision limit reached ({used}/{limit}). See Settings → OCR."));
        }
        n = used + 1;
        let mut lines: Vec<String> = old.lines().filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != month)).map(str::to_string).collect();
        if lines.is_empty() {
            lines.push("; Google Cloud Vision calls per month, counted by Drawer".into());
        }
        lines.push(format!("{month}={n}"));
        Ok(lines.join("\n") + "\n")
    })
    .map_err(|e| e.about("the count of Vision calls"))?;
    Ok(n)
}

// ------------------------------------------------------------ vision ----

/// OCRs a PNG; returns the text (empty if none was found). Blocks.
pub fn vision(png: &[u8], cfg: &Settings) -> Result<String, String> {
    if !cfg.vision_key.is_set() {
        return Err("Set a Google Cloud Vision API key. See Settings → OCR.".into());
    }
    let n = reserve_call(cfg.vision_limit)?;
    crate::log!("Vision call {n}/{} this month, {} KB image", cfg.vision_limit, png.len() / 1024);
    let mut req = json!({"image": {"content": base64(png)}, "features": [{"type": "DOCUMENT_TEXT_DETECTION"}]});
    let hints: Vec<&str> = cfg.vision_langs.split(',').map(str::trim).filter(|h| !h.is_empty()).collect();
    if !hints.is_empty() {
        req["imageContext"] = json!({"languageHints": hints});
    }
    // Key in a header, not the URL, so it can't end up in logs.
    let j = http::post_json(VISION_URL, &[("x-goog-api-key", &cfg.vision_key.0)], &json!({"requests": [req]}), 60_000).map_err(|e| format!("Vision: {e}"))?;
    let r = &j["responses"][0];
    if let Some(m) = r["error"]["message"].as_str() {
        return Err(format!("Vision: {m}"));
    }
    Ok(r["fullTextAnnotation"]["text"].as_str().unwrap_or("").trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::*;

    #[test]
    fn base64_matches_rfc4648() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    /// A bitmap with some text drawn on it, like a snip.
    fn sample_bitmap() -> HBITMAP {
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, 300, 60);
            let old = SelectObject(dc, bmp);
            let rc = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 300, bottom: 60 };
            FillRect(dc, &rc, GetStockObject(WHITE_BRUSH) as HBRUSH);
            let text: Vec<u16> = "Hello שלום 123".encode_utf16().collect();
            TextOutW(dc, 10, 20, text.as_ptr(), text.len() as i32);
            SelectObject(dc, old);
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
            bmp
        }
    }

    #[test]
    fn png_encoding() {
        let png = hbitmap_to_png(sample_bitmap()).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }

    /// Hits the real API with a dummy key: expects Google's "API key not valid".
    #[test]
    #[ignore]
    fn vision_rejects_dummy_key() {
        let png = hbitmap_to_png(sample_bitmap()).unwrap();
        let mut s = Settings::default();
        s.vision_key = crate::settings::Secret("AIzaSyDUMMY-not-a-real-key-000000000000".into());
        s.vision_limit = u32::MAX;
        let err = vision(&png, &s).unwrap_err();
        println!("{err}");
        assert!(err.contains("API key not valid"), "{err}");
    }

    #[test]
    fn calls_are_counted_or_not_made() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("drawer-usage-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("drawer-usage.ini");
        let text = || fs::read_to_string(&path).unwrap();
        // langswap's count goes on, unless it can't be read
        let legacy = dir.join("langswap-usage.ini");
        fs::write(&legacy, [0xff]).unwrap();
        assert!(reserve_at(&path, "2026-12", 9).is_err() && !path.exists());
        fs::write(&legacy, "; calls\n2026-11=70\n2026-12=4\n").unwrap();
        assert_eq!(reserve_at(&path, "2026-12", 9), Ok(5));
        assert_eq!(text(), "; calls\n2026-11=70\n2026-12=5\n");
        // from here on it's ours that counts; each call once, to the limit
        let done: Vec<_> = std::thread::scope(|s| {
            let calls: Vec<_> = (0..6).map(|_| s.spawn(|| reserve_at(&path, "2026-12", 9))).collect();
            calls.into_iter().map(|c| c.join().unwrap()).collect()
        });
        assert_eq!(done.iter().filter(|r| r.is_ok()).count(), 4);
        assert!(done.iter().flat_map(|r| r.as_ref().err()).all(|e| e.contains("limit reached (9/9)")));
        assert_eq!(text(), "; calls\n2026-11=70\n2026-12=9\n");
        assert_eq!(reserve_at(&path, "2027-01", 9), Ok(1));
        // one that can't be read isn't 0, nor langswap's
        for bad in [&b"2026-12=8\n\xff"[..], b"2026-12=8x\n"] {
            fs::write(&path, bad).unwrap();
            assert!(reserve_at(&path, "2026-12", 9).is_err());
            assert_eq!(fs::read(&path).unwrap(), bad);
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(reserve_at(&path, "2026-12", 9).is_err() && path.is_dir());
        fs::remove_dir_all(&dir).unwrap();
    }
}
