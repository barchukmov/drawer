//! Screen snip -> PNG -> Google Cloud Vision DOCUMENT_TEXT_DETECTION.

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

/// Vision calls made this month, from the local counter.
pub fn used_this_month() -> u32 {
    let month = this_month();
    crate::settings::read_with_legacy("drawer-usage.ini", "langswap-usage.ini").ok_or(())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == month)
        .and_then(|(_, v)| v.trim().parse().ok())
        .unwrap_or(0)
}

/// Counts one Vision call against the monthly cap, or refuses past it.
fn reserve_call(limit: u32) -> Result<u32, String> {
    let used = used_this_month();
    if used >= limit {
        return Err(format!("Monthly Vision limit reached ({used}/{limit}). See Settings → OCR."));
    }
    let month = this_month();
    let old = crate::settings::read_with_legacy("drawer-usage.ini", "langswap-usage.ini").ok_or(()).unwrap_or_default();
    let mut lines: Vec<String> = old.lines().filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != month)).map(str::to_string).collect();
    if lines.is_empty() {
        lines.push("; Google Cloud Vision calls per month, counted by Drawer".into());
    }
    lines.push(format!("{month}={}", used + 1));
    let _ = std::fs::write(usage_path(), lines.join("\n") + "\n");
    Ok(used + 1)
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
    use crate::platform::png::{hbitmap_to_png, tests::sample_bitmap};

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
        assert!(err.contains("API key not valid"), "{err}");
    }
}
