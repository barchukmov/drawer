//! Things to do with a text of a certain form: paste a link into the search
//! window, and what can be done with it is offered. Where an [action]
//! (crate::actions) is found by its name, one of these is found by what was
//! typed or pasted. Adding one is adding an entry to [`ALL`].
//!
//! The search window's process recognises the text (its "patterns" source) and
//! hands it to the tray ([`ask_tray`]), which recognises it again before it
//! runs: any process can send one. It runs there as a task (`crate::tasks`),
//! off the UI thread, for as long as it takes.

use crate::tasks::{self, Finished, Task};
use windows_sys::Win32::Foundation::HWND;

/// The search window's source of these.
pub const SOURCE: &str = "patterns";
/// Item ids are `pattern:<id>:<text>`.
const PREFIX: &str = "pattern:";
/// WM_COPYDATA tag of a request from the search window: `<id>\t<text>`.
pub const COPYDATA: usize = 0x4452_5054;

pub struct Pattern {
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    /// A Lucide icon bundled in `icons.rs`.
    pub icon: &'static str,
    /// Whether the text, all of it, is of this form: gives it back tidied, in
    /// a form this recognises too. Called at each keystroke, so it must be
    /// quick and touch nothing.
    pub read: fn(&str) -> Option<String>,
    /// Does it, given what `read` gave. On its own thread, in the tray.
    pub run: fn(&str, &Task) -> Result<Finished, String>,
}

pub const ALL: &[Pattern] = &[Pattern {
    id: "youtube-video",
    title: "Download video",
    subtitle: "YouTube, best quality MP4, to Downloads",
    icon: "download",
    read: crate::youtube::link,
    run: crate::youtube::download,
}];

/// What can be done with `text`, and the text tidied for each.
pub fn matching(text: &str) -> impl Iterator<Item = (&'static Pattern, String)> + use<'_> {
    ALL.iter().filter_map(move |p| Some((p, (p.read)(text.trim())?)))
}

pub fn item_id(p: &Pattern, text: &str) -> String {
    format!("{PREFIX}{}:{text}", p.id)
}

/// The pattern and the text an item id names.
pub fn by_item_id(id: &str) -> Option<(&'static Pattern, String)> {
    let (id, text) = id.strip_prefix(PREFIX)?.split_once(':')?;
    find(id, text)
}

fn find(id: &str, text: &str) -> Option<(&'static Pattern, String)> {
    let p = ALL.iter().find(|p| p.id == id)?;
    Some((p, (p.read)(text)?))
}

/// From the search window's process.
pub fn ask_tray(p: &Pattern, text: &str) -> Result<(), String> {
    if crate::actions::send_tray(COPYDATA, format!("{}\t{text}", p.id).as_bytes())? { Ok(()) } else { Err(format!("Drawer didn't take \"{}\".", p.title)) }
}

/// In the tray, on WM_COPYDATA: starts what `bytes` asks for.
pub fn asked(tray: HWND, bytes: &[u8]) -> bool {
    let Some((p, text)) = std::str::from_utf8(bytes).ok().and_then(|s| s.split_once('\t')).and_then(|(id, text)| find(id, text)) else { return false };
    tasks::start(tray, item_id(p, &text), p.title, move |task| (p.run)(&text, task));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::AssetSource as _;

    #[test]
    fn each_has_an_id_and_an_icon_of_its_own() {
        for (i, p) in ALL.iter().enumerate() {
            assert!(!p.id.contains([':', '\t']) && ALL[..i].iter().all(|q| q.id != p.id), "{}", p.id);
            assert!(crate::icons::Assets.load(&format!("icons/{}.svg", p.icon)).unwrap().is_some(), "{}", p.icon);
        }
    }

    #[test]
    fn found_by_the_text_and_again_by_id() {
        let (p, text) = matching("  youtu.be/jNQXAC9IVRw ").next().unwrap();
        let (again, same) = by_item_id(&item_id(p, &text)).unwrap();
        assert_eq!((again.id, &same), (p.id, &text)); // tidied once, it stays so
        assert_eq!(matching("youtube").count(), 0);
        assert!(by_item_id("pattern:youtube-video:calc.exe").is_none());
        assert!(!asked(std::ptr::null_mut(), b"youtube-video\t--exec calc"));
    }
}
