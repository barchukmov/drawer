//! What a window asks for, by the entry's id. Any process can send one, so it's
//! checked before it's accepted, and accepted never means done: the entry is
//! looked up in the list on disk when its turn comes.

use super::change::Change;
use super::collection::{Collection, Policy};
use super::record::is_id;
use crate::base::messages::Request;
use std::fmt::Debug;

/// What a request is about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum About {
    /// One entry: it has its id.
    Entry,
    /// All of them: it has none.
    All,
}

/// A collection that takes requests.
pub trait Handles: Policy {
    /// Its `Debug` goes to the log.
    type Verb: Copy + Debug + Send + 'static;

    fn about(what: Self::Verb) -> About;

    /// Does it, on the collection's thread. What only reads the list, or can't
    /// be done, is [`Change::none`] or [`Change::refused`].
    fn run(collection: &mut Collection<Self>, what: Self::Verb, id: &str) -> Change<()>;
}

pub(super) fn valid<P: Handles>(Request { what, id }: &Request<P::Verb>) -> bool {
    match P::about(*what) {
        About::Entry => is_id(id),
        About::All => id.is_empty(),
    }
}
