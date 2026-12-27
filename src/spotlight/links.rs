//! The web address of a result, if it has one, for "Copy URL".

use super::item::Item;
use super::sources::apps::AppHit;
use super::sources::everything::FileHit;
use crate::{patterns, saved_texts};
use std::io::Read as _;
use std::path::Path;

/// Internet shortcuts are a few lines; some carry more besides.
const MOST: u64 = 64 * 1024;

/// Reads the file of an internet shortcut: only when it's asked for.
pub fn url_of(item: &Item) -> Option<String> {
    if item.source == saved_texts::SOURCE {
        return web(&saved_texts::link(&item.id)?);
    }
    if item.source == patterns::SOURCE {
        return web(&patterns::by_item_id(&item.id)?.1);
    }
    if let Some(hit) = item.data::<FileHit>() {
        return if hit.is_dir { None } else { of_file(&hit.path) };
    }
    web(item.data::<AppHit>()?.target.as_deref()?)
}

/// `text` if it's an address for a browser: not steam:// and the like.
fn web(text: &str) -> Option<String> {
    let text = text.trim();
    let rest = ["https://", "http://"].iter().find_map(|s| text.get(..s.len()).filter(|t| t.eq_ignore_ascii_case(s)).map(|_| &text[s.len()..]))?;
    (!rest.is_empty() && !text.contains(|c: char| c.is_whitespace() || c.is_control())).then(|| text.into())
}

fn of_file(path: &Path) -> Option<String> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("url")) {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(MOST).read_to_end(&mut bytes).ok()?;
    in_shortcut(&bytes)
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
        let app = |target: Option<&str>| {
            let hit = AppHit { parsing: "x".into(), target: target.map(Into::into), package_dir: None, store: false, icon: None };
            url_of(&Item::new("apps", "app", "x".into(), "X".into(), String::new(), 0, Arc::new(hit)))
        };
        assert_eq!(app(Some("https://example.com/")), Some("https://example.com/".into()));
        assert_eq!((app(Some("steam://rungameid/1")), app(Some(r"C:\x.exe")), app(None)), (None, None, None));

        let (p, text) = patterns::matching("youtu.be/jNQXAC9IVRw").next().unwrap();
        let video = Item::new(patterns::SOURCE, "action", patterns::item_id(p, &text), p.title.into(), String::new(), 0, Arc::new(()));
        assert_eq!(url_of(&video), Some("https://www.youtube.com/watch?v=jNQXAC9IVRw".into()));

        let dir = std::env::temp_dir().join(format!("drawer-links-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, "[InternetShortcut]\r\nURL=https://example.com/\r\n").unwrap();
            let id = path.display().to_string();
            url_of(&Item::new("everything", "file", id, name.into(), String::new(), 0, Arc::new(FileHit { path, is_dir: false, size: None, modified: None })))
        };
        assert_eq!((file("Example.URL"), file("example.txt")), (Some("https://example.com/".into()), None));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
