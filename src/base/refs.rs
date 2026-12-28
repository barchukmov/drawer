//! What shortcuts, pins, nicknames and "off in this program" rules point at.
//! Plain data: the settings file and the bias list hold it, and neither can
//! see what it leads to.

/// The sources of commands (`core::commands`), as saved in the files. The three
/// windows' own are also what [`Place::of`] goes by.
pub const ACTIONS: &str = "actions";
pub const PATTERNS: &str = "patterns";
pub const SEARCH: &str = "search";
pub const CLIPBOARD: &str = "clipboard";
pub const DICTATION: &str = "dictation";
/// The source of the user's saved items. Their ids are `saved:<id>`.
pub const SAVED: &str = "texts";

/// Something the search bar can find, or a command.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemRef {
    /// Who can bring it back by its id: only a hint, never part of comparing.
    pub source: String,
    /// Unique across all sources: `action:zed`, `saved:1766400000000-12-1`, a path.
    pub id: String,
    /// What it was called when it was saved, for when it's missing.
    pub title: String,
}

/// Where a shortcut works.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    Anywhere,
    /// Only in the search bar, or the clipboard history's window. Enter and
    /// Tab can be used alone there, but not what types, moves or edits in
    /// its box.
    Search,
    Clipboard,
    Dictation,
}

impl Place {
    /// Where an item's shortcut works, by its source.
    pub fn of(source: &str) -> Place {
        match source {
            SEARCH => Place::Search,
            CLIPBOARD => Place::Clipboard,
            DICTATION => Place::Dictation,
            _ => Place::Anywhere,
        }
    }

    /// The source of a window's commands. None for [`Place::Anywhere`].
    pub fn source(self) -> Option<&'static str> {
        match self {
            Place::Anywhere => None,
            Place::Search => Some(SEARCH),
            Place::Clipboard => Some(CLIPBOARD),
            Place::Dictation => Some(DICTATION),
        }
    }
}
