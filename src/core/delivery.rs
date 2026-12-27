//! The caller's delivery choice and what happened to its result.

use super::content::Content;
use crate::base::notices::{HeldId, Problem};

pub struct Request {
    pub content: Content,
    pub to: To,
    pub since: Baseline,
    pub history: Record,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    Replace(Target),
    Copy,
}

/// The original foreground window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target(pub isize);

/// Generation of the last user copy, independent of temporary clipboard writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Baseline(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record {
    History,
    Private,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Pasted { on_clipboard: bool },
    Copied(Why),
    Held(HeldId, Why),
    Failed(Problem),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    CopyRequested,
    FocusMoved,
    PasteRefused,
    NewerCopy,
}
