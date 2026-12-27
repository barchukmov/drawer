//! Sorting: merges what the sources found into one ordered list.

use super::bias::{self, Bias};
use super::fuzzy::fuzzy;
use super::history;
use super::item::Item;

pub trait Ranker: Send + Sync {
    /// Sets each item's `score` and sorts best first.
    fn rank(&self, query: &str, items: &mut Vec<Item>);
}

/// What an app earns on top of its own boost for matching the query well. Files
/// get a title match, a run count and a shallow path going for them; without
/// this, "chrome" put chrome.exe (a better title match than "Google Chrome")
/// and the Chrome cache folder above the app. A weak match earns nothing, so a
/// file that fits much better still wins.
const APP_PRIORITY: f32 = 35.;

/// The priority an app gets for a title match of this score (0..100): none for
/// loose fuzzy matches, all of it from a word-start match upwards.
pub fn app_priority(match_score: f32) -> f32 {
    APP_PRIORITY * ((match_score - 40.) / 30.).clamp(0., 1.)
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
        // Drawer's actions are things to launch too, and saved texts have names of the user's own.
        let apps = if matches!(item.source, "apps" | crate::actions::SOURCE | crate::saved_texts::SOURCE) { app_priority(title) } else { 0. };
        title + apps + item.boost + picked + 5. / (1. + item.source_rank as f32) + bias.score(query, &item.id, &item.title)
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
            item.alias = bias.nick_for(query, &item.id);
            // A nicknamed file with no icon of its own choosing shows its real Windows icon.
            let named = bias.nicks_of(&item.id).next().is_some();
            // A saved image or file brings its own.
            let own = item.nick_icon.take().filter(|_| item.source == crate::saved_texts::SOURCE);
            item.nick_icon = bias.icon_for(query, &item.id).map(str::to_string).or_else(|| (named && item.kind == super::sources::everything::KIND).then(|| item.id.clone())).or(own);
        }
        items.sort_by(|a, b| b.score.total_cmp(&a.score));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn app(title: &str, rank: usize) -> Item {
        let mut it = Item::new("apps", "app", format!("shell:AppsFolder\\{title}"), title.into(), String::new(), rank, Arc::new(()));
        it.boost = 15.; // what the apps source sets
        it
    }

    /// A file as the Everything source would boost it.
    fn file(path: &str, run_count: u32, rank: usize) -> Item {
        let title = path.rsplit('\\').next().unwrap().to_string();
        let mut it = Item::new("files", "file", path.into(), title, String::new(), rank, Arc::new(()));
        let depth = path.matches('\\').count() as f32;
        it.boost = -0.5 * (depth + 1.) + (4. * (1. + run_count as f32).ln()).min(12.);
        it
    }

    fn order(query: &str, mut items: Vec<Item>) -> Vec<String> {
        Relevance.rank(query, &mut items);
        items.into_iter().map(|i| i.title).collect()
    }

    #[test]
    fn app_beats_files_of_the_same_name() {
        let items = vec![
            file(r"C:\Users\me\AppData\Local\Google\Chrome", 0, 0),
            file(r"D:\old\backup\chrome.exe", 9, 1),
            file(r"C:\Program Files\Google\Chrome\Application\chrome.exe", 40, 2),
            app("Google Chrome", 0),
        ];
        assert_eq!(order("chrome", items)[0], "Google Chrome");
    }

    #[test]
    fn note_finds_notepad_before_notes_txt() {
        let items = vec![file(r"C:\Windows\notepad.exe", 30, 0), file(r"C:\Users\me\notes.txt", 5, 1), app("Notepad", 0)];
        assert_eq!(order("note", items)[0], "Notepad");
        let items = vec![file(r"C:\Windows\System32\mspaint.exe", 20, 0), app("Paint", 0)];
        assert_eq!(order("paint", items)[0], "Paint");
    }

    #[test]
    fn exact_file_name_beats_a_loosely_matching_app() {
        // "report.pdf" doesn't match the app at all; a loose subsequence match
        // ("rpt" in "Reporter") earns no priority against an exact name.
        let items = vec![app("Reporter", 0), file(r"C:\Users\me\report.pdf", 0, 0)];
        assert_eq!(order("report.pdf", items)[0], "report.pdf");
        let items = vec![app("Reporter", 0), file(r"C:\Users\me\rpt", 0, 0)];
        assert_eq!(order("rpt", items)[0], "rpt");
    }

    #[test]
    fn priority_fades_with_match_quality() {
        assert_eq!(app_priority(20.), 0.);
        assert_eq!(app_priority(90.), APP_PRIORITY);
        assert!(app_priority(55.) > 0. && app_priority(55.) < APP_PRIORITY);
    }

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
