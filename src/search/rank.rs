//! Sorting: one ordered list out of what the sources found.

use super::item::Item;
use super::source::Weight;
use crate::spotlight::bias::{self, Bias};
use crate::spotlight::fuzzy::fuzzy;
use crate::spotlight::history;
use std::ops::{Deref, Range};

/// An item in the list for a query, with all that was worked out for that query:
/// an item found again, or taken from a cache, brings nothing of an earlier one.
#[derive(Clone)]
pub struct Ranked {
    pub item: Item,
    /// Its source's.
    pub weight: Weight,
    pub score: f32,
    /// How well the title matches (0..100); 0 if it doesn't.
    pub title_match: f32,
    /// Byte ranges of the title to highlight as matched.
    pub highlights: Vec<Range<usize>>,
    /// The nickname the query found this item by, and the byte ranges of it
    /// the query matched. The row shows it as the title, the real name below.
    pub alias: Option<(String, Vec<Range<usize>>)>,
    /// The picture its nickname gives it (`Nick::icon`), shown in place of
    /// its own icon.
    pub nick_icon: Option<String>,
    /// It has a nickname, whatever it was found by.
    pub named: bool,
}

impl Ranked {
    pub fn new(item: Item, weight: Weight) -> Ranked {
        let highlights = item.evidence.marks.clone();
        Ranked { item, weight, score: 0., title_match: 0., highlights, alias: None, nick_icon: None, named: false }
    }

    /// Whether it's plainly what was typed: its nickname, what a pasted link is
    /// for, or an app, action or saved text with a word starting that way.
    pub fn is_sure(&self) -> bool {
        self.alias.is_some()
            || match self.weight {
                Weight::Ordinary => false,
                Weight::Launch => self.title_match >= SURE,
                Weight::Exact => true,
            }
    }
}

/// For a list that isn't ranked, or not yet.
impl From<Item> for Ranked {
    fn from(item: Item) -> Ranked {
        Ranked::new(item, Weight::Ordinary)
    }
}

impl Deref for Ranked {
    type Target = Item;

    fn deref(&self) -> &Item {
        &self.item
    }
}

pub trait Ranker: Send + Sync {
    /// Works out each one's place for this query, also if it had one for another,
    /// and sorts best first. One row per item: of two with the same id, the one
    /// that was found stays rather than the one that was brought back.
    fn rank(&self, query: &str, items: &mut Vec<Ranked>);
}

/// What something to launch earns on top of its own boost for matching the query
/// well. Files get a title match, a run count and a shallow path going for them;
/// without this, "chrome" put chrome.exe (a better title match than "Google
/// Chrome") and the Chrome cache folder above the app. A weak match earns
/// nothing, so a file that fits much better still wins.
const LAUNCH_PRIORITY: f32 = 35.;

/// A word-start match or better: where `launch_priority` gives its all.
const SURE: f32 = 70.;

/// How much of a match with another of its names counts, next to the title's.
const OTHER_NAME: f32 = 0.4;

/// The priority for a match of this score (0..100): none for loose fuzzy matches,
/// all of it from a word-start match upwards.
fn launch_priority(match_score: f32) -> f32 {
    LAUNCH_PRIORITY * ((match_score - 40.) / (SURE - 40.)).clamp(0., 1.)
}

/// How well the title matches (0..100), plus the source's weight and boost, plus
/// what the user picked before, plus the user's bias (pins, nicknames, favorite
/// and buried folders), with the source's own order breaking ties.
pub struct Relevance;

impl Relevance {
    fn place(query: &str, row: &mut Ranked, bias: &Bias) {
        let item = &row.item;
        let matched = fuzzy(query, &item.title);
        // None: matched on the path, by another name, or by Everything's own syntax.
        let title = matched.as_ref().map_or(0., |m| m.score);
        let launch = |score| if row.weight == Weight::Launch { launch_priority(score) } else { 0. };
        let other = item.evidence.other_name.map_or(0., |s| s * OTHER_NAME + launch(s));
        let (for_query, ever) = history::picks(query, &item.id);
        let picked = (12. * for_query as f32).min(36.) + (3. * ever as f32).min(15.);
        let score = title + launch(title) + other + item.boost + picked + 5. / (1. + item.source_rank as f32) + bias.score(query, &item.id, &item.title);
        (row.score, row.title_match) = (score, title);
        row.highlights = match matched {
            Some(m) if item.evidence.marks.is_empty() => m.ranges,
            _ => item.evidence.marks.clone(),
        };
        row.alias = bias.nick_for(query, &item.id);
        row.nick_icon = bias.icon_for(query, &item.id).map(str::to_string);
        row.named = bias.nicks_of(&item.id).next().is_some();
    }
}

impl Ranker for Relevance {
    fn rank(&self, query: &str, items: &mut Vec<Ranked>) {
        items.sort_by_key(|i| i.cached);
        let mut seen = std::collections::HashSet::new();
        items.retain(|i| seen.insert(i.id.clone()));
        let bias = bias::current();
        for row in items.iter_mut() {
            Self::place(query, row, &bias);
        }
        items.sort_by(|a, b| b.score.total_cmp(&a.score));
    }
}

/// As the sources have them, for a list of files: they're newest first, and that
/// says more than their names. Nothing the user pinned, named or picked counts.
pub struct AsFound;

impl Ranker for AsFound {
    fn rank(&self, _query: &str, items: &mut Vec<Ranked>) {
        let mut seen = std::collections::HashSet::new();
        items.retain(|i| seen.insert(i.id.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::item::Evidence;
    use std::sync::Arc;

    fn app(title: &str, rank: usize) -> Ranked {
        let mut it = Item::new("apps", format!("shell:AppsFolder\\{title}"), title.into(), String::new(), rank, Arc::new(()));
        it.boost = 15.; // what the apps source sets
        Ranked::new(it, Weight::Launch)
    }

    /// A file as the Everything source would boost it.
    fn file(path: &str, run_count: u32, rank: usize) -> Ranked {
        let title = path.rsplit('\\').next().unwrap().to_string();
        let mut it = Item::new("files", path.into(), title, String::new(), rank, Arc::new(()));
        let depth = path.matches('\\').count() as f32;
        it.boost = -0.5 * (depth + 1.) + (4. * (1. + run_count as f32).ln()).min(12.);
        it.into()
    }

    fn order(query: &str, mut items: Vec<Ranked>) -> Vec<String> {
        Relevance.rank(query, &mut items);
        items.into_iter().map(|i| i.item.title).collect()
    }

    fn ranked(query: &str, row: Ranked) -> Ranked {
        let mut one = vec![row];
        Relevance.rank(query, &mut one);
        one.remove(0)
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
        assert_eq!(launch_priority(20.), 0.);
        assert_eq!(launch_priority(90.), LAUNCH_PRIORITY);
        assert!(launch_priority(55.) > 0. && launch_priority(55.) < LAUNCH_PRIORITY);
    }

    fn item(title: &str, boost: f32, rank: usize) -> Ranked {
        let mut it = Item::new("t", format!("test-only\\{title}\\{rank}"), title.into(), String::new(), rank, Arc::new(()));
        it.boost = boost;
        it.into()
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

    /// To the decimal as it was while the sources did part of the sum: an app,
    /// action or saved text got its priority by name, and one found by another
    /// name had 0.4 of that match and the priority in its boost.
    #[test]
    fn scores_are_what_they_were() {
        let close = |row: &Ranked, was: f32| assert!((row.score - was).abs() < 0.001, "{}: {} was {was}", row.title, row.score);
        let match_of = |query, title| fuzzy(query, title).map_or(0., |m| m.score);
        for query in ["chrome", "chr", "gc", "rpt", "o", "google chrome", "nothing like it"] {
            for (rank, title) in ["Google Chrome", "Chrome", "Reporter", "chrome.exe", "Outlook"].into_iter().enumerate() {
                let (m, by_order) = (match_of(query, title), 5. / (1. + rank as f32));
                close(&ranked(query, app(title, rank)), m + 35. * ((m - 40.) / 30.).clamp(0., 1.) + 15. + by_order);
                close(&ranked(query, item(title, -7.5, rank)), m - 7.5 + by_order);
            }
        }
        for s in [20., 55., 70., 100.] {
            let mut by_exe = app("Visual Studio Code", 1);
            by_exe.item.evidence = Evidence::other_name(s);
            close(&ranked("zzz", by_exe), 15. + s * 0.4 + 35. * ((s - 40.) / 30.).clamp(0., 1.) + 2.5);
        }
    }

    #[test]
    fn a_source_says_what_it_matched() {
        // Its own marks stay, also where the title matches otherwise.
        let mut marked = item("report.docx", 0., 0);
        marked.item.evidence = Evidence::marked(vec![7..11]);
        assert_eq!(ranked("report", marked).highlights, [7..11]);
        assert_eq!(ranked("report", item("report.docx", 0., 0)).highlights, [0..6]);
        // By another name it comes up, with nothing of its title marked, and
        // isn't sure: Enter waits.
        let mut other = app("Visual Studio Code", 0);
        other.item.evidence = Evidence::other_name(100.);
        let row = ranked("zzz", other);
        assert!(row.score > ranked("zzz", app("Visual Studio Code", 0)).score + 70.);
        assert!(row.highlights.is_empty() && row.title_match == 0. && !row.is_sure());
    }

    /// The same row for another query, as when an earlier search is narrowed down.
    #[test]
    fn nothing_of_an_earlier_query_stays() {
        let once = ranked("report", item("report.docx", 0., 0));
        let again = ranked("docx", once.clone());
        let fresh = ranked("docx", item("report.docx", 0., 0));
        assert_eq!((again.score, again.title_match, &again.highlights), (fresh.score, fresh.title_match, &fresh.highlights));
        assert_ne!(again.highlights, once.highlights);
        assert!(ranked("zzz", once).highlights.is_empty());
    }

    #[test]
    fn it_is_sure_by_its_weight() {
        let with = |query, title: &str, weight| ranked(query, Ranked { weight, ..item(title, 0., 0) }).is_sure();
        for (query, title, launch) in [("zed", "Zed", true), ("photoshop", "Adobe Photoshop 2026", true), ("rpt", "Reporter", false), ("zzz", "Zed", false)] {
            assert!(!with(query, title, Weight::Ordinary) && with(query, title, Weight::Exact), "{title}");
            assert_eq!(with(query, title, Weight::Launch), launch, "{title}");
        }
        assert!(Ranked { alias: Some(("z".into(), vec![])), ..item("Zed", 0., 0) }.is_sure());
    }

    #[test]
    fn the_one_that_was_found_stays_over_the_one_brought_back() {
        let mut back = app("Zed", 0);
        back.item.cached = true;
        back.item.subtitle = "old".into();
        let mut items = vec![back, app("Zed", 0)];
        Relevance.rank("zed", &mut items);
        assert_eq!((items.len(), items[0].subtitle.as_str()), (1, ""));
    }
}
