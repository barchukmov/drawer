//! What Search shows of the selected file: the start of a text, a picture, or
//! a document's first page (`documents`).
//! Read on a thread of its own, so a slow disk or another program's thumbnail
//! maker holds up nothing but previews; only the newest request is read.

use super::documents::{self, Found};
use crate::media;
use crate::search::source;
use futures::channel::oneshot;
use gpui_kit::*;
use std::io::Read as _;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::SystemTime;

const TEXT_BYTES: u64 = 64 * 1024;
const TEXT_CHARS: usize = 12_000;
const TEXT_LINES: usize = 400;
const SVG_BYTES: u64 = 4 * 1024 * 1024;
/// Device pixels: the panel's width at 200%, more or less.
const PICTURE_PX: u32 = 1024;

const TEXTS: &[&str] = &[
    "txt", "md", "markdown", "log", "ini", "cfg", "conf", "csv", "tsv", "json", "jsonl", "json5", "toml", "yaml", "yml", "xml", "html", "htm", "css", "scss", "less", "js", "mjs", "cjs", "jsx", "ts",
    "tsx", "vue", "svelte", "rs", "py", "c", "cc", "cpp", "h", "hpp", "cs", "go", "java", "kt", "swift", "rb", "php", "lua", "luau", "sql", "sh", "ps1", "psm1", "bat", "cmd", "ahk", "jsxbin", "glsl",
    "hlsl", "wgsl", "tex", "srt", "vtt", "ass", "diff", "patch", "lock", "env", "gradle", "properties", "reg", "inf", "url", "rtf",
];

#[derive(Clone)]
pub enum Content {
    /// Still being read, and slow.
    Loading,
    Text(SharedString),
    Picture(Arc<RenderImage>),
    /// A video or sound, and its picture if it has one.
    Media(Option<Arc<RenderImage>>),
}

/// A file as it was when the search found it.
pub type Key = (PathBuf, Option<SystemTime>);

pub struct Preview {
    pub key: Key,
    pub size: Option<u64>,
    pub content: Content,
}

pub fn key(hit: &source::Preview) -> Key {
    (hit.path.clone(), hit.modified)
}

/// Whether a file may have a preview, by its name. Those without an extension
/// (LICENSE, .gitignore) often are texts; reading tells.
pub fn could(hit: &source::Preview) -> bool {
    !hit.is_dir && (super::views::is_image(&hit.path) || extension(&hit.path).is_none_or(|e| TEXTS.contains(&e.as_str()) || documents::is_document(&e) || is_media(&e)))
}

fn is_media(ext: &str) -> bool {
    media::is_video(ext) || media::is_sound(ext)
}

fn extension(path: &Path) -> Option<String> {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase())
}

type Job<S> = (PathBuf, S, oneshot::Sender<Option<Content>>);

/// The file's preview; none if it can't be read as what its name says, or a
/// newer request took its place. Dropped before it's there, it's given up.
pub async fn load(path: PathBuf, svg: SvgRenderer) -> Option<Content> {
    static READER: OnceLock<mpsc::Sender<Job<SvgRenderer>>> = OnceLock::new();
    let reader = READER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let run = move || {
            let _com = crate::platform::com::ComApartment::enter();
            serve(rx, read);
        };
        let _ = std::thread::Builder::new().name("previews".into()).spawn(run);
        tx
    });
    let (tx, rx) = oneshot::channel();
    reader.send((path, svg, tx)).ok()?;
    rx.await.ok().flatten()
}

/// Reads the newest request each time. The last argument of `read` says
/// whether anyone still waits for it.
fn serve<S>(requests: mpsc::Receiver<Job<S>>, read: impl Fn(&Path, S, &dyn Fn() -> bool) -> Option<Content>) {
    while let Ok(job) = requests.recv() {
        let (path, svg, done) = requests.try_iter().last().unwrap_or(job);
        if !done.is_canceled() {
            let content = read(&path, svg, &|| done.is_canceled());
            let _ = done.send(content);
        }
    }
}

fn read(path: &Path, svg: SvgRenderer, canceled: &dyn Fn() -> bool) -> Option<Content> {
    if extension(path).is_some_and(|e| is_media(&e)) {
        start_of(path, 1)?;
        let png = crate::platform::images::thumbnail_png(&path.to_string_lossy(), PICTURE_PX).or_else(|| documents::frame(path, PICTURE_PX, canceled));
        return Some(Content::Media(png.and_then(|b| Image::from_bytes(ImageFormat::Png, b).to_image_data(svg).ok())));
    }
    if let Some(ext) = extension(path).filter(|e| documents::is_document(e)) {
        start_of(path, 1)?; // it's on this disk
        let picture = |format, bytes| Image::from_bytes(format, bytes).to_image_data(svg.clone()).ok().map(Content::Picture);
        return match documents::read(path, &ext, PICTURE_PX, canceled) {
            Some(Found::Png(b)) => picture(ImageFormat::Png, b),
            Some(Found::Jpeg(b)) => picture(ImageFormat::Jpeg, b),
            Some(Found::Text(t)) => text_of(t.as_bytes()).map(|t| Content::Text(t.into())),
            // Its program may have given Windows a way.
            None => picture(ImageFormat::Png, crate::platform::images::thumbnail_png(&path.to_string_lossy(), PICTURE_PX)?),
        };
    }
    if super::views::is_image(path) {
        let image = if extension(path).as_deref() == Some("svg") {
            Image::from_bytes(ImageFormat::Svg, start_of(path, SVG_BYTES)?)
        } else {
            Image::from_bytes(ImageFormat::Png, crate::platform::images::thumbnail_png(&path.to_string_lossy(), PICTURE_PX)?)
        };
        return image.to_image_data(svg).ok().map(Content::Picture);
    }
    text_of(&start_of(path, TEXT_BYTES)?).map(|t| Content::Text(t.into()))
}

/// The first bytes of a file that's really on this disk: reading one that's
/// only in the cloud would download it.
fn start_of(path: &Path, limit: u64) -> Option<Vec<u8>> {
    const ELSEWHERE: u32 = 0x1000 | 0x4_0000 | 0x40_0000; // offline, recall on open, recall on read
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.file_attributes() & ELSEWHERE != 0 {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// The text in the first bytes of a file, cut to what's worth showing. None
/// if it's no text, or empty.
fn text_of(bytes: &[u8]) -> Option<String> {
    let wide = |of: fn([u8; 2]) -> u16| String::from_utf16_lossy(&bytes[2..].chunks_exact(2).map(|b| of([b[0], b[1]])).collect::<Vec<_>>());
    let all = if bytes.starts_with(&[0xFF, 0xFE]) {
        wide(u16::from_le_bytes)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        wide(u16::from_be_bytes)
    } else {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        if bytes.contains(&0) {
            return None;
        }
        // The last character may be cut in two.
        let whole = match std::str::from_utf8(bytes) {
            Err(e) if e.error_len().is_none() => &bytes[..e.valid_up_to()],
            _ => bytes,
        };
        String::from_utf8_lossy(whole).into_owned()
    };
    let mut text = String::new();
    let mut left = TEXT_CHARS;
    for line in all.lines().take(TEXT_LINES) {
        let line = line.replace('\t', "    ");
        text.extend(line.chars().take(left));
        left = left.saturating_sub(line.chars().count() + 1);
        if left == 0 {
            break;
        }
        text.push('\n');
    }
    let text = text.trim_end();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{could, mpsc, oneshot, serve, source, start_of, text_of, Content, TEXT_CHARS, TEXT_LINES};
    use crate::platform::process::fake::{until, LIMIT};

    /// As when another file is selected while one is read.
    #[test]
    fn reading_stops_once_nobody_waits() {
        let (requests, all) = mpsc::channel();
        let (told, reads) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            serve(all, |path, (), canceled| {
                let name = path.to_str().unwrap().to_string();
                told.send(name.clone()).unwrap();
                (name != "slow" || !until(canceled)).then(|| Content::Text(name.into()))
            })
        });
        let ask = |name: &str| {
            let (tx, rx) = oneshot::channel();
            requests.send((name.into(), (), tx)).unwrap();
            rx
        };
        let slow = ask("slow");
        assert_eq!(reads.recv_timeout(LIMIT).unwrap(), "slow");
        drop(ask("gone"));
        drop(slow);
        let next = futures::executor::block_on(ask("next")).unwrap();
        assert!(matches!(next, Some(Content::Text(t)) if t == "next"));
        drop(requests);
        reader.join().unwrap();
        // One nobody waited for wasn't begun.
        assert_eq!(reads.iter().collect::<Vec<_>>(), ["next"]);
    }

    #[test]
    fn reads_texts_in_their_encodings() {
        assert_eq!(text_of(b"one\r\n\ttwo\r\n").as_deref(), Some("one\n    two"));
        assert_eq!(text_of("\u{FEFF}שלום".as_bytes()).as_deref(), Some("שלום"));
        let utf16 = |f: fn(u16) -> [u8; 2]| "\u{FEFF}hé".encode_utf16().flat_map(f).collect::<Vec<u8>>();
        assert_eq!(text_of(&utf16(u16::to_le_bytes)).as_deref(), Some("hé"));
        assert_eq!(text_of(&utf16(u16::to_be_bytes)).as_deref(), Some("hé"));
        assert_eq!(text_of(&"aש".as_bytes()[..2]).as_deref(), Some("a")); // cut in two
        assert_eq!(text_of(b"MZ\x90\0\x03"), None);
        assert_eq!(text_of(b" \r\n"), None);
        assert_eq!(text_of(&[0xFF, 0xFE]), None);
    }

    #[test]
    fn long_texts_are_cut() {
        assert_eq!(text_of("x".repeat(60_000).as_bytes()).unwrap().chars().count(), TEXT_CHARS);
        assert_eq!(text_of("x\n".repeat(5000).as_bytes()).unwrap().lines().count(), TEXT_LINES);
    }

    #[test]
    fn only_texts_and_pictures() {
        let hit = |p: &str, is_dir| source::Preview { path: p.into(), is_dir, size: None, modified: None };
        for p in ["a.TXT", "a.rs", "a.png", "a.svg", "LICENSE", ".gitignore"] {
            assert!(could(&hit(p, false)), "{p}");
        }
        assert!(!could(&hit("a.exe", false)) && !could(&hit("a.zip", false)) && !could(&hit("src", true)));
        assert!(start_of(std::path::Path::new("Cargo.toml"), 9).is_some_and(|b| b == b"[package]"));
        assert!(start_of(std::path::Path::new("src"), 9).is_none());
    }
}
