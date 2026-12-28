//! The old names of `search::rank`, for the tests in `features/saved.rs` only.
//! They rank bare items.

use crate::search::item::Item;
use crate::search::rank::{Ranked, Ranker as _};

pub trait Ranker {
    fn rank(&self, query: &str, items: &mut Vec<Item>);
}

pub struct Relevance;

impl Ranker for Relevance {
    fn rank(&self, query: &str, items: &mut Vec<Item>) {
        let mut rows: Vec<Ranked> = items.drain(..).map(Ranked::from).collect();
        crate::search::rank::Relevance.rank(query, &mut rows);
        items.extend(rows.into_iter().map(|r| r.item));
    }
}
