//! How a change went. Whether the windows should read the list again is a
//! question of its own: part of a change can be saved and the rest not, and a
//! change that's refused may have found that another process made one.

use crate::base::storage::StorageError;
use std::fmt;
use std::io;

/// What a collection is called, for the user.
pub struct Names {
    /// One entry: "copy".
    pub one: &'static str,
    /// All of them: "the clipboard history".
    pub all: &'static str,
}

/// Why a change wasn't made, or not all of it.
pub enum Refusal {
    /// No entry has that id, or not any more.
    Missing,
    /// The entry is being worked on ([`Policy::busy`](super::Policy::busy)).
    Busy,
    /// Another program has a file of the entry open.
    InUse,
    /// So many entries are still there, as their files are open.
    SomeInUse(usize),
    /// The caller said no, in words for the user.
    Rule(String),
    /// There was a list, and now there isn't.
    Lost,
    /// The list has a row that can't be read, the first at this line.
    Damaged(usize),
    /// The list would have had such a row: a mistake in the feature.
    Unreadable,
    /// The list couldn't be read, or not saved.
    List(StorageError),
    /// One of an entry's files, or its folder.
    File(io::Error),
    /// It's a request nobody should make, or there are too many.
    Request,
    /// The collection couldn't be opened, and why.
    Unavailable(String),
    /// Its thread ended. What was asked may be done all the same.
    Stopped,
}

impl Refusal {
    /// For the user. Not for the log: a rule's own words may quote an entry.
    pub fn about(&self, names: &Names) -> String {
        let Names { one, all } = names;
        match self {
            Refusal::Missing => format!("That {one} is gone."),
            Refusal::Busy => format!("That {one} is still being worked on."),
            Refusal::InUse => format!("Another program is using that {one}'s file, so it wasn't removed."),
            Refusal::SomeInUse(1) => "One wasn't removed, as another program is using its file.".into(),
            Refusal::SomeInUse(n) => format!("{n} weren't removed, as other programs are using their files."),
            Refusal::Rule(why) => why.clone(),
            Refusal::Lost => format!("The list of {all} is gone, so nothing was changed. Put it back, or restart Drawer to begin a new one."),
            Refusal::Damaged(line) => format!("Could not read {all}: line {line} is damaged. The files were left as they are."),
            Refusal::Unreadable => format!("Could not save {all}: it couldn't be read back. The files were left as they are."),
            Refusal::List(e) => e.about(all),
            Refusal::File(e) => format!("Could not save or read a file of {all}: {e}"),
            Refusal::Request => "That can't be done now.".into(),
            Refusal::Unavailable(why) => why.clone(),
            Refusal::Stopped => format!("Drawer stopped working on {all}. Look whether it's done before trying again."),
        }
    }
}

/// Only what kind it is, so that it may go to the log.
impl fmt::Debug for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Refusal::Missing => "missing",
            Refusal::Busy => "busy",
            Refusal::InUse | Refusal::SomeInUse(_) => "in use",
            Refusal::Rule(_) => "refused by a rule",
            Refusal::Lost => "list gone",
            Refusal::Damaged(line) => return write!(f, "list damaged at line {line}"),
            Refusal::Unreadable => "list would be damaged",
            Refusal::List(StorageError::Read { .. }) => "list not read",
            Refusal::List(_) => "list not saved",
            Refusal::File(_) => "file not saved or read",
            Refusal::Request => "bad request",
            Refusal::Unavailable(_) => "not open",
            Refusal::Stopped => "stopped",
        })
    }
}

impl From<String> for Refusal {
    fn from(why: String) -> Refusal {
        Refusal::Rule(why)
    }
}

impl From<&str> for Refusal {
    fn from(why: &str) -> Refusal {
        Refusal::Rule(why.into())
    }
}

#[derive(Debug)]
#[must_use]
pub enum Outcome<T> {
    /// It's saved.
    Committed(T),
    /// There was nothing to save.
    Unchanged(T),
    /// Some of it is saved, and why the rest isn't.
    Partial(T, Refusal),
    /// The list is as it was.
    Refused(Refusal),
}

impl<T> Outcome<T> {
    /// Whether the list on disk is another one for it.
    pub fn saved(&self) -> bool {
        matches!(self, Outcome::Committed(_) | Outcome::Partial(..))
    }

    /// What the user should hear of.
    pub fn problem(&self) -> Option<&Refusal> {
        match self {
            Outcome::Committed(_) | Outcome::Unchanged(_) => None,
            Outcome::Partial(_, why) | Outcome::Refused(why) => Some(why),
        }
    }

    /// All of it, or why not. Done in part is an error here.
    pub fn whole(self) -> Result<T, Refusal> {
        match self {
            Outcome::Committed(v) | Outcome::Unchanged(v) => Ok(v),
            Outcome::Partial(_, why) | Outcome::Refused(why) => Err(why),
        }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Outcome<U> {
        match self {
            Outcome::Committed(v) => Outcome::Committed(f(v)),
            Outcome::Unchanged(v) => Outcome::Unchanged(f(v)),
            Outcome::Partial(v, why) => Outcome::Partial(f(v), why),
            Outcome::Refused(why) => Outcome::Refused(why),
        }
    }
}

/// What became of the entries when a list was cleared. That some stay isn't a
/// problem, unless it's as their files are in use: then the change is a
/// [`Partial`](Outcome::Partial) one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    pub gone: usize,
    /// The user wants these kept ([`Policy::stays`](super::Policy::stays)).
    pub kept: usize,
    /// Of the others, those being worked on ([`Policy::busy`](super::Policy::busy)).
    pub busy: usize,
    /// Those that should have gone.
    pub in_use: usize,
}

#[derive(Debug)]
#[must_use]
pub struct Change<T> {
    pub outcome: Outcome<T>,
    /// What a window shows may not be what's on disk: this changed it, or
    /// another process had, or the list can't be read any more.
    pub refresh: bool,
}

impl<T> Change<T> {
    /// It only looked.
    pub fn none(value: T) -> Change<T> {
        Change { outcome: Outcome::Unchanged(value), refresh: false }
    }

    pub fn refused(why: impl Into<Refusal>) -> Change<T> {
        Change { outcome: Outcome::Refused(why.into()), refresh: false }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Change<U> {
        Change { outcome: self.outcome.map(f), refresh: self.refresh }
    }
}

impl Change<Cleared> {
    /// For the user who asked for it: if there was something and all of it
    /// stays, they hear why. Files in use say so themselves.
    pub fn told(self) -> Change<()> {
        let why = match &self.outcome {
            Outcome::Unchanged(Cleared { kept: 0, busy: 0, .. }) => None,
            Outcome::Unchanged(Cleared { busy: 0, .. }) => Some("Nothing was cleared: everything there is kept."),
            Outcome::Unchanged(Cleared { kept: 0, .. }) => Some("Nothing was cleared: everything there is still being worked on."),
            Outcome::Unchanged(_) => Some("Nothing was cleared: everything there is kept or still being worked on."),
            _ => None,
        };
        match why {
            Some(why) => Change { outcome: Outcome::Refused(why.into()), refresh: self.refresh },
            None => self.map(|_| ()),
        }
    }
}
