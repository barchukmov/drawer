//! Bringing over CopyQ's history (`drawer.exe --import-copyq`): CopyQ writes
//! its items out, and they go after ours, as older copies.

use super::picture::Picture;
use super::store::Copied;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// Run by CopyQ: each item of its first tab as `<row>.txt`, `.html` and
/// `.png` in DIR, newest first, then the number of rows in `count`.
const EXPORT: &str = r#"
var dir = 'DIR';
function put(name, data) {
    var f = new File(dir + name);
    if (!f.openWriteOnly()) throw 'Could not write ' + dir + name;
    f.write(data);
    f.close();
}
tab(tab()[0]);
for (var i = 0; i < size(); i++) {
    var item = getItem(i);
    if (item['text/plain'] !== undefined) put(i + '.txt', item['text/plain']);
    if (item['text/html'] !== undefined) put(i + '.html', item['text/html']);
    if (item['image/png'] !== undefined) put(i + '.png', item['image/png']);
}
put('count', String(size()));
"#;

pub fn exe() -> Option<PathBuf> {
    let installed = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].into_iter().filter_map(std::env::var_os).flat_map(|d| {
        let d = PathBuf::from(d);
        [d.join("CopyQ"), d.join("Programs").join("CopyQ")]
    });
    let on_path = std::env::var_os("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>());
    installed.chain(on_path).map(|d| d.join("copyq.exe")).find(|p| p.is_file())
}

/// CopyQ's items, newest first. `dir` is made for them and removed again.
pub fn items(exe: &Path, dir: &Path) -> Result<Vec<Copied>, String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let found = export(exe, dir);
    let _ = std::fs::remove_dir_all(dir);
    found
}

fn export(exe: &Path, dir: &Path) -> Result<Vec<Copied>, String> {
    // CopyQ takes backslashes, in its arguments too, for escapes.
    let slashed = dir.to_string_lossy().replace('\\', "/");
    let script = dir.join("export.js");
    std::fs::write(&script, EXPORT.replace("DIR", &format!("{}/", slashed.replace('\'', "\\'")))).map_err(|e| format!("Could not write {}: {e}", script.display()))?;
    let out = std::process::Command::new(exe).arg("source").arg(format!("{slashed}/export.js")).creation_flags(CREATE_NO_WINDOW).output().map_err(|e| format!("Could not run CopyQ: {e}"))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("it didn't say why");
        return Err(format!("CopyQ couldn't hand its history over ({said}). Is it running?"));
    }
    let count: usize = std::fs::read_to_string(dir.join("count")).ok().and_then(|c| c.trim().parse().ok()).ok_or("CopyQ didn't hand its history over.")?;
    let mut items = Vec::new();
    for row in 0..count {
        let read = |what: &str| std::fs::read(dir.join(format!("{row}.{what}"))).ok();
        if let Some(png) = read("png") {
            if let Some(picture) = Picture::from_png(&png) {
                items.push(Copied::Image { png, picture });
                continue;
            }
        }
        let Some(text) = read("txt").map(|t| String::from_utf8_lossy(&t).into_owned()) else { continue };
        if !text.trim().is_empty() {
            items.push(Copied::Text { text, html: read("html").map(|h| cf_html(&h)), rtf: None });
        }
    }
    Ok(items)
}

/// HTML as Windows' "HTML Format" has it: a header that says where the
/// document and the copied part of it are.
pub fn cf_html(html: &[u8]) -> Vec<u8> {
    if html.starts_with(b"Version:") {
        return html.to_vec();
    }
    let (start, end) = ("<!--StartFragment-->", "<!--EndFragment-->");
    let html = String::from_utf8_lossy(html);
    let doc = if html.contains(start) { html.into_owned() } else { format!("<html><body>{start}{html}{end}</body></html>") };
    let head = |a: usize, b: usize, c: usize, d: usize| format!("Version:0.9\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n");
    let n = head(0, 0, 0, 0).len();
    let from = doc.find(start).map_or(0, |i| i + start.len());
    let to = doc[from..].find(end).map_or(doc.len(), |i| from + i);
    let mut out = head(n, n + doc.len(), n + from, n + to).into_bytes();
    out.extend_from_slice(doc.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::cf_html;

    #[test]
    fn html_gets_its_header() {
        for html in ["<b>שלום</b>", "<html><body><!--StartFragment--><b>שלום</b><!--EndFragment--></body></html>"] {
            let out = String::from_utf8(cf_html(html.as_bytes())).unwrap();
            let at = |key: &str| out.lines().find_map(|l| l.strip_prefix(key)).unwrap().parse::<usize>().unwrap();
            assert_eq!(&out[at("StartFragment:")..at("EndFragment:")], "<b>שלום</b>");
            assert_eq!(&out[at("StartHTML:")..at("EndHTML:")], &out[out.find("<html>").unwrap()..]);
        }
        assert_eq!(cf_html(b"Version:0.9\r\n"), b"Version:0.9\r\n");
    }
}
