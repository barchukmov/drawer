//! The web address of a result, if it has one, for "Copy URL".

use super::sources::actions::ActionHit;
use super::sources::apps::AppHit;
use super::sources::everything::FileHit;
use crate::base::messages::LinkMark;
use crate::clipboard::Do;
use crate::core::content::web_address;
use crate::base::refs::SAVED;
use crate::search::item::Item;
use crate::saved_texts::{self, Now, SavedId};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

/// Internet shortcuts are a few lines; some carry more besides.
const MOST: u64 = 64 * 1024;

/// Where a result's address is.
#[derive(Clone, Debug, PartialEq)]
pub enum Address {
    Known(String),
    /// In a saved item. It may be a key, so nobody but the tray
    /// gets to see it, and it stays out of the clipboard history. And the link
    /// it was, as it may hold something else by the time it's copied.
    Saved(SavedId, LinkMark),
    /// In an internet shortcut, if it's a web page's.
    InFile(PathBuf),
}

/// By what's loaded and the file's name: whether an internet shortcut has one
/// shows when it's copied.
pub fn of(item: &Item) -> Option<Address> {
    if let Some(hit) = item.data::<ActionHit>() {
        let url = web(hit.text.as_deref()?)?;
        return Some(match &*item.source {
            SAVED => Address::Saved(SavedId::of_ref(&item.id)?, LinkMark::of(&url)),
            _ => Address::Known(url),
        });
    }
    if let Some(hit) = item.data::<FileHit>() {
        let shortcut = !hit.is_dir && hit.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("url"));
        return shortcut.then(|| Address::InFile(hit.path.clone()));
    }
    web(item.data::<AppHit>()?.target.as_deref()?).map(Address::Known)
}

/// How a file's start is read: the disk, or a test's.
pub type Read = fn(&Path) -> io::Result<Vec<u8>>;

pub fn from_disk(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(MOST).read_to_end(&mut bytes)?;
    Ok(bytes)
}

impl Address {
    /// What to ask the tray for, to copy it. `title`: the item's. `saved`:
    /// the saved items, as they are now.
    pub fn copying(&self, title: &str, read: Read, saved: impl FnOnce() -> Result<Now, String>) -> Result<(Do, String), String> {
        match self {
            Address::Known(url) => Ok((Do::CopyUrl, url.clone())),
            // The tray looks again when it's its turn.
            Address::Saved(id, link) => {
                let now = saved()?;
                saved_texts::same_link(now.get(id).ok_or("That saved item is gone.")?, *link)?;
                Ok((Do::CopySavedLink(*link), id.as_str().into()))
            }
            Address::InFile(path) => {
                let bytes = read(path).map_err(|e| format!("Could not read {title}: {e}"))?;
                Ok((Do::CopyUrl, in_shortcut(&bytes).ok_or_else(|| format!("{title} has no URL."))?))
            }
        }
    }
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
    use crate::saved_texts::tests::now_with;
    use std::sync::Arc;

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

    #[test]
    fn of_items() {
        let known = |url: &str| Some(Address::Known(url.into()));
        let app = |target: Option<&str>| {
            let hit = AppHit { parsing: "x".into(), target: target.map(Into::into), package_dir: None, store: false, icon: None };
            of(&Item::new("apps", "app", "x".into(), "X".into(), String::new(), 0, Arc::new(hit)))
        };
        assert_eq!(app(Some("https://example.com/")), known("https://example.com/"));
        assert_eq!((app(Some("steam://rungameid/1")), app(Some(r"C:\x.exe")), app(None)), (None, None, None));

        let action = |source, id: &str, text: Option<&str>| {
            let hit = ActionHit { icon: "x".into(), text: text.map(Into::into) };
            of(&Item::new(source, "action", id.into(), "X".into(), String::new(), 0, Arc::new(hit)))
        };
        let pattern = |text| action("patterns", "pattern:x:y", text);
        assert_eq!((pattern(Some("https://example.com/")), pattern(Some("me@example.com")), pattern(None)), (known("https://example.com/"), None, None));
        // Of a saved one, only its id goes on, and which link it was.
        assert_eq!(action("texts", "saved:1-1", Some("https://example.com/?key=1")), Some(Address::Saved(SavedId::parse("1-1").unwrap(), LinkMark::of("https://example.com/?key=1"))));

        let file = |path: &str, is_dir| of(&Item::new("everything", "file", path.into(), "x".into(), String::new(), 0, Arc::new(FileHit { path: path.into(), is_dir, size: None, modified: None })));
        assert_eq!(file(r"C:\Example.URL", false), Some(Address::InFile(r"C:\Example.URL".into())));
        assert_eq!((file(r"C:\example.txt", false), file(r"C:\folder.url", true)), (None, None));
    }

    /// The row may be minutes old: Settings changed what's saved meanwhile.
    #[test]
    fn a_saved_link_is_looked_up_again_when_it_is_copied() {
        let link = LinkMark::of("https://a.b/?key=1");
        let copying = |now: Result<Now, String>| Address::Saved(SavedId::parse("1-1").unwrap(), link).copying("Key", |_| panic!("read"), || now);
        let holds = |text| Ok(now_with(&[("Key", text)]));
        assert_eq!(copying(holds("https://a.b/?key=1")), Ok((Do::CopySavedLink(link), "1-1".into())));
        assert_eq!(copying(holds("hunter2")), Err("Key has changed. Search again.".into()));
        assert_eq!(copying(holds("https://a.b/?key=2")), Err("Key has changed. Search again.".into()));
        assert!(copying(Ok(Now::default())).is_err());
        assert_eq!(copying(Err("unreadable".into())), Err("unreadable".into()));
    }

    #[test]
    fn a_file_is_read_when_it_is_copied() {
        let copying = |at: Address, read| at.copying("Example", read, || panic!("asked"));
        let file = || Address::InFile("x.url".into());
        assert_eq!(copying(file(), |_| Ok(b"[InternetShortcut]\nURL=https://example.com/\n".to_vec())), Ok((Do::CopyUrl, "https://example.com/".into())));
        assert_eq!(copying(file(), |_| Ok(b"[InternetShortcut]\nURL=steam://run/1\n".to_vec())), Err("Example has no URL.".into()));
        // Not the same as having none.
        assert!(copying(file(), |_| Err(io::ErrorKind::PermissionDenied.into())).unwrap_err().starts_with("Could not read Example"));
        let no: Read = |_| panic!("read");
        assert_eq!(copying(Address::Known("https://a.b".into()), no), Ok((Do::CopyUrl, "https://a.b".into())));

        let path = std::env::temp_dir().join(format!("drawer-links-test-{}.url", std::process::id()));
        std::fs::write(&path, vec![b'x'; MOST as usize + 9]).unwrap();
        let read = from_disk(&path).unwrap().len();
        std::fs::remove_file(&path).unwrap();
        assert!(read == MOST as usize && from_disk(&path).is_err());
    }
}
