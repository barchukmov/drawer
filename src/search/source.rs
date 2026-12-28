//! Sourcing: where results come from. A source has to have a name, search and
//! open what it found; everything else has a default that suits one that does no
//! more than that.

use super::item::{Item, Kinds, Query};
use crate::base::notices::Problem;
use crate::core::commands::{Act, Offer};
use crate::core::registry::Registry;
use crate::platform::shell::LaunchOutcome;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// The commands of the search bar that a source does: what Enter does, and the
/// other two ways to open an item, and copying its web address, if it has one
/// (`spotlight::offers`).
pub const OPEN: &str = "search:open";
pub const REVEAL: &str = "search:reveal";
pub const ADMIN: &str = "search:admin";
pub const COPY_URL: &str = "search:copy-url";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Activation {
    /// Enter: open the item.
    Open,
    /// Ctrl+Enter: show it in its folder.
    Reveal,
    /// Ctrl+Shift+Enter: open it as administrator (where that means anything).
    Admin,
}

impl Activation {
    /// The command that does this.
    pub fn id(self) -> &'static str {
        match self {
            Activation::Open => OPEN,
            Activation::Reveal => REVEAL,
            Activation::Admin => ADMIN,
        }
    }
}

/// How much a source's word counts for: what the ranker gives its items for
/// matching well, and when Enter may open one without waiting for the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Weight {
    /// Things found among many others, like files.
    #[default]
    Ordinary,
    /// Things to launch, by names the user knows. One that matches well comes
    /// above the files that do, and is plainly what was typed.
    Launch,
    /// Only for text of a very certain form (a link), so that it's plainly what
    /// was typed whatever its title.
    Exact,
}

/// What a source found, or why it has nothing to say.
pub type Answer = Result<Vec<Item>, Unanswered>;

/// Why a source has nothing to say, for the user. It's shown beside the results
/// and never among them: it has no place, no pin, no nickname and no picks.
#[derive(Clone)]
pub struct Unanswered {
    pub text: String,
    /// What would help, as a button by the text: start a program, say. No
    /// command that's registered, as there's no item to do it with. Once it's
    /// done the window searches again.
    pub fix: Option<Offer>,
}

impl std::fmt::Debug for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.text.fmt(f)
    }
}

impl<T: Into<String>> From<T> for Unanswered {
    fn from(text: T) -> Self {
        Unanswered { text: text.into(), fix: None }
    }
}

/// The file or folder an item is, as it was when it was found. Whether there's
/// something to show of it, or to convert, is up to who does that.
#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    pub path: PathBuf,
    pub is_dir: bool,
    pub modified: Option<SystemTime>,
    pub size: Option<u64>,
}

pub trait Source: Send + Sync {
    /// Unique, and always the same: items carry it, and so do the files, with
    /// what was pinned or given a shortcut.
    fn name(&self) -> &str;
    /// Runs on a worker thread. `cancel` turns true once a newer query has
    /// replaced this one: stop early and return anything.
    fn search(&self, query: &Query, cancel: &AtomicBool) -> Answer;
    /// Opens one of this source's items, on a thread for that. The user may also
    /// decline it, which is no error.
    fn activate(&self, item: &Item, how: Activation) -> LaunchOutcome;

    // ------------------------------------------------ how it's waited for ----

    /// A quick first answer from what the source already has (say, an
    /// earlier search's results narrowed down), shown until `search` answers.
    /// Possibly incomplete. Must not block.
    fn provisional(&self, _query: &Query) -> Option<Vec<Item>> {
        None
    }
    /// A cheaper, smaller search to show while `search` runs, for a source
    /// that takes long (not [`quick`](Source::quick)). Runs on a worker thread;
    /// `search` follows it.
    fn first(&self, _query: &Query, _cancel: &AtomicBool) -> Option<Vec<Item>> {
        None
    }
    /// Answers from memory, within a frame or two. The others (Everything)
    /// are what a search waits for.
    fn quick(&self) -> bool {
        true
    }

    /// The files of these kinds that match the query, newest first, for a window
    /// that lists files: with an empty query, those the user may be looking for.
    /// Their [`preview`](Source::preview) says where they are. On a worker thread,
    /// as `search`. None: it has no files to list.
    fn browse(&self, _query: &Query, _files: &Kinds, _cancel: &AtomicBool) -> Option<Answer> {
        None
    }

    // ----------------------------------------------- what its items can do ----

    fn weight(&self) -> Weight {
        Weight::Ordinary
    }
    /// One of this source's items again, by its id, without a search: for
    /// pinned and nicknamed items, shown the moment the query matches them, and
    /// for shortcuts. Must be quick, but may look at the disk, so it's for a
    /// worker thread. None if it's gone, or, for every item, if the source
    /// can't: then a shortcut can't open them.
    fn resolve(&self, _id: &str) -> Option<Item> {
        None
    }
    /// Why [`resolve`](Source::resolve) has nothing for an id, if there's more
    /// to say than that it's gone. For a worker thread.
    fn missing(&self, _id: &str) -> Option<Problem> {
        None
    }
    /// What can be done with one of this source's items, for a menu and a key
    /// alike: only what makes sense for it, and it's instant, never reading the
    /// disk (`core::commands`). `query`: the search it was found with, for the
    /// tray to count what it launches by. None, the default: it opens, by
    /// `activate`, and that's all.
    fn offers(&self, _item: &Item, _query: &str) -> Option<Vec<Offer>> {
        None
    }
    /// The files an item is dragged out as. Instant, by what's loaded already:
    /// the mouse is on its way.
    fn files(&self, _item: &Item) -> Vec<PathBuf> {
        Vec::new()
    }
    /// The file to show beside an item. Instant, by what's loaded already.
    fn preview(&self, _item: &Item) -> Option<Preview> {
        None
    }
}

// ------------------------------------------------------ for sources to use ----

/// The offer of one of the bar's commands. None if that isn't registered.
pub fn offer(commands: &Registry, id: &str, act: Act) -> Option<Offer> {
    Some(Offer { meta: commands.find(id)?.meta, label: None, act })
}

/// The offers of an item that can be opened in these `ways`.
pub fn opens(commands: &Registry, ways: &[Activation], act: impl Fn(Activation) -> Act) -> Vec<Offer> {
    ways.iter().filter_map(|&how| offer(commands, how.id(), act(how))).collect()
}

/// The offer of an item that Enter does something with, and that's all.
pub fn only_open(commands: &Registry, act: Act) -> Vec<Offer> {
    offer(commands, OPEN, act).into_iter().collect()
}

/// The same for `Source::activate`: these are in no folder, and no program to
/// open as administrator. Else Ctrl+Enter would run them like Enter.
pub fn only_opens(how: Activation) -> Result<(), String> {
    let what = match how {
        Activation::Open => return Ok(()),
        Activation::Reveal => "Show in folder",
        Activation::Admin => "Open as administrator",
    };
    Err(format!("\"{what}\" can't be done here."))
}

/// Whether Windows can run this as administrator, by its name: a program, a
/// console or a script it has that for. Of a shortcut only opening it tells.
pub fn elevates(path: &str) -> bool {
    let ext = path.rsplit(['\\', '/']).next().and_then(|name| name.rsplit_once('.')).map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase());
    matches!(ext.as_str(), "exe" | "bat" | "cmd" | "msc" | "cpl" | "lnk")
}
