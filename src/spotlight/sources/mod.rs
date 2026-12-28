//! The sources the bar searches. Add one here to have it searched.

pub mod actions;
pub mod apps;
pub mod everything;
#[cfg(test)]
pub mod open_only;
pub mod patterns;
pub mod pinned;
pub mod texts;

use crate::core::registry::shared as commands;
use crate::search::registry::{Registry, Sources};
use crate::settings::Settings;
use std::sync::{Arc, LazyLock};

/// The list, in the order they're asked. What's found by two is shown as the
/// first one has it.
fn register(r: &Registry) {
    r.register(|_| Arc::new(patterns::Patterns(commands())));
    r.register(|_| Arc::new(texts::Texts::read(commands())));
    r.register(|_| Arc::new(actions::Actions(commands())));
    r.register(|_| Arc::new(apps::Apps(commands())));
    r.register(|s| Arc::new(everything::Everything::new(&crate::programs::everything_path(s).to_string_lossy(), commands())));
    #[cfg(test)]
    r.register(|_| Arc::new(open_only::OpenOnly::default()));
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

/// And first the pinned and nicknamed items, straight from the bias list.
fn with_pinned(real: Sources) -> Sources {
    let pinned = Arc::new(pinned::Pinned::new(real.clone()));
    real.after(pinned)
}
