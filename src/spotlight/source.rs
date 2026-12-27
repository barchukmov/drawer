//! Sourcing: where results come from.

use crate::platform::shell::LaunchOutcome;
use super::item::{Item, Query};
use crate::core::commands::Offer;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Activation {
    /// Enter: open the item.
    Open,
    /// Ctrl+Enter: show it in its folder.
    Reveal,
    /// Ctrl+Shift+Enter: open it as administrator (where that means anything).
    Admin,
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
    /// tray to count what it launches by. None by default: until a source says,
    /// `activate` is all there is.
    #[allow(dead_code)] // until the bar's menu and keys go by them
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
