//! Merges what the sources found and has the ranker order it. The bar runs
//! each source on its own background task and calls `merge` as each one
//! finishes, so fast sources (apps) show before slow ones (files).

use super::item::Item;
use super::rank::Ranker;

pub struct Outcome {
    pub items: Vec<Item>,
    /// One line per failed source.
    pub errors: Vec<String>,
}

/// Merges the sources answered so far, ranks, keeps the best `limit`.
pub fn merge<'a>(query: &str, answered: impl IntoIterator<Item = &'a Result<Vec<Item>, String>>, ranker: &dyn Ranker, limit: usize) -> Outcome {
    let mut out = Outcome { items: Vec::new(), errors: Vec::new() };
    for r in answered {
        match r {
            Ok(items) => out.items.extend(items.iter().cloned()),
            Err(e) => out.errors.push(e.clone()),
        }
    }
    ranker.rank(query, &mut out.items);
    out.items.truncate(limit);
    out
}
