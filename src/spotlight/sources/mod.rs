//! The sources the bar searches. Add one here to have it searched.

pub mod actions;
pub mod apps;
pub mod everything;
pub mod patterns;
pub mod pinned;
pub mod texts;

use super::source::Source;
use crate::core::registry;
use crate::settings::Settings;
use std::sync::Arc;

/// The sources for the current settings, with the saved items as they are now.
/// Reads those, so it's for a worker thread.
pub fn all(s: &Settings) -> Vec<Arc<dyn Source>> {
    let commands = registry::shared();
    let real: Vec<Arc<dyn Source>> = vec![Arc::new(patterns::Patterns(commands)), Arc::new(texts::Texts::read(commands)), Arc::new(actions::Actions(commands)), Arc::new(apps::Apps(commands)), Arc::new(everything::Everything::new(&crate::programs::everything_path(s).to_string_lossy(), commands))];
    // Pinned and nicknamed items, straight from the bias list.
    let mut all: Vec<Arc<dyn Source>> = vec![Arc::new(pinned::Pinned::new(real.clone()))];
    all.extend(real);
    all
}
