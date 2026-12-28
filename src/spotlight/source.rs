//! Sourcing: where results come from.

use crate::platform::shell::LaunchOutcome;
use super::item::{Item, Query};
use super::sources::actions::OPEN;
use crate::core::commands::{Act, Offer};
use crate::core::registry::Registry;
use std::sync::atomic::AtomicBool;

/// The commands of the search bar that a source does (`spotlight::offers`), and
/// `OPEN`.
pub const REVEAL: &str = "search:reveal";
pub const ADMIN: &str = "search:admin";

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

/// The offers of an item that can be opened in these `ways`.
pub fn opens(commands: &Registry, ways: &[Activation], act: impl Fn(Activation) -> Act) -> Vec<Offer> {
    ways.iter().filter_map(|&how| Some(Offer { meta: commands.find(how.id())?.meta, label: None, act: act(how) })).collect()
}

/// Whether Windows can run this as administrator, by its name: a program, a
/// console or a script it has that for. Of a shortcut only opening it tells.
pub fn elevates(path: &str) -> bool {
    let ext = path.rsplit(['\\', '/']).next().and_then(|name| name.rsplit_once('.')).map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase());
    matches!(ext.as_str(), "exe" | "bat" | "cmd" | "msc" | "cpl" | "lnk")
}

pub trait Source: Send + Sync {
    /// Unique; items carry it so activation finds their source again.
    fn name(&self) -> &'static str;
    /// Runs on a worker thread. `cancel` turns true once a newer query has
    /// replaced this one: stop early and return anything.
    fn search(&self, query: &Query, cancel: &AtomicBool) -> Result<Vec<Item>, String>;
    /// A quick first answer from what the source already has (say, an
    /// earlier search's results narrowed down), shown until `search` answers.
    /// Possibly incomplete. Must not block.
    fn provisional(&self, _query: &Query) -> Option<Vec<Item>> {
        None
    }
    /// A cheaper, smaller search to show while `search` runs, for a source
    /// that takes long. Runs on a worker thread; `search` follows it.
    fn first(&self, _query: &Query, _cancel: &AtomicBool) -> Option<Vec<Item>> {
        None
    }
    /// Answers from memory, within a frame or two. The others (Everything)
    /// are what a search waits for.
    fn quick(&self) -> bool {
        true
    }
    /// Opens one of this source's items.
    fn activate(&self, item: &Item, how: Activation) -> LaunchOutcome;
    /// What can be done with one of this source's items, for a menu and a key
    /// alike: only what makes sense for it, and it's instant, never reading the
    /// disk (`core::commands`). `query`: the search it was found with, for the
    /// tray to count what it launches by. None by default: a source that has its
    /// items opened by another needs none.
    fn offers(&self, _item: &Item, _query: &str) -> Vec<Offer> {
        Vec::new()
    }
    /// One of this source's items again, by its id, without a search: for
    /// pinned and nicknamed items, shown the moment the query matches them.
    /// Must be quick. None if it's gone.
    fn resolve(&self, _id: &str) -> Option<Item> {
        None
    }
}
