//! Search, without its windows: what a source is, which there are, and how what
//! they find becomes one list.
//!
//! - `source`: the contract. A [`source::Source`] turns a query into
//!   [`item::Item`]s and opens them. It has no say in the order or the looks.
//! - `registry`: which sources there are, and which one an item is from. Nobody
//!   else compares names of sources.
//! - `engine`: runs them on worker threads, says when there is enough to show,
//!   and merges what they found.
//! - `rank`: orders that. What it works out for one query is in
//!   [`rank::Ranked`], around the item, and never in the item itself.
//! - `session`: one search box and what it found, for the bar, the picker in
//!   Settings and Convert alike. It says what to show, and when Enter opens it. It
//!   searches everything, or lists the files of some kinds.
//!
//! **Adding a source.** One that finds things and opens them is a file with a
//! `Source` of `name`, `search` and `activate`, and a line in the list of sources
//! (`spotlight::sources::register`). The rest has a default: its rows are drawn
//! plainly, Enter opens them, and they aren't offered for shortcuts, dragged,
//! previewed or converted.

pub mod engine;
#[cfg(test)]
pub mod fake;
pub mod item;
pub mod rank;
pub mod registry;
pub mod session;
pub mod source;
