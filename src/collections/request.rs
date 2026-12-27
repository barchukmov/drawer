//! What a window asks for, by the entry's id. Any process can send one, so it's
//! checked before it's accepted, and accepted never means done: the entry is
//! looked up in the list on disk when its turn comes.

use super::change::Change;
use super::collection::{Collection, Policy};
use super::record::is_id;
use serde::{Deserialize, Serialize};

/// What a request is about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum About {
    /// One entry: it has its id.
    Entry,
    /// All of them: it has none.
    All,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request<V> {
    pub what: V,
    pub id: String,
}

/// A collection that takes requests.
pub trait Handles: Policy {
    type Verb: Copy + Send + 'static;

    fn about(what: Self::Verb) -> About;

    /// Does it, on the collection's thread. What only reads the list, or can't
    /// be done, is [`Change::none`] or [`Change::refused`].
    fn run(collection: &mut Collection<Self>, what: Self::Verb, id: &str) -> Change<()>;
}

impl<V: Copy> Request<V> {
    pub(super) fn valid<P: Handles<Verb = V>>(&self) -> bool {
        match P::about(self.what) {
            About::Entry => is_id(&self.id),
            About::All => self.id.is_empty(),
        }
    }
}
