//! What can be done with the text itself (`crate::patterns`): a YouTube link
//! can be downloaded, say. Picking one hands it to the tray.

use crate::platform::shell::LaunchOutcome;
use super::actions::{ActionHit, KIND};
use crate::patterns::{self, Pattern};
use crate::spotlight::item::{Item, Query};
use crate::spotlight::source::{Activation, Source};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The text is of the very form this is for: above anything found by name.
const BOOST: f32 = 1000.;

pub struct Patterns;

fn item((p, text): (&'static Pattern, String)) -> Item {
    let mut it = Item::new(patterns::SOURCE, KIND, patterns::item_id(p, &text), p.title.into(), p.subtitle.into(), 0, Arc::new(ActionHit(p.icon)));
    it.boost = BOOST;
    it
}

impl Source for Patterns {
    fn name(&self) -> &'static str {
        patterns::SOURCE
    }

    fn search(&self, query: &Query, _cancel: &AtomicBool) -> Result<Vec<Item>, String> {
        Ok(patterns::matching(&query.text).map(item).collect())
    }

    fn provisional(&self, query: &Query) -> Option<Vec<Item>> {
        Some(patterns::matching(&query.text).map(item).collect())
    }

    fn activate(&self, item: &Item, _how: Activation) -> LaunchOutcome {
        let Some((p, text)) = patterns::by_item_id(&item.id) else { return LaunchOutcome::Failed("not a pattern".into()) };
        patterns::ask_tray(p, &text).into()
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        patterns::by_item_id(id).map(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spotlight::engine;
    use crate::spotlight::rank::Relevance;

    #[test]
    fn a_link_s_action_comes_first_and_opens_at_once() {
        let link = "https://youtu.be/jNQXAC9IVRw";
        let found = Patterns.search(&Query { text: link.into(), limit: 9 }, &AtomicBool::new(false));
        let file = Item::new("everything", "file", r"C:\a.url".into(), link.into(), String::new(), 0, Arc::new(()));
        let out = engine::merge(link, &[Ok(vec![file]), found], &Relevance, 9);
        assert_eq!((out.items.len(), out.items[0].title.as_str()), (2, "Download video"));
        assert!(engine::sure(link, &out.items));
    }
}
