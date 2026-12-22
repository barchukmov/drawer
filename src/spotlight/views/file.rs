//! Files and folders: an icon by type, name over folder; expanded, the
//! full path, size, age and what the keys do.

use crate::spotlight::item::Item;
use crate::spotlight::keys::{self, Command};
use crate::spotlight::sources::everything::FileHit;
use crate::spotlight::view::ItemView;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _};
use gpui_kit::*;
use std::time::SystemTime;

pub struct File;

fn icon_name(hit: &FileHit) -> &'static str {
    if hit.is_dir {
        return if hit.path.parent().is_none() { "hard-drive" } else { "folder" };
    }
    let ext = hit.path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "heic" | "psd" | "tif" | "tiff" => "file-image",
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

pub fn size_text(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024. && u < UNITS.len() - 1 {
        v /= 1024.;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else if v < 10. { format!("{v:.1} {}", UNITS[u]) } else { format!("{v:.0} {}", UNITS[u]) }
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

pub(super) fn fact(label: &'static str, value: String, cx: &App) -> impl IntoElement {
    h_flex()
        .gap_3()
        .min_w_0()
        .child(div().w(px(72.)).flex_shrink_0().text_color(cx.theme().muted_foreground).child(label))
        .child(div().min_w_0().truncate().child(value))
}

/// The keys for a command, if it has any.
pub(crate) fn key_hint(command: Command, what: &'static str, cx: &App) -> Option<Div> {
    let keys = keys::hint(command)?;
    let keys = div().px_1().rounded(px(4.)).bg(cx.theme().muted).text_color(cx.theme().foreground).child(keys);
    Some(h_flex().gap_1().child(keys).child(what))
}

impl ItemView for File {
    fn row(&self, item: &Item, cx: &App) -> AnyElement {
        let Some(hit) = item.data::<FileHit>() else { return super::plain::Plain.row(item, cx) };
        // The icon already says folder or file; files get their size.
        let right = match (hit.is_dir, hit.size) {
            (false, Some(n)) => size_text(n),
            _ => String::new(),
        };
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_3()
            .items_center()
            .child(super::lead(item, cx, || super::icon(icon_name(hit)).size(px(18.)).text_color(cx.theme().muted_foreground).into_any_element()))
            .child(super::two_lines(item, cx))
            .child(div().flex_shrink_0().text_xs().text_color(cx.theme().muted_foreground).child(right))
            .into_any_element()
    }

    fn preview(&self, item: &Item, cx: &App) -> Option<AnyElement> {
        let hit = item.data::<FileHit>()?;
        let name = hit.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| hit.path.display().to_string());
        let folder = hit.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
        let ext = hit.path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let is_image = !hit.is_dir && matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico");
        let muted = cx.theme().muted_foreground;
        let mut facts = v_flex().w_full().gap_1().child(fact("Folder", folder, cx));
        if let Some(n) = hit.size.filter(|_| !hit.is_dir) {
            facts = facts.child(fact("Size", format!("{} ({n} bytes)", size_text(n)), cx));
        }
        if let Some(t) = hit.modified {
            facts = facts.child(fact("Modified", ago(t), cx));
        }
        if hit.run_count > 0 {
            facts = facts.child(fact("Opened", format!("{} time{} from search", hit.run_count, if hit.run_count == 1 { "" } else { "s" }), cx));
        }
        let body = div().id("file-preview").flex_1().min_h_0().p_3().text_sm();
        let (facts, image_facts) = if is_image { (None, Some(facts)) } else { (Some(facts), None) };
        let body = if is_image {
            body.flex().items_center().justify_center().child(img(hit.path.clone()).max_w_full().max_h_full().object_fit(ObjectFit::ScaleDown))
        } else {
            body.overflow_y_scroll().child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(super::icon(icon_name(hit)).size(px(48.)).text_color(muted))
                    .child(div().max_w_full().truncate().child(name.clone()))
                    .children(facts),
            )
        };
        let about = match (hit.is_dir, hit.size) {
            (false, Some(n)) => size_text(n),
            (true, _) => "Folder".to_string(),
            _ => String::new(),
        };
        let mut strip = v_flex()
            .px_3()
            .py_2()
            .min_w_0()
            .text_xs()
            .child(div().truncate().child(name))
            .child(div().truncate().text_color(muted).child(about));
        if let Some(facts) = image_facts {
            strip = strip.child(div().pt_1().child(facts));
        }
        Some(v_flex().size_full().min_w_0().child(body).child(strip).into_any_element())
    }
}
