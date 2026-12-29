//! Files and folders: an icon by type (images: the picture), and what their
//! previews say of them.

use crate::spotlight::keys;
use gpui_kit::component::{h_flex, ActiveTheme as _};
use gpui_kit::*;
use std::path::Path;
use std::time::SystemTime;

const IMAGES: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "ico", "heic", "psd", "tif", "tiff"];

pub fn is_image(path: &Path) -> bool {
    path.extension().is_some_and(|e| IMAGES.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
}

fn icon_name(path: &Path, is_dir: bool) -> &'static str {
    if is_dir {
        return if path.parent().is_none() { "hard-drive" } else { "folder" };
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        e if IMAGES.contains(&e) => "file-image",
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "aep" | "prproj" => "file-video-camera",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" => "file-music",
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "zst" => "file-archive",
        "rs" | "js" | "ts" | "tsx" | "py" | "c" | "cpp" | "h" | "cs" | "go" | "java" | "json" | "toml" | "yaml" | "yml" | "html" | "css" | "ps1" | "sh" | "svelte" => "file-code",
        "xlsx" | "xls" | "csv" | "tsv" | "ods" => "file-spreadsheet",
        "txt" | "md" | "pdf" | "doc" | "docx" | "rtf" | "log" | "ini" => "file-text",
        "exe" | "lnk" | "msi" | "bat" | "cmd" => "app-window",
        _ => "file",
    }
}

/// The picture of an image file, or else the icon of its type.
pub(super) fn sign(path: &Path, is_dir: bool, modified: Option<SystemTime>, cx: &App) -> AnyElement {
    let name = icon_name(path, is_dir);
    let picture = if name == "file-image" { crate::icons::thumbnail(path, modified, cx) } else { None };
    match picture {
        // Larger than the icon's box, evenly on all sides: titles stay in line.
        Some(p) => div()
            .size(px(32.))
            .flex_shrink_0()
            .rounded(px(5.))
            .bg(cx.theme().muted)
            .child(img(p).size_full().rounded(px(5.)).object_fit(ObjectFit::Cover))
            .into_any_element(),
        None => super::icon(name).size(px(18.)).text_color(cx.theme().muted_foreground).into_any_element(),
    }
}

pub fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    let plural = |n: u64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match s {
        0..60 => "just now".into(),
        60..3600 => plural(s / 60, "minute"),
        3600..86400 => plural(s / 3600, "hour"),
        86400..2_592_000 => plural(s / 86400, "day"),
        2_592_000..31_536_000 => plural(s / 2_592_000, "month"),
        _ => plural(s / 31_536_000, "year"),
    }
}

/// The keys for a command, if it has any.
pub(crate) fn key_hint(id: &str, what: impl IntoElement, cx: &App) -> Option<Div> {
    let keys = keys::hint(id)?;
    let keys = div().px_1().rounded(px(4.)).bg(cx.theme().muted).text_color(cx.theme().foreground).child(keys);
    Some(h_flex().gap_1().child(keys).child(what))
}
