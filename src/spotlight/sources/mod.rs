//! The sources the bar searches. Add one here to have it searched.

pub mod apps;
pub mod everything;

use super::source::Source;
use crate::settings::Settings;
use std::sync::Arc;

/// The sources for the current settings.
pub fn all(s: &Settings) -> Vec<Arc<dyn Source>> {
    vec![Arc::new(apps::Apps::new()), Arc::new(everything::Everything::new(everything::es_path(s)))]
}
