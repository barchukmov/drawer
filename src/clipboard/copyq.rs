//! Bringing over CopyQ's history (`drawer.exe --import-copyq`): CopyQ writes
//! its items out, and they go after ours, as older copies.

use super::picture::Picture;
use super::picture::Copied;
use crate::core::content::read_optional;
use crate::media;
use crate::platform::process::Helper;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The longest CopyQ gets to write its items out. A long history with many
/// images takes it a while.
pub const EXPORT_TIME: Duration = Duration::from_secs(5 * 60);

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

/// CopyQ's items, newest first; all of them, or an error. `dir` is made for them
/// and removed again. Nobody else can use it meanwhile, in any process.
pub fn items(exe: &Path, dir: &Path, time: Duration, canceled: &dyn Fn() -> bool) -> Result<Vec<Copied>, String> {
    let failed = |e: std::io::Error| format!("Could not create {}: {e}", dir.display());
    std::fs::create_dir_all(dir.parent().unwrap_or(dir)).map_err(failed)?;
    let _alone = alone(dir)?;
    let _ = std::fs::remove_dir_all(dir); // of one that was cut off
    // Another folder each time: should CopyQ go on with a script that we gave
    // up, it can't write to a folder that's gone, nor among the next one's items.
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let own = dir.join(format!("{}-{}", std::process::id(), since.as_nanos()));
    std::fs::create_dir_all(&own).map_err(failed)?;
    let found = export(exe, &own, time, canceled);
    let _ = std::fs::remove_dir_all(dir);
    found
}

/// Holds the folder until it's dropped, or the process ends.
fn alone(dir: &Path) -> Result<File, String> {
    let failed = |e| format!("Could not begin: {e}");
    let lock = File::options().write(true).create(true).truncate(false).open(dir.with_extension("lock")).map_err(failed)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err("Another Drawer is bringing CopyQ's history over already.".into()),
        Err(TryLockError::Error(e)) => Err(failed(e)),
    }
}

fn export(exe: &Path, dir: &Path, time: Duration, canceled: &dyn Fn() -> bool) -> Result<Vec<Copied>, String> {
    // CopyQ takes backslashes, in its arguments too, for escapes.
    let slashed = dir.to_string_lossy().replace('\\', "/");
    let script = dir.join("export.js");
    std::fs::write(&script, EXPORT.replace("DIR", &format!("{}/", slashed.replace('\'', "\\'")))).map_err(|e| format!("Could not write {}: {e}", script.display()))?;
    let out = Helper::new(exe).args(["source".to_string(), format!("{slashed}/export.js")]).timeout(time).run(canceled).map_err(|e| media::unfinished(e, "CopyQ"))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("it didn't say why");
        return Err(format!("CopyQ couldn't hand its history over ({said}). Is it running?"));
    }
    let count: usize = std::fs::read_to_string(dir.join("count")).ok().and_then(|c| c.trim().parse().ok()).ok_or("CopyQ didn't hand its history over.")?;
    let mut items = Vec::new();
    for row in 0..count {
        if canceled() {
            return Err("Canceled".into());
        }
        // One that's there but can't be read isn't one CopyQ hasn't.
        let read = |what: &str| read_optional(&dir.join(format!("{row}.{what}"))).map_err(|e| format!("Could not read what CopyQ handed over: {e}"));
        if let Some(png) = read("png")? {
            if let Some(picture) = Picture::from_png(&png) {
                items.push(Copied::Image { png, picture });
                continue;
            }
        }
        let Some(text) = read("txt")?.map(|t| String::from_utf8_lossy(&t).into_owned()) else { continue };
        if !text.trim().is_empty() {
            items.push(Copied::Text { text, html: read("html")?.map(|h| cf_html(&h)), rtf: None });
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
pub(super) mod tests {
    use super::*;
    use crate::platform::process::fake::{self, until, Tool, LIMIT};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// No test, but that CopyQ: it has "one" and "two".
    #[test]
    fn fake_copyq() {
        let Some(run) = fake::playing() else { return };
        assert!(run.args.contains("source"));
        let script = Path::new(run.args[run.args.find(":/").unwrap() - 1..].trim().trim_matches('"'));
        assert!(script.is_file());
        let dir = script.parent().unwrap();
        std::fs::write(dir.join("0.txt"), "one").unwrap();
        run.write(&dir.join("1.txt"), b"two");
        std::fs::write(dir.join("count"), "2").unwrap();
        run.end(0);
    }

    pub fn fake_copyq_in(name: &str) -> Tool {
        Tool::new(name, "clipboard::copyq::tests::fake_copyq")
    }

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("drawer-test-copyq-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Temp(dir)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn texts(items: Vec<Copied>) -> Vec<String> {
        items.into_iter().map(|c| if let Copied::Text { text, .. } = c { text } else { panic!() }).collect()
    }

    fn all() -> Result<Vec<String>, String> {
        Ok(vec!["one".into(), "two".into()])
    }

    #[test]
    fn a_copyq_that_hangs_is_ended_and_leaves_nothing() {
        let (t, tool) = (Temp::new("hangs"), fake_copyq_in("copyq-hangs"));
        let dir = t.0.join("copyq");
        let get = |time, canceled: &dyn Fn() -> bool| items(&tool.exe(), &dir, time, canceled).map(texts);
        tool.hang_at(1);
        // Well before it would end by itself, and with one item written.
        assert_eq!(get(LIMIT * 2, &|| tool.hangs()), Err("Canceled".into()));
        assert!(!dir.exists());
        assert_eq!(get(LIMIT, &|| false), all());
        assert_eq!(get(Duration::ZERO, &|| false), Err("CopyQ took too long".into()));
        assert!(!dir.exists());
        // What one that was cut off left there isn't taken for its items.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("0.txt"), "stale").unwrap();
        assert_eq!(get(LIMIT, &|| false), all());
        assert!(!dir.exists());
    }

    /// The lock is the same for another process.
    #[test]
    fn two_never_share_the_folder() {
        let (t, tool) = (Temp::new("shared"), fake_copyq_in("copyq-shared"));
        let (dir, stop) = (t.0.join("copyq"), AtomicBool::new(false));
        tool.hang_at(1);
        std::thread::scope(|s| {
            let first = s.spawn(|| items(&tool.exe(), &dir, LIMIT * 2, &|| stop.load(Ordering::SeqCst)).map(texts));
            let began = until(|| tool.hangs());
            let second = items(&tool.exe(), &dir, LIMIT, &|| false).map(texts);
            let there = std::fs::read_dir(&dir).map_or(0, |d| d.count());
            stop.store(true, Ordering::SeqCst);
            assert!(began && second.unwrap_err().starts_with("Another Drawer"));
            assert_eq!((there, tool.runs().len()), (1, 1)); // the first one's is as it was
            assert_eq!(first.join().unwrap(), Err("Canceled".into()));
        });
        assert_eq!(items(&tool.exe(), &dir, LIMIT, &|| false).map(texts), all());
    }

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
