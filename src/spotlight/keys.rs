//! The shortcuts of Drawer's own windows, the search bar and the clipboard
//! history: what can be done with what's selected there, and the keys for
//! it. They are bindings like the ones that work anywhere (recorded, saved
//! and removed the same way), but only their window listens to them.

use crate::bindings::{self, Binding, Where};
use crate::core::commands::{self, Does, Meta};
use crate::core::refs::ItemRef;
use crate::core::registry::Registry;
use crate::settings::{describe, Hotkey};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// The source names of these in a binding: one for each window. `Settings`
/// keeps a list for each.
pub use crate::base::refs::{CLIPBOARD, DICTATION, SEARCH};

/// Where an item's shortcut works, by its source.
pub fn place(source: &str) -> Where {
    Where::of(source)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Open,
    Reveal,
    Admin,
    /// A hard favorite, first while the query matches it.
    Pin,
    /// A short name that brings it up.
    Nickname,
    /// A keyboard shortcut that opens it from anywhere.
    Shortcut,
    /// To the back of the list.
    Bury,
    /// Everything in its folder rises.
    FavoriteFolder,
    /// Forget how often it was picked.
    ResetRank,
    /// Its web address, to the clipboard.
    CopyUrl,
    /// To the Convert mode. Only in the menu: it has no keys.
    Convert,
    // in the clipboard history
    CopyAgain,
    /// Text without its formatting; an image's text; files as their paths.
    CopyPlain,
    /// The text, cleaned up. The entry stays as it is.
    CopyCleaned,
    /// A link, or the folder of files.
    OpenCopy,
    /// OCR: an image's text goes to the clipboard.
    ReadImage,
    PinCopy,
    Remove,
    /// Under a name, among the saved items.
    SaveCopy,
    /// All, text, links, …
    NextType,
    // in the dictations
    /// The cleaned-up text.
    CopyDictation,
    CopyRaw,
    /// Transcribe the recording and clean it up again.
    Again,
    /// The recording, or stop it.
    Play,
    RemoveDictation,
}

pub struct Key {
    pub command: Command,
    /// The window it's for.
    pub source: &'static str,
    /// The binding's item id. Saved in drawer.ini: don't change one.
    id: &'static str,
    pub title: &'static str,
    default: Hotkey,
}

const fn key(command: Command, id: &'static str, title: &'static str, mods: u32, vk: u16) -> Key {
    Key { command, source: SEARCH, id, title, default: Hotkey { mods, vk: vk as u32 } }
}

const fn clip(command: Command, id: &'static str, title: &'static str, mods: u32, vk: u16) -> Key {
    Key { command, source: CLIPBOARD, id, title, default: Hotkey { mods, vk: vk as u32 } }
}

const fn dict(command: Command, id: &'static str, title: &'static str, mods: u32, vk: u16) -> Key {
    Key { command, source: DICTATION, id, title, default: Hotkey { mods, vk: vk as u32 } }
}

pub static ALL: [Key; 24] = [
    key(Command::Open, "search:open", "Open", 0, VK_RETURN),
    key(Command::Reveal, "search:reveal", "Show in folder", MOD_CONTROL, VK_RETURN),
    key(Command::Admin, "search:admin", "Open as administrator", MOD_CONTROL | MOD_SHIFT, VK_RETURN),
    key(Command::Pin, "search:pin", "Pin", MOD_CONTROL, VK_P),
    key(Command::Nickname, "search:nickname", "Nickname", MOD_CONTROL, VK_N),
    key(Command::Shortcut, "search:shortcut", "Shortcut", MOD_CONTROL, VK_K),
    key(Command::Bury, "search:push-down", "Push down", MOD_CONTROL, VK_B),
    key(Command::FavoriteFolder, "search:favorite-folder", "Favorite folder", MOD_CONTROL, VK_F),
    key(Command::ResetRank, "search:reset-rank", "Reset rank", MOD_CONTROL, VK_R),
    key(Command::CopyUrl, "search:copy-url", "Copy URL", MOD_CONTROL | MOD_SHIFT, VK_C),
    clip(Command::CopyAgain, "clipboard:copy", "Copy", 0, VK_RETURN),
    clip(Command::CopyPlain, "clipboard:copy-plain", "Copy as plain text", MOD_SHIFT, VK_RETURN),
    clip(Command::CopyCleaned, "clipboard:copy-cleaned", "Copy cleaned text", MOD_CONTROL, VK_E),
    clip(Command::OpenCopy, "clipboard:open", "Open link or folder", MOD_CONTROL, VK_RETURN),
    clip(Command::ReadImage, "clipboard:read-image", "Copy text from image", MOD_CONTROL, VK_T),
    clip(Command::PinCopy, "clipboard:pin", "Pin", MOD_CONTROL, VK_P),
    clip(Command::Remove, "clipboard:remove", "Remove", 0, VK_DELETE),
    clip(Command::SaveCopy, "clipboard:save", "Save", MOD_CONTROL, VK_S),
    clip(Command::NextType, "clipboard:next-type", "Next type", 0, VK_TAB),
    dict(Command::CopyDictation, "dictation:copy", "Copy", 0, VK_RETURN),
    dict(Command::CopyRaw, "dictation:copy-raw", "Copy the raw text", MOD_SHIFT, VK_RETURN),
    dict(Command::Again, "dictation:again", "Transcribe again", MOD_CONTROL, VK_R),
    dict(Command::Play, "dictation:play", "Play the recording", MOD_CONTROL, VK_P),
    dict(Command::RemoveDictation, "dictation:remove", "Remove", 0, VK_DELETE),
];

impl Key {
    pub fn saved(&self) -> ItemRef {
        ItemRef { source: self.source.into(), id: self.id.into(), title: self.title.into() }
    }
}

/// As each process starts.
pub fn register(to: &Registry) {
    for k in &ALL {
        let meta = Meta {
            id: k.id.into(),
            title: k.title.into(),
            subtitle: String::new(),
            keywords: String::new(),
            icon: String::new(),
            default_key: Some(k.default),
            place: place(k.source),
        };
        let command = commands::Command { meta: Arc::new(meta), late: crate::settings::NEW_KEYS.contains(&k.id), does: Does::Offered };
        to.register(command).unwrap_or_else(|e| crate::log!("{e}"));
    }
}

/// A window's, in the order Settings lists them.
pub fn of(source: &str) -> impl Iterator<Item = &'static Key> + use<'_> {
    ALL.iter().filter(move |k| k.source == source)
}

pub fn defaults(source: &str) -> Vec<Binding> {
    of(source).map(|k| Binding { hotkey: k.default, item: k.saved() }).collect()
}

pub fn exists(item: &ItemRef) -> bool {
    of(&item.source).any(|k| k.id == item.id)
}

/// The clipboard history's saved keys from when it could paste: what Enter
/// and Shift+Enter pasted they now copy, so those keys stay with the user's.
pub fn upgrade(list: Vec<Binding>) -> Vec<Binding> {
    let renamed = |id: &str| match id {
        "clipboard:paste" => Some("clipboard:copy"),
        "clipboard:paste-plain" => Some("clipboard:copy-plain"),
        _ => None,
    };
    if !list.iter().any(|b| renamed(&b.item.id).is_some()) {
        return list;
    }
    list.into_iter()
        // the old Copy, which Enter's takes over
        .filter(|b| b.item.id != "clipboard:copy")
        .filter_map(|b| {
            let id = renamed(&b.item.id).unwrap_or(&b.item.id);
            let key = ALL.iter().find(|k| k.source == b.item.source && k.id == id)?;
            Some(Binding { hotkey: b.hotkey, item: key.saved() })
        })
        .collect()
}

/// The command `hotkey` is for in the window of `source`.
pub fn command(list: &[Binding], source: &str, hotkey: Hotkey) -> Option<Command> {
    let id = &list.iter().find(|b| b.item.source == source && b.hotkey == hotkey)?.item.id;
    ALL.iter().find(|k| k.id == id).map(|k| k.command)
}

/// In the windows' process: the keys in use, read again whenever one shows.
static CURRENT: Mutex<Vec<Binding>> = Mutex::new(Vec::new());

pub fn set_current(list: Vec<Binding>) {
    *CURRENT.lock().unwrap_or_else(|p| p.into_inner()) = list;
}

pub fn pressed(source: &str, hotkey: Hotkey) -> Option<Command> {
    command(&CURRENT.lock().unwrap_or_else(|p| p.into_inner()), source, hotkey)
}

/// The keys for a command as text, for hints. None if it has none.
pub fn hint(command: Command) -> Option<String> {
    let id = ALL.iter().find(|k| k.command == command)?.id;
    bindings::of(&CURRENT.lock().unwrap_or_else(|p| p.into_inner()), id).map(|b| describe(b.hotkey))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_find_their_command() {
        let command = |list: &[Binding], h| super::command(list, SEARCH, h);
        let mut list = defaults(SEARCH);
        assert_eq!(command(&list, Hotkey { mods: 0, vk: VK_RETURN as u32 }), Some(Command::Open));
        assert_eq!(command(&list, Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_RETURN as u32 }), Some(Command::Admin));
        assert_eq!(command(&list, Hotkey { mods: MOD_SHIFT, vk: VK_RETURN as u32 }), None);
        assert_eq!(command(&list, Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_C as u32 }), Some(Command::CopyUrl));
        let f7 = Hotkey { mods: 0, vk: VK_F7 as u32 };
        bindings::assign(&mut list, f7, ALL[3].saved());
        assert_eq!(command(&list, f7), Some(Command::Pin));
        assert_eq!(command(&list, ALL[3].default), None);
        // the other window has its own for the same keys
        list.extend(defaults(CLIPBOARD));
        let enter = Hotkey { mods: 0, vk: VK_RETURN as u32 };
        assert_eq!((command(&list, enter), super::command(&list, CLIPBOARD, enter)), (Some(Command::Open), Some(Command::CopyAgain)));
    }

    #[test]
    fn paste_keys_become_copy_keys() {
        let saved = |id: &str, mods, vk: u16| Binding {
            hotkey: Hotkey { mods, vk: vk as u32 },
            item: ItemRef { source: CLIPBOARD.into(), id: id.into(), title: "old".into() },
        };
        let old = vec![
            saved("clipboard:paste", 0, VK_F7),
            saved("clipboard:paste-plain", MOD_SHIFT, VK_RETURN),
            saved("clipboard:copy", MOD_CONTROL, VK_C),
            saved("clipboard:gone", 0, VK_F8),
            saved("clipboard:pin", MOD_CONTROL, VK_P),
        ];
        let new = upgrade(old);
        let got: Vec<_> = new.iter().map(|b| (b.item.id.as_str(), b.item.title.as_str(), b.hotkey.mods, b.hotkey.vk)).collect();
        let want = [
            ("clipboard:copy", "Copy", 0, VK_F7 as u32),
            ("clipboard:copy-plain", "Copy as plain text", MOD_SHIFT, VK_RETURN as u32),
            ("clipboard:pin", "Pin", MOD_CONTROL, VK_P as u32),
        ];
        assert_eq!(got, want);
        // nothing old: left as it is, even a Copy on Ctrl+C
        let kept = vec![saved("clipboard:copy", MOD_CONTROL, VK_C), saved("clipboard:gone", 0, VK_F8)];
        assert_eq!(upgrade(kept.clone()), kept);
        assert_eq!(upgrade(defaults(CLIPBOARD)), defaults(CLIPBOARD));
    }
}
