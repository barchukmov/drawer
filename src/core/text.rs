//! Text operations shared by selections and stored content.

use super::commands::Meta;
use crate::base::notices::Problem;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    /// For clean-up, line endings alone don't count as a change.
    Unchanged,
    /// The whole new text, with the old one's outer whitespace and line endings.
    Changed(String),
}

/// Why a text wasn't cleaned. Never holds any of the text, or of the reply.
#[derive(Debug, PartialEq, Eq)]
pub enum CleanError {
    NoKey,
    EngineMissing,
    EngineFailed(String),
    /// The text doesn't fit, or the answer was cut off.
    TooLong,
    /// Nothing came back for a text that has something in it.
    Empty,
    Refused,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    LoadingModel,
    CleaningLocal,
    CleaningCloud,
}

pub type Cancel = Arc<AtomicBool>;
/// The engine and model lookup both use the settings snapshot.
pub type CleanConfig = crate::settings::Settings;

/// Layout handles and Caps Lock state captured from the target thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keyboard {
    pub source: isize,
    pub caps: bool,
    pub others: Vec<isize>,
}

pub struct StepContext<'a> {
    pub progress: &'a dyn Fn(Stage),
    pub cancel: &'a Cancel,
    pub keyboard: Option<&'a Keyboard>,
}

#[derive(Clone)]
pub struct TextStep {
    pub meta: Arc<Meta>,
    pub needs_keyboard: bool,
    pub run: Arc<dyn Fn(&str, &StepContext<'_>) -> Result<Change, Problem> + Send + Sync>,
}
