//! The sources the bar searches. Add one here to have it searched.

pub mod actions;
pub mod apps;
pub mod everything;
#[cfg(test)]
pub mod open_only;
pub mod patterns;
pub mod pinned;

use crate::core::registry::shared as commands;
use crate::features::saved::search::Texts;
use crate::search::registry::{Registry, Sources};
use crate::settings::Settings;
use std::sync::{Arc, LazyLock};

/// The list, in the order they're asked. What's found by two is shown as the
/// first one has it.
fn register(r: &Registry) {
    r.register(|_| Arc::new(patterns::Patterns(commands())));
    r.register(|_| Arc::new(Texts::read(commands())));
    r.register(|_| Arc::new(actions::Actions(commands())));
    r.register(|_| Arc::new(apps::Apps(commands())));
    r.register(|s| Arc::new(everything::Everything::new(&crate::programs::everything_path(s).to_string_lossy(), commands())));
    #[cfg(test)]
    r.register(|_| Arc::new(open_only::OpenOnly::default()));
    r.before_shortcuts(apps::NAME, apps::prewarm_for_shortcuts);
    r.before_search(apps::prewarm);
}

/// This process's list. One registered later is in the next search.
pub fn registered() -> &'static Registry {
    static SHARED: LazyLock<Registry> = LazyLock::new(|| {
        let r = Registry::default();
        register(&r);
        r
    });
    &SHARED
}

/// The sources for the current settings, with the saved items as they are now.
/// Reads those, so it's for a worker thread.
pub fn all(s: &Settings) -> Sources {
    with_pinned(registered().open(s))
}

/// The sources for a search that begins now, whatever changed in the files since
/// the last one. For a worker thread, too.
pub fn now() -> Sources {
    all(&crate::settings::load())
}

/// And first the pinned and nicknamed items, straight from the bias list.
fn with_pinned(real: Sources) -> Sources {
    let pinned = Arc::new(pinned::Pinned::new(real.clone()));
    real.after(pinned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All that a new source needs outside its file is its line here.
    #[test]
    fn the_list_is_all_there_is() {
        // As it is, without the user's saved items and files.
        let r = Registry::default();
        register(&r);
        let all = r.open(&Settings::default());
        let names: Vec<&str> = all.all().iter().map(|s| s.name()).collect();
        assert_eq!(names, ["patterns", "texts", "actions", "apps", "everything", "plugin-1"]);
        assert_eq!(with_pinned(all.clone()).all()[0].name(), "pinned");
    }

    /// The user's files name a source with each shortcut, pin and nickname. One that
    /// no source has would lead nowhere, and one that's also the name of a window's
    /// keys would be taken for those.
    #[test]
    fn what_the_files_name_is_a_source() {
        use crate::base::refs::{Place, ACTIONS, PATTERNS, SAVED};
        let (r, commands) = (Registry::default(), crate::spotlight::keys::tests::commands());
        register(&r);
        let all = r.open(&Settings::default());
        for name in [ACTIONS, PATTERNS, SAVED, crate::bindings::FILES, apps::NAME, everything::NAME] {
            assert!(all.find(name).is_some(), "{name}");
        }
        for source in all.all() {
            let name = source.name();
            assert!(Place::of(name) == Place::Anywhere, "{name}");
            assert!(!name.is_empty() && name.trim() == name && !name.contains(char::is_control), "{name:?}"); // a field of a line
        }
        // What Drawer itself puts in them: the shortcuts there are at first, and
        // every command that can have one.
        let first = crate::settings::read_with("", &commands).bindings;
        assert!(first.len() > 5);
        for item in first.into_iter().map(|b| b.item).chain(commands.all().iter().map(|c| c.item())) {
            assert!(Place::of(&item.source) != Place::Anywhere || all.find(&item.source).is_some(), "{} is from {}", item.id, item.source);
        }
    }

    /// The ranks have only ids, so whose each is has to be plain from it.
    #[test]
    fn an_id_is_of_one_source() {
        let r = Registry::default();
        let commands: &'static crate::core::registry::Registry = Box::leak(Box::new(crate::spotlight::keys::tests::commands()));
        r.register(|_| Arc::new(patterns::Patterns(commands)));
        r.register(|_| Arc::new(actions::Actions(commands)));
        r.register(|_| Arc::new(everything::Everything::new("", commands)));
        let all = r.open(&Settings::default());
        for (id, whose) in [("action:settings", "actions"), ("pattern:youtube-video:https://youtu.be/dQw4w9WgXcQ", "patterns"), (r"C:\Windows", "everything")] {
            let owners: Vec<&str> = all.all().iter().filter(|s| s.resolve(id).is_some()).map(|s| s.name()).collect();
            assert_eq!(owners, [whose], "{id}");
        }
    }
}
