//! Text operations shared by selections and stored content. The list of them
//! is `core::steps`.

use super::commands::Meta;
use super::content::{Content, Origin};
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

impl Stage {
    /// What the user reads meanwhile.
    pub fn says(self) -> &'static str {
        match self {
            Stage::LoadingModel => "Loading the cleanup model…",
            Stage::CleaningLocal => "Cleaning up…",
            Stage::CleaningCloud => "Cleaning up (cloud)…",
        }
    }
}

pub type Cancel = Arc<AtomicBool>;
/// The engine and model lookup both use the settings snapshot.
pub type CleanConfig = crate::settings::Settings;

/// Layout handles and Caps Lock state captured from the target thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keyboard {
    pub source: isize,
    pub caps: bool,
    /// The layouts to swap to, the ones used last first.
    pub others: Vec<isize>,
}

pub struct StepContext<'a> {
    pub progress: &'a dyn Fn(Stage),
    pub cancel: &'a Cancel,
    pub keyboard: Option<&'a Keyboard>,
}

/// How a step's results are told.
#[derive(Clone, Copy, Debug)]
pub struct Words {
    /// The changed text, in the list of results to copy.
    pub result: &'static str,
    pub done: &'static str,
    pub unchanged: &'static str,
}

/// Something done to a text, wherever it is. `run` blocks, so it's for a
/// worker, and touches nothing but the text it's given.
#[derive(Clone)]
pub struct TextStep {
    pub meta: Arc<Meta>,
    pub words: Words,
    /// Then it's only for a selection.
    pub needs_keyboard: bool,
    pub run: Arc<dyn Fn(&str, &StepContext<'_>) -> Result<Change, Problem> + Send + Sync>,
}

impl TextStep {
    /// The step on something kept: the text to copy, which is all of the
    /// original one if there was nothing to change. `content` stays as it is.
    /// After an error there's nothing to copy.
    pub fn on(&self, content: &Content, context: &StepContext<'_>) -> Result<Content, Problem> {
        if self.needs_keyboard && context.keyboard.is_none() {
            return Err(format!("{} works only on a selection", self.meta.title).into());
        }
        let text = content.text()?.ok_or("There's no text in it")?;
        Ok(match (self.run)(&text, context)? {
            Change::Unchanged => Content::plain(text.into_owned(), content.origin.clone()),
            Change::Changed(new) => Content::plain(new, Origin::Cleaned),
        })
    }
}
