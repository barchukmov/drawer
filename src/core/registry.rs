//! Every command there is, registered by its owner. Each process fills its own
//! ([`shared`]) as it starts; the list may grow while running. Tests make one.
//!
//! **Missing commands.** A shortcut, pin, nickname or off rule may point at a
//! command that isn't registered: one that was retired, or that something not
//! running now would add. Decided:
//!
//! - It's kept in its file, in every list, and shown as missing. Nothing that
//!   reads a file drops what it doesn't find here. Only the user removes it.
//! - A missing global command's key isn't registered with Windows, so other
//!   programs get it ([`Registry::is_missing`]). In our own windows the key
//!   says [`missing`].
//! - A retired built-in command is just missing. One that became another is in
//!   [`RENAMED`], and what pointed at it follows ([`Registry::upgrade`]).
//!
//! **Default keys.** Settings are read below this layer, so they are handed the
//! default keys by a hook (`settings::commands_from`). A file from before a
//! [late](Command::late) command gets its key once: `shortcuts_known` lists those
//! that had their turn, by `bindings::known_as`. On saving, that's the ids the file had
//! there and those of [`Registry::late`], so one that's missing now doesn't get
//! back a key the user removed.
//!
//! **Later ones.** One registered while Drawer runs is in Settings and the
//! search bar the next time they draw. Its shortcut, and its default key, come
//! when the tray loads the settings again (`reload_settings`).

use crate::base::notices::Problem;
use crate::bindings::Binding;
use crate::core::commands::{Command, Does, Global};
use crate::core::refs::{ItemRef, Place};
use crate::settings::{Hotkey, Rekeyed};
use std::sync::RwLock;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_CONTROL, VK_K, VK_P};

/// Ids that start so are for plugins, whenever there are any.
pub const RESERVED: &str = "plugin:";

/// Ids that changed: old, new. `action:everything` isn't here, as it became a
/// program (`bindings::OLD_EVERYTHING`).
pub const RENAMED: &[(&str, &str)] = &[
    // From when the History could paste.
    ("clipboard:paste", "clipboard:copy"),
    ("clipboard:paste-plain", "clipboard:copy-plain"),
];

/// Commands whose default key changed, and the one they had. One that has it in
/// a file from before gets the new one, in this order; whatever else the user
/// gave it stays. In the History, Ctrl+P keeps a row of either kind.
const REKEYED: &[(&str, Hotkey)] = &[
    ("dictation:play", Hotkey { mods: MOD_CONTROL, vk: VK_P as u32 }),
    ("dictation:keep", Hotkey { mods: MOD_CONTROL, vk: VK_K as u32 }),
];

#[derive(Default)]
pub struct Registry(RwLock<Vec<Command>>);

/// This process's. Empty in tests, which fill their own with
/// `crate::register_commands`: what goes by commands is given a registry.
pub fn shared() -> &'static Registry {
    static SHARED: Registry = Registry(RwLock::new(Vec::new()));
    &SHARED
}

impl Registry {
    /// Refuses, with why, what the files or the lists couldn't hold.
    pub fn register(&self, command: Command) -> Result<(), String> {
        let meta = &command.meta;
        let refuse = |why: &str| Err(format!("command {:?}: {why}", meta.id));
        if meta.id.starts_with(RESERVED) {
            return refuse("the id is reserved for plugins");
        }
        // `shortcuts_known` has commas between the ids.
        if meta.id.is_empty() || meta.id.trim() != meta.id || meta.id.contains(|c: char| c == ',' || c.is_control()) {
            return refuse("not an id");
        }
        let fits = match command.does {
            Does::Global { .. } => meta.place == Place::Anywhere,
            Does::Text { .. } => meta.place == Place::Anywhere && meta.default_key.is_none(),
            Does::Offered => meta.place != Place::Anywhere,
        };
        if !fits {
            return refuse("its place or key doesn't fit its kind");
        }
        let mut all = self.0.write().unwrap_or_else(|p| p.into_inner());
        if all.iter().any(|c| c.meta.id == meta.id) {
            return refuse("registered already");
        }
        all.push(command);
        Ok(())
    }

    /// In the order they were registered, which is the one Settings lists.
    pub fn all(&self) -> Vec<Command> {
        self.0.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn of(&self, place: Place) -> Vec<Command> {
        self.all().into_iter().filter(|c| c.meta.place == place).collect()
    }

    /// The command an item's id names. For a text one, the id goes on with the
    /// text: `pattern:<id>:<text>`.
    pub fn find(&self, id: &str) -> Option<Command> {
        let names = |c: &Command| match id.strip_prefix(c.meta.id.as_str()) {
            Some("") => true,
            Some(rest) => matches!(c.does, Does::Text { .. }) && rest.starts_with(':'),
            None => false,
        };
        self.0.read().unwrap_or_else(|p| p.into_inner()).iter().find(|c| names(c)).cloned()
    }

    /// Whether it's a command, and not here. Of anything else (an app, a file)
    /// only its source can tell.
    pub fn is_missing(&self, item: &ItemRef) -> bool {
        use crate::base::refs::{ACTIONS, PATTERNS};
        let command = [ACTIONS, PATTERNS].contains(&item.source.as_str()) || Place::of(&item.source) != Place::Anywhere || item.id.starts_with(RESERVED);
        command && self.find(&item.id).is_none()
    }

    /// What a shortcut that works anywhere runs. None if it opens its item
    /// instead: an app, a file, or what a text is for.
    pub fn bound(&self, item: &ItemRef) -> Result<Option<Global>, Problem> {
        if self.is_missing(item) { Err(missing(item)) } else { Ok(self.find(&item.id).and_then(|c| c.global())) }
    }

    /// What `hotkey` is for in the window of `place`, going by its `keys`. None:
    /// nothing. An error, to show, if that command is missing.
    pub fn pressed(&self, keys: &[Binding], place: Place, hotkey: Hotkey) -> Option<Result<Command, Problem>> {
        let item = &keys.iter().find(|b| Place::of(&b.item.source) == place && b.hotkey == hotkey)?.item;
        Some(self.find(&item.id).ok_or_else(|| missing(item)))
    }

    /// The keys a place has until the user changes them.
    pub fn defaults(&self, place: Place) -> Vec<Binding> {
        bindings(self.of(place))
    }

    /// Those a saved file gets if its `shortcuts_known` lacks them, unless the
    /// keys are taken.
    pub fn late(&self, place: Place) -> Vec<Binding> {
        bindings(self.of(place).into_iter().filter(|c| c.late).collect())
    }

    /// Saved keys, with those of commands that were [renamed](RENAMED) now for
    /// the new ones, and each command by the title it has now. What isn't known
    /// stays as it is.
    pub fn upgrade(&self, list: Vec<Binding>) -> Vec<Binding> {
        let has_paste = list.iter().any(|b| b.item.id == "clipboard:paste");
        list.into_iter()
            // The old Copy, which Enter's takes over, if that's there to do it.
            .filter(|b| !has_paste || b.item.id != "clipboard:copy")
            .map(|mut b| {
                if let Some(new) = renamed(&b.item.id) {
                    b.item.id = new.into();
                }
                // Not of one for texts with its text: that's titled by it.
                if let Some(c) = self.find(&b.item.id).filter(|c| c.meta.id == b.item.id) {
                    b.item.title = c.meta.title.clone();
                }
                b
            })
            .collect()
    }
}

/// An id's new one, if it's one of [`RENAMED`].
fn renamed(id: &str) -> Option<&'static str> {
    RENAMED.iter().find(|(old, _)| *old == id).map(|(_, new)| *new)
}

/// What the settings file is read by.
impl crate::settings::Commands for Registry {
    fn defaults(&self, place: Place) -> Vec<Binding> {
        Registry::defaults(self, place)
    }

    fn late(&self, place: Place) -> Vec<Binding> {
        Registry::late(self, place)
    }

    fn upgrade(&self, list: Vec<Binding>) -> Vec<Binding> {
        Registry::upgrade(self, list)
    }

    fn renamed(&self, id: &str) -> Option<&'static str> {
        renamed(id)
    }

    fn rekeyed(&self) -> Vec<Rekeyed> {
        let new = |id| self.find(id)?.meta.default_key;
        REKEYED.iter().filter_map(|&(id, old)| Some(Rekeyed { id, old, new: new(id)? })).collect()
    }
}

fn bindings(commands: Vec<Command>) -> Vec<Binding> {
    commands.iter().filter_map(|c| Some(Binding { hotkey: c.meta.default_key?, item: c.item() })).collect()
}

/// What to say when something that points at a missing command is used.
pub fn missing(item: &ItemRef) -> Problem {
    format!("\"{}\" isn't in this Drawer. Its shortcut is kept for when it is.", item.title).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::commands::{How, Meta, Run};
    use crate::settings::Hotkey;
    use std::sync::Arc;

    fn global(id: &str) -> Command {
        let meta = Meta { id: id.into(), title: "Late one".into(), subtitle: String::new(), keywords: String::new(), icon: "gone".into(), default_key: Some(Hotkey { mods: 3, vk: 65 }), place: Place::Anywhere };
        Command { meta: Arc::new(meta), late: true, does: Does::Global { how: How::Instant, in_bar: true, run: Run::Job(Arc::new(|_| Ok(()))) } }
    }

    fn some() -> Registry {
        let r = Registry::default();
        r.register(global("action:zed")).unwrap();
        let copy = Meta { id: "clipboard:copy".into(), title: "Copy".into(), place: Place::Clipboard, ..(*global("x").meta).clone() };
        r.register(Command { meta: Arc::new(copy), late: false, does: Does::Offered }).unwrap();
        let video = Meta { id: "pattern:video".into(), default_key: None, ..(*global("x").meta).clone() };
        let does = Does::Text { read: Arc::new(|t| Some(t.into())), run: Arc::new(|_, _| Err("no".into())) };
        r.register(Command { meta: Arc::new(video), late: true, does }).unwrap();
        r
    }

    #[test]
    fn a_command_can_come_later() {
        let r = some();
        let late = global("action:late");
        assert!(r.is_missing(&late.item()));
        r.register(late.clone()).unwrap();
        assert!(!r.is_missing(&late.item()));
        assert_eq!(r.defaults(Place::Anywhere).last().unwrap().item, late.item());
        assert_eq!((r.late(Place::Anywhere).len(), r.late(Place::Clipboard).len(), r.defaults(Place::Clipboard).len()), (2, 0, 1));
        for bad in [global("action:late"), global("plugin:x"), global(""), global(" a"), global("a\tb"), global("a,b"), Command { does: Does::Offered, ..global("x") }] {
            assert!(r.register(bad).is_err());
        }
    }

    #[test]
    fn missing_is_only_for_commands() {
        let r = some();
        let item = |source: &str, id: &str| ItemRef { source: source.into(), id: id.into(), title: "X".into() };
        for (source, id, gone) in [
            ("actions", "action:zed", false),
            ("actions", "action:gone", true),
            ("clipboard", "clipboard:gone", true),
            ("anything", "plugin:x", true),
            ("patterns", "pattern:video:https://a.b/c", false),
            ("patterns", "pattern:gone:x", true),
            ("patterns", "pattern:videos:x", true),
            ("everything", r"C:\gone.txt", false),
        ] {
            assert_eq!(r.is_missing(&item(source, id)), gone, "{id}");
        }
    }

    #[test]
    fn a_key_runs_its_command_or_says_it_is_missing() {
        let r = some();
        let zed = r.find("action:zed").unwrap().item();
        assert_eq!(r.bound(&zed).ok().flatten().unwrap().meta.id, "action:zed");
        let item = |source: &str, id: &str| ItemRef { source: source.into(), id: id.into(), title: "Gone one".into() };
        for opened in [item("everything", r"C:\a.txt"), item("patterns", "pattern:video:x")] {
            assert!(r.bound(&opened).ok().unwrap().is_none(), "{opened:?}");
        }
        let said = missing(&item("", ""));
        assert!(said.text.contains("Gone one"));
        assert_eq!(r.bound(&item("actions", "action:gone")).err(), Some(said.clone()));

        let key = |id: &str, vk| Binding { hotkey: Hotkey { mods: 2, vk }, item: item("clipboard", id) };
        let keys = [key("clipboard:copy", 1), key("clipboard:gone", 2)];
        let pressed = |place, vk| r.pressed(&keys, place, Hotkey { mods: 2, vk }).map(|c| c.map(|c| c.meta.id.clone()));
        assert_eq!(pressed(Place::Clipboard, 1), Some(Ok("clipboard:copy".into())));
        assert_eq!(pressed(Place::Clipboard, 2), Some(Err(said)));
        assert_eq!((pressed(Place::Clipboard, 3), pressed(Place::Search, 1)), (None, None));
    }

    #[test]
    fn renamed_ones_follow_and_unknown_ones_stay() {
        let key = |id: &str, vk| Binding { hotkey: Hotkey { mods: 2, vk }, item: ItemRef { source: "clipboard".into(), id: id.into(), title: "old".into() } };
        let new = some().upgrade(vec![key("clipboard:paste", 1), key("clipboard:copy", 2), key("clipboard:gone", 3)]);
        let got: Vec<_> = new.iter().map(|b| (b.item.id.as_str(), b.item.title.as_str(), b.hotkey.vk)).collect();
        assert_eq!(got, [("clipboard:copy", "Copy", 1), ("clipboard:gone", "old", 3)]);
        // With only the plain one to rename, Copy keeps the key it has.
        let new = some().upgrade(vec![key("clipboard:paste-plain", 1), key("clipboard:copy", 2)]);
        assert_eq!(new.iter().map(|b| (b.item.id.as_str(), b.hotkey.vk)).collect::<Vec<_>>(), [("clipboard:copy-plain", 1), ("clipboard:copy", 2)]);
        // Each goes by the title it has now, as far as that's known.
        let same = some().upgrade(vec![key("clipboard:copy", 2), key("clipboard:gone", 3)]);
        assert_eq!(same.iter().map(|b| (b.item.title.as_str(), b.hotkey.vk)).collect::<Vec<_>>(), [("Copy", 2), ("old", 3)]);
    }
}
