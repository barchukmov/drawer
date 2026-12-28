//! What to tell the user and the action they can take.

use super::messages::Page;
use std::fmt;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub detail: String,
    pub kind: Kind,
    pub button: Option<Button>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Info,
    Progress,
    Task,
    Listening,
    News,
    Hint,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Button {
    Settings(Page),
    Windows(&'static str),
    ShowFile(PathBuf),
    CancelTask(TaskId),
    CopyHeld(HeldId),
    /// The files as they were before the saved items were moved.
    RestoreSaved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HeldId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub text: String,
    pub button: Option<Button>,
}

impl Problem {
    pub fn new(text: impl Into<String>, button: Button) -> Self {
        Self { text: text.into(), button: Some(button) }
    }

    pub fn followed_by(self, sentence: &str) -> Self {
        Self { text: format!("{}. {sentence}", self.text.trim_end_matches('.')), ..self }
    }

    pub fn context(self, context: impl fmt::Display) -> Self {
        Self { text: format!("{context}: {}", self.text), ..self }
    }
}

impl From<String> for Problem {
    fn from(text: String) -> Self {
        Self { text, button: None }
    }
}

impl From<&String> for Problem {
    fn from(text: &String) -> Self {
        Self::from(text.clone())
    }
}

impl From<&str> for Problem {
    fn from(text: &str) -> Self {
        Self::from(text.to_owned())
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Plain-text surfaces (including persisted dictations) have no button.
        f.write_str(&self.text)?;
        let page = match self.button {
            Some(Button::Settings(Page::Programs)) => "Settings → Programs",
            Some(Button::Settings(Page::Ocr)) => "Settings → OCR",
            Some(Button::Settings(Page::Refinement)) => "Settings → Text refinement",
            Some(Button::Settings(Page::Shortcuts)) => "Settings → Shortcuts",
            Some(Button::Settings(_)) => "Settings",
            Some(Button::Windows("ms-settings:sound")) => "Windows Settings → Sound",
            Some(Button::Windows("ms-settings:privacy-microphone")) => "Windows Settings → Microphone",
            Some(Button::Windows(_)) => "Windows Settings",
            _ => return Ok(()),
        };
        write!(f, " See {page}.")
    }
}

impl std::error::Error for Problem {}
