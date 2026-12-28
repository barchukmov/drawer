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
}
