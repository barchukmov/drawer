//! Screen snip -> PNG -> Google Cloud Vision DOCUMENT_TEXT_DETECTION.

use crate::base::{messages::Page, notices::{Button, Problem}};
use crate::http;
use crate::settings::Settings;
use serde_json::json;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::Foundation::SYSTEMTIME;

const VISION_URL: &str = "https://vision.googleapis.com/v1/images:annotate?fields=responses(fullTextAnnotation/text,error)";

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

/// Check the whole file before trusting any count. Even a line without
/// an equals sign could have been this month's counter.
fn calls_in(text: &str, month: &str) -> Result<u32, String> {
    let mut seen = std::collections::HashSet::new();
    let mut used = 0;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let damaged = || format!("The Vision usage file is damaged at line {}. Expected one YYYY-MM=count per month.", i + 1);
        let (key, count) = line.split_once('=').ok_or_else(damaged)?;
        let (key, count) = (key.trim(), count.trim());
        let (year, m) = key.split_once('-').ok_or_else(damaged)?;
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if year.len() != 4 || !digits(year) || m.len() != 2 || !digits(m) || !("01"..="12").contains(&m) || !digits(count) {
            return Err(damaged());
        }
        if !seen.insert(key) {
            return Err(format!("The Vision usage file is damaged. A month is listed twice at line {}.", i + 1));
        }
        let n = count.parse::<u32>().map_err(|_| damaged())?;
        if key == month {
            used = n;
        }
    }
    Ok(used)
}

pub fn used_this_month() -> Result<u32, String> {
    used_at(&usage_path(), &this_month())
}

fn used_at(path: &std::path::Path, month: &str) -> Result<u32, String> {
    let text = match crate::base::storage::read(path).map_err(|e| e.about("the count of Vision calls"))? {
        Some(text) => text,
        None => legacy_usage(path)?,
    };
    calls_in(&text, month)
}

/// Counts one Vision call against the monthly cap, or refuses past it. A
/// call that can't be counted isn't made, as the cap is there to avoid costs.
fn reserve_call(limit: u32) -> Result<u32, Problem> {
    reserve_at(&usage_path(), &this_month(), limit)
}

fn reserve_at(path: &std::path::Path, month: &str, limit: u32) -> Result<u32, Problem> {
    let mut n = 0;
    let mut button = None;
    crate::base::storage::edit(path, |own| {
        let old = own.map_or_else(|| legacy_usage(path), |t| Ok(t.to_string()))?;
        let used = calls_in(&old, month)?;
        if used >= limit {
            button = Some(Button::Settings(Page::Ocr));
            return Err(format!("Monthly Vision limit reached ({used}/{limit})."));
        }
        n = used + 1;
        let mut lines: Vec<String> = old.lines().filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != month)).map(str::to_string).collect();
        if lines.is_empty() {
            lines.push("; Google Cloud Vision calls per month, counted by Drawer".into());
        }
        lines.push(format!("{month}={n}"));
        Ok(lines.join("\n") + "\n")
    })
    .map_err(|e| Problem { text: e.about("the count of Vision calls"), button })?;
    Ok(n)
}

// ------------------------------------------------------------ vision ----

pub fn require_key(cfg: &Settings) -> Result<(), Problem> {
    if !cfg.vision_key.is_set() {
        return Err(Problem::new("Set a Google Cloud Vision API key.", Button::Settings(Page::Ocr)));
    }
    Ok(())
}

/// OCRs a PNG; returns the text (empty if none was found). Blocks.
pub fn vision(png: &[u8], cfg: &Settings) -> Result<String, Problem> {
    require_key(cfg)?;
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
        return Err(format!("Vision: {m}").into());
    }
    Ok(r["fullTextAnnotation"]["text"].as_str().unwrap_or("").trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::png::{hbitmap_to_png, tests::sample_bitmap};

    #[test]
    fn missing_key_opens_ocr_settings() {
        assert_eq!(vision(&[], &Settings::default()).unwrap_err().button, Some(Button::Settings(Page::Ocr)));
    }

    #[test]
    fn base64_matches_rfc4648() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(i.as_bytes()), o);
        }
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
        assert!(err.text.contains("API key not valid"), "{err}");
    }

    #[test]
    fn damaged_usage_is_unavailable_and_never_rewritten() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("drawer-usage-damaged-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("drawer-usage.ini");
        let legacy = dir.join("langswap-usage.ini");
        let month = "2026-12";
        assert_eq!(used_at(&path, month), Ok(0));
        assert_eq!(calls_in(" ; comment\r\n\r\n 2026-12 = 12 \r\n", month), Ok(12));
        for bad in [
            "2026-12=1\n2026-12=1000", "2026-12", "2026-12=1\n2026-11=2\n 2026-11 = 3",
            "2026-12=1\n2026-11=x", "2026-13=1", "2026-00=0", "2026-1=1", "x026-01=1",
            "2026-12=", "2026-12=+1", "2026-12=4294967296", "2026-12=1=2",
        ] {
            for file in [&legacy, &path] {
                fs::write(file, bad).unwrap();
                assert!(used_at(&path, month).is_err());
                assert!(reserve_at(&path, month, 1000).unwrap_err().text.contains("damaged"));
                assert_eq!(fs::read_to_string(file).unwrap(), bad);
                fs::remove_file(file).unwrap();
                assert!(!path.exists());
            }
        }
        fs::remove_dir_all(&dir).unwrap();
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
        assert!(done.iter().flat_map(|r| r.as_ref().err()).all(|e| e.button == Some(Button::Settings(Page::Ocr)) && e.text.contains("limit reached (9/9)")));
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
