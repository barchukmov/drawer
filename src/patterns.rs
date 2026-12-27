//! Things to do with a text of a certain form: paste a link into the search
//! window, and what can be done with it is offered. Where an [action]
//! (crate::actions) is found by its name, one of these is found by what was
//! typed or pasted. Adding one is adding an entry to [`ALL`].
//!
//! The search window's process recognises the text (its "patterns" source) and
//! hands it to the tray ([`ask_tray`]), which recognises it again before it
//! runs: any process can send one. It runs there as a task (`crate::tasks`),
//! off the UI thread, for as long as it takes.

use crate::base::messages::{to_tray, ToTray};
use crate::core::commands::{Command, Does, Meta};
use crate::core::refs::Place;
use crate::core::registry::Registry;
use crate::tasks::{self, Finished, Task};
use std::sync::Arc;
use windows_sys::Win32::Foundation::HWND;

/// The search window's source of these.
pub use crate::base::refs::PATTERNS as SOURCE;
/// Item ids are `pattern:<id>:<text>`.
const PREFIX: &str = "pattern:";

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
    pub run: fn(&str, &Task) -> Result<Finished, crate::base::notices::Problem>,
}

pub const ALL: &[Pattern] = &[Pattern {
    id: "youtube-video",
    title: "Download video",
    subtitle: "YouTube, best quality MP4, to Downloads",
    icon: "download",
    read: crate::youtube::link,
    run: crate::youtube::download,
}];

/// As each process starts.
pub fn register(to: &Registry) {
    for p in ALL {
        let meta = Meta {
            id: format!("{PREFIX}{}", p.id),
            title: p.title.into(),
            subtitle: p.subtitle.into(),
            keywords: String::new(),
            icon: p.icon.into(),
            default_key: None,
            place: Place::Anywhere,
        };
        let does = Does::Text { read: Arc::new(p.read), run: Arc::new(p.run) };
        to.register(Command { meta: Arc::new(meta), late: true, does }).unwrap_or_else(|e| crate::log!("{e}"));
    }
}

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
    to_tray(&ToTray::Pattern { id: p.id.into(), text: text.into() }).or_refused(format!("Drawer didn't take \"{}\".", p.title))
}

/// In the tray: starts what's asked for, if the text is of the pattern's form.
pub fn asked(tray: HWND, id: &str, text: &str) -> bool {
    let Some((p, text)) = find(id, text) else { return false };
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
        for (id, text) in [("youtube-video", "--exec calc"), ("youtube-video", ""), ("nope", text.as_str())] {
            assert!(!asked(std::ptr::null_mut(), id, text));
        }
    }
}
