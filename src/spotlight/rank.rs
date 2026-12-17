//! Sorting: merges what the sources found into one ordered list.

use super::item::Item;

pub trait Ranker: Send + Sync {
    /// Sets each item's `score` and sorts best first.
    fn rank(&self, query: &str, items: &mut Vec<Item>);
}

/// Scores how well the title matches the query, then nudges by the source's
/// own order and away from places people rarely mean.
pub struct Relevance;

/// Path parts that are almost never what the user is looking for.
const NOISE: &[&str] = &["\\appdata\\", "\\$recycle.bin\\", "\\windows\\winsxs\\", "\\node_modules\\", "\\.git\\", "\\target\\", "\\.cargo\\registry\\"];

impl Relevance {
    fn score(query: &[String], item: &Item) -> f32 {
        let title = item.title.to_lowercase();
        let stem = title.rsplit_once('.').map_or(title.as_str(), |(s, _)| s);
        let mut score = 0.;
        for term in query {
            score += if title == *term || stem == term {
                100.
            } else if title.starts_with(term.as_str()) {
                60.
            } else if word_start(&title, term) {
                40.
            } else if title.contains(term.as_str()) {
                20.
            } else {
                0. // matched on the path or by Everything's own syntax
            };
        }
        // The source's own order breaks ties.
        score += 10. / (1. + item.source_rank as f32);
        let path = item.subtitle.to_lowercase() + "\\";
        if NOISE.iter().any(|n| path.contains(n)) {
            score -= 60.;
        }
        // Shallower paths first.
        score - path.matches('\\').count() as f32 * 0.5
    }
}

/// `term` starts a word in `s` (after a space, dash, dot, underscore…).
fn word_start(s: &str, term: &str) -> bool {
    s.match_indices(term).any(|(i, _)| i == 0 || s[..i].ends_with(|c: char| !c.is_alphanumeric()))
}

impl Ranker for Relevance {
    fn rank(&self, query: &str, items: &mut Vec<Item>) {
        let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        for item in items.iter_mut() {
            item.score = Self::score(&terms, item);
        }
        items.sort_by(|a, b| b.score.total_cmp(&a.score));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn item(title: &str, dir: &str, rank: usize) -> Item {
        Item { source: "t", kind: "t", id: format!("{dir}\\{title}"), title: title.into(), subtitle: dir.into(), source_rank: rank, score: 0., data: Arc::new(()) }
    }

    #[test]
    fn exact_and_prefix_beat_source_order() {
        let mut items = vec![
            item("my-report-old.docx", r"C:\Users\me\Documents", 0),
            item("report.docx", r"C:\Users\me\AppData\Local\Temp", 1),
            item("reports", r"C:\Users\me\Documents", 2),
            item("report.docx", r"C:\Users\me\Documents", 3),
        ];
        Relevance.rank("report", &mut items);
        let order: Vec<_> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(order[0], r"C:\Users\me\Documents\report.docx");
        assert_eq!(order[1], r"C:\Users\me\Documents\reports");
        // AppData is noise, even with an exact name.
        assert_eq!(order[3], r"C:\Users\me\AppData\Local\Temp\report.docx");
    }
}
