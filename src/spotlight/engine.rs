//! Runs a query through every source and the ranker, off the UI thread.

use super::item::{Item, Query};
use super::rank::Ranker;
use super::source::Source;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

pub struct Outcome {
    pub items: Vec<Item>,
    /// One line per failed source.
    pub errors: Vec<String>,
}

/// Searches all sources at once, merges and ranks their items.
pub fn search(query: &Query, sources: &[Arc<dyn Source>], ranker: &dyn Ranker, cancel: &AtomicBool) -> Outcome {
    let results: Vec<_> = std::thread::scope(|s| {
        let running: Vec<_> = sources.iter().map(|src| s.spawn(move || src.search(query, cancel))).collect();
        running.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("a source crashed".into()))).collect()
    });
    let mut out = Outcome { items: Vec::new(), errors: Vec::new() };
    for r in results {
        match r {
            Ok(items) => out.items.extend(items),
            Err(e) => out.errors.push(e),
        }
    }
    ranker.rank(&query.text, &mut out.items);
    out.items.truncate(query.limit);
    out
}
