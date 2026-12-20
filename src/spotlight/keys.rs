//! The search bar's own shortcuts: what can be done with the selected
//! result, and the keys for it. They are bindings like the ones that work
//! anywhere (recorded, saved and removed the same way), but only the bar
//! listens to them, while it's open.

use super::bias::Saved;
use crate::bindings::{self, Binding};
use crate::settings::{describe, Hotkey};
use std::sync::Mutex;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// The source name of these in a binding; `Settings` keeps them in a list
/// of their own by it.
pub const SOURCE: &str = "search";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Open,
    Reveal,
    Admin,
    /// Expands the row.
    Details,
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
}

pub struct Key {
    pub command: Command,
    /// The binding's item id. Saved in drawer.ini: don't change one.
    id: &'static str,
    pub title: &'static str,
    default: Hotkey,
}

const fn key(command: Command, id: &'static str, title: &'static str, mods: u32, vk: u16) -> Key {
    Key { command, id, title, default: Hotkey { mods, vk: vk as u32 } }
}

pub static ALL: [Key; 10] = [
    key(Command::Open, "search:open", "Open", 0, VK_RETURN),
    key(Command::Reveal, "search:reveal", "Show in folder", MOD_CONTROL, VK_RETURN),
    key(Command::Admin, "search:admin", "Open as administrator", MOD_CONTROL | MOD_SHIFT, VK_RETURN),
    key(Command::Details, "search:details", "Show details", 0, VK_TAB),
    key(Command::Pin, "search:pin", "Pin", MOD_CONTROL, VK_P),
    key(Command::Nickname, "search:nickname", "Nickname", MOD_CONTROL, VK_N),
    key(Command::Shortcut, "search:shortcut", "Shortcut", MOD_CONTROL, VK_K),
    key(Command::Bury, "search:push-down", "Push down", MOD_CONTROL, VK_B),
    key(Command::FavoriteFolder, "search:favorite-folder", "Favorite folder", MOD_CONTROL, VK_F),
    key(Command::ResetRank, "search:reset-rank", "Reset rank", MOD_CONTROL, VK_R),
];

impl Key {
    pub fn saved(&self) -> Saved {
        Saved { source: SOURCE.into(), id: self.id.into(), title: self.title.into() }
    }
}

pub fn defaults() -> Vec<Binding> {
    ALL.iter().map(|k| Binding { hotkey: k.default, item: k.saved() }).collect()
}

pub fn exists(id: &str) -> bool {
    ALL.iter().any(|k| k.id == id)
}

/// The command `hotkey` is for.
pub fn command(list: &[Binding], hotkey: Hotkey) -> Option<Command> {
    let id = &list.iter().find(|b| b.hotkey == hotkey)?.item.id;
    ALL.iter().find(|k| k.id == id).map(|k| k.command)
}

/// In the bar's process: the keys in use, read again whenever it shows.
static CURRENT: Mutex<Vec<Binding>> = Mutex::new(Vec::new());

pub fn set_current(list: Vec<Binding>) {
    *CURRENT.lock().unwrap_or_else(|p| p.into_inner()) = list;
}

pub fn pressed(hotkey: Hotkey) -> Option<Command> {
    command(&CURRENT.lock().unwrap_or_else(|p| p.into_inner()), hotkey)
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
        let mut list = defaults();
        assert_eq!(command(&list, Hotkey { mods: 0, vk: VK_RETURN as u32 }), Some(Command::Open));
        assert_eq!(command(&list, Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_RETURN as u32 }), Some(Command::Admin));
        assert_eq!(command(&list, Hotkey { mods: MOD_SHIFT, vk: VK_RETURN as u32 }), None);
        let f7 = Hotkey { mods: 0, vk: VK_F7 as u32 };
        bindings::assign(&mut list, f7, ALL[4].saved());
        assert_eq!(command(&list, f7), Some(Command::Pin));
        assert_eq!(command(&list, ALL[4].default), None);
    }
}
