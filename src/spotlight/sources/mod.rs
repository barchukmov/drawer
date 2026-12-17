//! The sources the bar searches. Add one here to have it searched.

pub mod actions;
pub mod apps;
pub mod everything;
pub mod pinned;

use super::source::Source;
use crate::settings::Settings;
use std::sync::Arc;

/// The sources for the current settings.
pub fn all(s: &Settings) -> Vec<Arc<dyn Source>> {
    let real: Vec<Arc<dyn Source>> = vec![Arc::new(actions::Actions), Arc::new(apps::Apps::new()), Arc::new(everything::Everything::new(&s.everything_exe))];
    // First, so pinned and nicknamed items show before the others answer.
    let mut all: Vec<Arc<dyn Source>> = vec![Arc::new(pinned::Pinned::new(real.clone()))];
    all.extend(real);
    all
}
