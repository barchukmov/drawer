//! "Copy URL", for a source to offer where its item has a web address. The tray
//! copies it, as it does everything.

use crate::base::messages::{to_tray, ClipboardVerb, Request, ToTray};
use crate::base::notices::Problem;
use crate::core::commands::{Act, After, Offer};
use crate::core::content::web_address;
use crate::core::registry::Registry;
use crate::search::source::{offer, COPY_URL};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Internet shortcuts are a few lines; some carry more besides.
const MOST: u64 = 64 * 1024;

/// How a file's start is read: the disk, or a test's.
pub type Read = fn(&Path) -> io::Result<Vec<u8>>;

pub fn from_disk(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(MOST).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The offer, with `ask` to have the address copied.
pub fn copying(commands: &Registry, ask: impl Fn() -> Result<(), String> + Send + Sync + 'static) -> Option<Offer> {
    offer(commands, COPY_URL, Act::Work(Arc::new(move || {
        ask()?;
        Ok::<_, Problem>(After::Hide)
    })))
}

/// For an item that opens `target`. None if that's no web page.
pub fn copy(commands: &Registry, target: &str) -> Option<Offer> {
    let url = web(target)?;
    copying(commands, move || copy_known(&url))
}

/// For a file, by its name: whether an internet shortcut has an address shows
/// when it's copied.
pub fn copy_in(commands: &Registry, path: &Path, title: &str, read: Read) -> Option<Offer> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("url")) {
        return None;
    }
    let (path, title): (PathBuf, String) = (path.into(), title.into());
    copying(commands, move || copy_known(&in_file(&path, &title, read)?))
}

fn copy_known(url: &str) -> Result<(), String> {
    to_tray(&ToTray::Clipboard(Request { what: ClipboardVerb::CopyUrl, id: url.into() })).or_refused("The URL couldn't be copied.")
}

fn in_file(path: &Path, title: &str, read: Read) -> Result<String, String> {
    let bytes = read(path).map_err(|e| format!("Could not read {title}: {e}"))?;
    in_shortcut(&bytes).ok_or_else(|| format!("{title} has no URL."))
}

fn web(text: &str) -> Option<String> {
    web_address(text).map(Into::into)
}

/// The URL= line of an internet shortcut's [InternetShortcut] part.
fn in_shortcut(bytes: &[u8]) -> Option<String> {
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
    lines.find(|l| l.eq_ignore_ascii_case("[InternetShortcut]"))?;
    lines.take_while(|l| !l.starts_with('[')).filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim().eq_ignore_ascii_case("url")).and_then(|(_, v)| web(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses() {
        assert_eq!(web(" https://example.com/a?b=c#d "), Some("https://example.com/a?b=c#d".into()));
        assert_eq!(web("HTTP://EXAMPLE.com"), Some("HTTP://EXAMPLE.com".into()));
        for no in ["", "https://", "steam://rungameid/1", "file:///C:/a.txt", "example.com", "see https://example.com", "https://a b", "https:/שלום", r"C:\a.exe"] {
            assert_eq!(web(no), None, "{no}");
        }
    }

    #[test]
    fn internet_shortcuts() {
        let url = Some("https://example.com/?a=b".to_string());
        assert_eq!(in_shortcut(b"[{000214A0-0000-0000-C000-000000000046}]\r\nProp3=19,2\r\n[InternetShortcut]\r\nIDList=\r\nURL=https://example.com/?a=b\r\nIconIndex=0\r\n"), url);
        assert_eq!(in_shortcut("\u{feff}[internetshortcut]\nurl = https://example.com/?a=b".as_bytes()), url);
        let wide: Vec<u8> = "\u{feff}[InternetShortcut]\r\nURL=https://example.com/?a=b\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(in_shortcut(&wide), url);
        // a game's, one with no address, and an address of another part
        assert_eq!(in_shortcut(b"[InternetShortcut]\nURL=steam://rungameid/1\n"), None);
        assert_eq!(in_shortcut(b"[InternetShortcut]\nIconIndex=0\n[Other]\nURL=https://example.com\n"), None);
        assert_eq!(in_shortcut(b"[DEFAULT]\nBASEURL=https://example.com\nURL=https://example.com\n"), None);
        assert_eq!(in_shortcut(&[0xFF, 0xFE, 0x5B]), None);
    }

    /// Making the offer never reads.
    #[test]
    fn only_what_has_an_address_offers_it() {
        let r = crate::search::fake::commands();
        let no: Read = |_| panic!("read");
        let ids = |o: Option<Offer>| o.map(|o| o.meta.id.clone());
        assert_eq!(ids(copy(&r, "https://example.com/")).as_deref(), Some(COPY_URL));
        assert_eq!(ids(copy_in(&r, Path::new(r"C:\Example.URL"), "Example", no)).as_deref(), Some(COPY_URL));
        for other in ["steam://rungameid/1", r"C:\x.exe", ""] {
            assert!(copy(&r, other).is_none(), "{other}");
        }
        assert!(copy_in(&r, Path::new(r"C:\example.txt"), "example", no).is_none());
        assert!(copy(&Registry::default(), "https://example.com/").is_none()); // no such command
    }

    #[test]
    fn a_file_is_read_when_it_is_copied() {
        let read = |read| in_file(Path::new("x.url"), "Example", read);
        assert_eq!(read(|_| Ok(b"[InternetShortcut]\nURL=https://example.com/\n".to_vec())), Ok("https://example.com/".into()));
        assert_eq!(read(|_| Ok(b"[InternetShortcut]\nURL=steam://run/1\n".to_vec())), Err("Example has no URL.".into()));
        // Not the same as having none.
        assert!(read(|_| Err(io::ErrorKind::PermissionDenied.into())).unwrap_err().starts_with("Could not read Example"));

        let path = std::env::temp_dir().join(format!("drawer-links-test-{}.url", std::process::id()));
        std::fs::write(&path, vec![b'x'; MOST as usize + 9]).unwrap();
        let read = from_disk(&path).unwrap().len();
        std::fs::remove_file(&path).unwrap();
        assert!(read == MOST as usize && from_disk(&path).is_err());
    }
}
