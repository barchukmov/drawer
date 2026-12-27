//! Drawer's own actions (`crate::actions`), found by title or keyword.
//! Picking one hands it to the tray, which runs it on the window the bar
//! was opened over.

use crate::platform::shell::LaunchOutcome;
use crate::actions::{self, Action};
use crate::spotlight::fuzzy::fuzzy;
use crate::spotlight::item::{Item, Query};
use crate::spotlight::rank::app_priority;
use crate::spotlight::source::{Activation, Source};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The view that draws these items.
pub const KIND: &str = "action";
/// Like apps: above files that match as well (the ranker adds the same
/// priority on top for good title matches).
const BOOST: f32 = 15.;
/// Weaker matches (scattered letters) are noise for a dozen short titles.
const MIN_MATCH: f32 = 45.;

/// What the view needs: the icon.
pub struct ActionHit(pub &'static str);

pub struct Actions;

fn item(a: &'static Action) -> Item {
    Item::new(actions::SOURCE, KIND, actions::item_id(a), a.title.into(), a.subtitle.into(), 0, Arc::new(ActionHit(a.icon)))
}

impl Source for Actions {
    fn name(&self) -> &'static str {
        actions::SOURCE
    }

    fn search(&self, query: &Query, _cancel: &AtomicBool) -> Result<Vec<Item>, String> {
        Ok(find(&query.text))
    }

    fn provisional(&self, query: &Query) -> Option<Vec<Item>> {
        Some(find(&query.text)) // a dozen titles: instant
    }

    fn activate(&self, item: &Item, _how: Activation) -> LaunchOutcome {
        let Some(a) = actions::by_item_id(&item.id) else { return LaunchOutcome::Failed("not an action".into()) };
        // Opened: the tray took it. For a launch that's not enough to count
        // the pick, so the bar asks for those itself, with the search.
        actions::ask_tray(a, None).into()
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        let mut it = item(actions::by_item_id(id)?);
        it.boost = BOOST;
        Some(it)
    }
}

/// The actions the query matches, best first.
fn find(text: &str) -> Vec<Item> {
    let q = text.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(f32, Item)> = Vec::new();
    for a in actions::ALL.iter().filter(|a| a.in_bar) {
        let by_title = fuzzy(q, a.title).filter(|m| m.score >= MIN_MATCH);
        let by_keyword = fuzzy(q, a.keywords).map(|m| m.score).filter(|&s| s >= MIN_MATCH);
        let (score, highlights, boost) = match (by_title, by_keyword) {
            (Some(m), _) => (m.score, m.ranges, BOOST),
            // Only a keyword matched: the ranker sees no title match, so the
            // boost carries part of it, as for an app found by its exe name.
            (None, Some(s)) => (s * 0.7, Vec::new(), BOOST + s * 0.4 + app_priority(s)),
            (None, None) => continue,
        };
        let mut it = item(a);
        it.highlights = highlights;
        it.boost = boost;
        found.push((score, it));
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found
        .into_iter()
        .enumerate()
        .map(|(rank, (_, mut it))| {
            it.source_rank = rank;
            it
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spotlight::rank::{Ranker, Relevance};

    fn titles(q: &str) -> Vec<String> {
        find(q).into_iter().map(|i| i.title).collect()
    }

    #[test]
    fn finds_by_title_and_keyword() {
        assert_eq!(titles("terminal")[0], "Open Terminal here");
        assert_eq!(titles("zed")[0], "Open Zed here");
        assert_eq!(titles("drawer set")[0], "Open Drawer settings");
        assert_eq!(titles("ocr").len(), 2); // by keyword, both OCR actions
        assert_eq!(titles("zoom")[0], "Open my Zoom room");
        assert_eq!(titles("7zip")[0], "Zip or unzip");
        assert!(titles("hebrew").contains(&"Swap keyboard language".to_string()));
        assert!(titles("").is_empty());
        // loose letter soup finds nothing
        assert!(titles("xqzv").is_empty());
        assert!(titles("chrome").is_empty());
    }

    #[test]
    fn the_bar_toggle_is_not_offered_in_the_bar() {
        assert!(titles("search bar").is_empty());
        assert!(Actions.resolve("action:search-bar").is_some()); // still bindable
    }

    #[test]
    fn ranks_like_an_app_against_files() {
        let mut items = find("terminal");
        let mut file = Item::new("everything", "file", r"C:\Users\me\terminal-notes.txt".into(), "terminal-notes.txt".into(), String::new(), 0, Arc::new(()));
        file.boost = 2.;
        items.push(file);
        Relevance.rank("terminal", &mut items);
        assert_eq!(items[0].title, "Open Terminal here");
    }
}
