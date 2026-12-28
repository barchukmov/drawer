//! What a captured or saved thing is, whichever list keeps it: a text, files
//! or an image, and where it came from. Everything shown about it (its title,
//! icon, colour) comes from here; the windows only draw it.
//!
//! A kept content's bigger parts stay in their files, named here. What says so
//! reads them, and belongs on a worker, never on a UI thread. The rest needs
//! only what's in memory.

use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub body: Body,
    pub origin: Origin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    Text(Text),
    Files(Vec<PathBuf>),
    Image(ImageRef),
}

#[derive(Clone, PartialEq, Eq)]
pub struct Text {
    /// The text; of one that's in `full`, only its start, to show and search.
    /// For all of it: [`Content::text`].
    pub start: String,
    pub full: Option<PathBuf>,
    /// The formatting it was copied with, as Windows' "HTML Format" and "Rich
    /// Text Format". No such file: it had none.
    pub html: Option<PathBuf>,
    pub rtf: Option<PathBuf>,
    /// Of the whole text.
    pub chars: usize,
    pub bytes: u64,
}

// It may be a password, and this may end up in the log.
impl std::fmt::Debug for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Text({} characters, full: {:?})", self.chars, self.full)
    }
}

/// An image in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRef {
    pub png: PathBuf,
    /// In pixels.
    pub size: (u32, u32),
    pub bytes: u64,
}

impl ImageRef {
    /// Smaller, for a preview.
    pub fn view(&self) -> PathBuf {
        self.png.with_extension("view.png")
    }

    /// A small square, for a row.
    pub fn icon(&self) -> PathBuf {
        self.png.with_extension("icon.png")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The program it was copied in.
    App(String),
    Screen,
    Dictation,
    Cleaned,
    Unknown,
}

impl Origin {
    /// `name`: the program's, empty if not known.
    pub fn app(name: String) -> Origin {
        if name.is_empty() { Origin::Unknown } else { Origin::App(name) }
    }

    /// The program's name; empty if not known.
    pub fn name(&self) -> &str {
        match self {
            Origin::App(name) => name,
            Origin::Screen | Origin::Dictation | Origin::Cleaned => "Drawer",
            Origin::Unknown => "",
        }
    }
}

/// A program's name.
impl From<String> for Origin {
    fn from(name: String) -> Origin {
        Origin::app(name)
    }
}

impl From<&str> for Origin {
    fn from(name: &str) -> Origin {
        Origin::app(name.into())
    }
}

/// What can be told from the text alone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Plain,
    Link,
    /// 0xRRGGBB
    Color(u32),
}

/// What stands before its title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Icon {
    /// This image.
    Picture(PathBuf),
    /// The icon Windows has for this file.
    OfFile(PathBuf),
    /// 0xRRGGBB
    Swatch(u32),
    /// A bundled icon's name.
    Sign(&'static str),
}

impl Content {
    /// A text that's in no file.
    pub fn plain(text: String, origin: Origin) -> Content {
        let (chars, bytes) = (text.chars().count(), text.len() as u64);
        Content { body: Body::Text(Text { start: text, full: None, html: None, rtf: None, chars, bytes }), origin }
    }

    /// Its name in a list.
    pub fn title(&self) -> String {
        match &self.body {
            Body::Text(t) => t.start.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(200).collect(),
            Body::Image(i) => format!("Image {} × {}", i.size.0, i.size.1),
            Body::Files(files) => {
                let first = files.first().map_or(String::new(), |f| file_name(&f.to_string_lossy()).to_string());
                match files.len() {
                    0 | 1 => first,
                    n => format!("{first} and {} more", n - 1),
                }
            }
        }
    }

    pub fn icon(&self) -> Icon {
        match &self.body {
            Body::Image(i) => Icon::Picture(i.icon()),
            Body::Files(files) => files.first().map_or(Icon::Sign("file"), |f| Icon::OfFile(f.clone())),
            Body::Text(_) => match self.look() {
                Look::Color(c) => Icon::Swatch(c),
                Look::Link => Icon::Sign("link"),
                Look::Plain if self.is_code() => Icon::Sign("code"),
                Look::Plain => Icon::Sign("file-text"),
            },
        }
    }

    /// A long text is always plain.
    pub fn look(&self) -> Look {
        match &self.body {
            Body::Text(t) if t.full.is_none() => look(&t.start),
            _ => Look::Plain,
        }
    }

    /// The address, if that's all it is.
    pub fn link(&self) -> Option<&str> {
        match &self.body {
            Body::Text(t) if self.look() == Look::Link => Some(t.start.trim()),
            _ => None,
        }
    }

    /// Copied in an editor or a terminal.
    pub fn is_code(&self) -> bool {
        const APPS: [&str; 8] = ["zed", "visual studio", "terminal", "powershell", "command processor", "sublime", "notepad++", "jetbrains"];
        let app = self.origin.name().to_lowercase();
        matches!(self.body, Body::Text(_)) && APPS.iter().any(|a| app.starts_with(a) || app.contains(&format!(" {a}")))
    }

    /// The files it's dragged out as; none for a text.
    pub fn files(&self) -> Vec<PathBuf> {
        match &self.body {
            Body::Files(files) => files.clone(),
            Body::Image(i) => vec![i.png.clone()],
            Body::Text(_) => Vec::new(),
        }
    }

    /// All of a text, None for anything else. Reads a long one's file.
    pub fn text(&self) -> Result<Option<Cow<'_, str>>, String> {
        match &self.body {
            Body::Text(t) => t.whole().map(Some),
            _ => Ok(None),
        }
    }
}

impl Text {
    /// All of it. Reads a long one's file.
    pub fn whole(&self) -> Result<Cow<'_, str>, String> {
        let Some(full) = &self.full else { return Ok(Cow::Borrowed(&self.start)) };
        let bytes = std::fs::read(full).map_err(|e| format!("Could not read the text: {e}"))?;
        Ok(Cow::Owned(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// Whether it was copied with formatting. Looks for the files.
    pub fn is_formatted(&self) -> bool {
        self.html.iter().chain(&self.rtf).any(|f| f.exists())
    }
}

/// A file that may not be there. One that can't be read is an error.
pub fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The last part of a path; of a drive, the drive.
pub fn file_name(path: &str) -> &str {
    path.trim_end_matches('\\').rsplit('\\').next().filter(|n| !n.is_empty()).unwrap_or(path)
}

/// A file's size, in short.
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

/// `text` if it's an address for a browser: not steam:// and the like.
pub fn web_address(text: &str) -> Option<&str> {
    let text = text.trim();
    let rest = ["https://", "http://"].iter().find_map(|s| text.get(..s.len()).filter(|t| t.eq_ignore_ascii_case(s)).map(|_| &text[s.len()..]))?;
    (!rest.is_empty() && !text.contains(|c: char| c.is_whitespace() || c.is_control())).then_some(text)
}

fn look(text: &str) -> Look {
    let t = text.trim();
    let link = t.starts_with("https://") || t.starts_with("http://");
    if link && !t.contains(char::is_whitespace) {
        return Look::Link;
    }
    color(t).map_or(Look::Plain, Look::Color)
}

/// `#RGB` or `#RRGGBB` as 0xRRGGBB.
fn color(t: &str) -> Option<u32> {
    let h = t.strip_prefix('#')?;
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let n = u32::from_str_radix(h, 16).ok()?;
    match h.len() {
        6 => Some(n),
        3 => Some((n >> 8 & 15) * 0x110000 | (n >> 4 & 15) * 0x1100 | (n & 15) * 0x11),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Content {
        Content::plain(text.into(), Origin::Unknown)
    }

    #[test]
    fn links_and_colors() {
        let look = |t: &str| plain(t).look();
        assert_eq!((look("https://a.b/c?d=e"), look("https://a.b and more")), (Look::Link, Look::Plain));
        assert_eq!((look("#E87D0D"), look("#fa0"), look("#12"), look("#zzz")), (Look::Color(0xE87D0D), Look::Color(0xFFAA00), Look::Plain, Look::Plain));
        assert_eq!((plain(" https://a.b \n").link(), plain("a.b").link()), (Some("https://a.b"), None));
        assert_eq!((plain("#fa0").icon(), plain("https://a.b").icon(), plain("a").icon()), (Icon::Swatch(0xFFAA00), Icon::Sign("link"), Icon::Sign("file-text")));
    }

    #[test]
    fn names_of_files() {
        assert_eq!((file_name("C:\\"), file_name("C:\\a\\b\\"), file_name("")), ("C:", "b", ""));
        let image = ImageRef { png: r"C:\clips\1-2.png".into(), size: (1, 1), bytes: 0 };
        assert_eq!((image.view(), image.icon()), (r"C:\clips\1-2.view.png".into(), r"C:\clips\1-2.icon.png".into()));
    }

    #[test]
    fn a_text_is_never_printed() {
        let c = Content::plain("hush".into(), Origin::app("Zed".into()));
        assert!(!format!("{c:?}").contains("hush"));
    }

    #[test]
    fn a_long_text_that_cannot_be_read_is_an_error() {
        let mut c = plain("the start");
        let Body::Text(t) = &mut c.body else { unreachable!() };
        t.full = Some(std::env::temp_dir().join("drawer-no-such-text.txt"));
        assert!(c.text().unwrap_err().starts_with("Could not read the text"));
    }
}
