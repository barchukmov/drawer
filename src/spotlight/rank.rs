//! Sorting: merges what the sources found into one ordered list.

use super::bias::{self, Bias};
use super::fuzzy::fuzzy;
use super::history;
use super::item::Item;

pub trait Ranker: Send + Sync {
    /// Sets each item's `score` and sorts best first.
    fn rank(&self, query: &str, items: &mut Vec<Item>);
}

/// How well the title matches (0..100), plus the source's boost, plus what
/// the user picked before, plus the user's bias (pins, nicknames, favorite
/// and buried folders), with the source's own order breaking ties.
pub struct Relevance;

impl Relevance {
    fn score(query: &str, item: &mut Item, bias: &Bias) -> f32 {
        let matched = fuzzy(query, &item.title);
        let title = match &matched {
            Some(m) => m.score,
            None => 0., // matched on the path, or by Everything's own syntax
        };
        if item.highlights.is_empty() {
            if let Some(m) = matched {
                item.highlights = m.ranges;
            }
        }
        let (for_query, ever) = history::picks(query, &item.id);
        let picked = (12. * for_query as f32).min(36.) + (3. * ever as f32).min(15.);
        title + item.boost + picked + 5. / (1. + item.source_rank as f32) + bias.score(query, &item.id, &item.title)
    }
}

impl Ranker for Relevance {
    fn rank(&self, query: &str, items: &mut Vec<Item>) {
        // One row per item: a source's fresh copy over the bias cache's.
        items.sort_by_key(|i| i.cached);
        let mut seen = std::collections::HashSet::new();
        items.retain(|i| seen.insert(i.id.clone()));
        let bias = bias::current();
        for item in items.iter_mut() {
            item.score = Self::score(query, item, &bias);
        }
        items.sort_by(|a, b| b.score.total_cmp(&a.score));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn item(title: &str, boost: f32, rank: usize) -> Item {
        let mut it = Item::new("t", "t", format!("test-only\\{title}\\{rank}"), title.into(), String::new(), rank, Arc::new(()));
        it.boost = boost;
        it
    }

    #[test]
    fn match_quality_then_boost() {
        let mut items = vec![item("my-report-old.docx", 0., 0), item("report.docx", -60., 1), item("reports", 0., 2), item("report.docx", 0., 3)];
        Relevance.rank("report", &mut items);
        assert_eq!(items[0].source_rank, 3); // exact name, no penalty
        assert_eq!(items[1].source_rank, 2); // prefix
        assert_eq!(items[3].source_rank, 1); // noisy place sinks
        assert!(!items[0].highlights.is_empty());
    }
}
