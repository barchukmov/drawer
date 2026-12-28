//! What can be done with the text itself (`crate::patterns`): a YouTube link
//! can be downloaded, say. Picking one hands it to the tray.

use crate::platform::shell::LaunchOutcome;
use super::actions::{ActionHit, KIND};
use crate::core::commands::{Act, After, Command, Offer};
use crate::core::registry::Registry;
use crate::patterns;
use crate::search::item::{Item, Query};
use crate::search::source::{only_open, only_opens, Activation, Answer, Source, Weight};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The text is of the very form this is for: above anything found by name.
const BOOST: f32 = 1000.;

pub struct Patterns<'a>(pub &'a Registry);

fn item((c, text): (Command, String)) -> Item {
    let m = &c.meta;
    let mut it = Item::new(patterns::SOURCE, KIND, patterns::item_id(m, &text), m.title.clone(), m.subtitle.clone(), 0, Arc::new(ActionHit { icon: m.icon.clone(), text: Some(text) }));
    it.boost = BOOST;
    it
}

impl Source for Patterns<'_> {
    fn name(&self) -> &str {
        patterns::SOURCE
    }

    fn search(&self, query: &Query, _cancel: &AtomicBool) -> Answer {
        Ok(patterns::matching(self.0, &query.text).into_iter().map(item).collect())
    }

    fn provisional(&self, query: &Query) -> Option<Vec<Item>> {
        Some(patterns::matching(self.0, &query.text).into_iter().map(item).collect())
    }

    fn weight(&self) -> Weight {
        Weight::Exact
    }

    fn activate(&self, item: &Item, how: Activation) -> LaunchOutcome {
        if let Err(e) = only_opens(how) {
            return LaunchOutcome::Failed(e);
        }
        let Some((c, text)) = patterns::by_item_id(self.0, &item.id) else { return LaunchOutcome::Failed("not a pattern".into()) };
        patterns::ask_tray(&c.meta, &text).into()
    }

    fn offers(&self, item: &Item, _query: &str) -> Option<Vec<Offer>> {
        let Some((c, text)) = patterns::by_item_id(self.0, &item.id) else { return Some(Vec::new()) };
        Some(only_open(self.0, Act::Work(Arc::new(move || {
            patterns::ask_tray(&c.meta, &text)?;
            Ok(After::Opened)
        }))))
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        patterns::by_item_id(self.0, id).map(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::engine;
    use crate::search::fake::Fake;
    use crate::search::rank::Relevance;
    use crate::search::registry::Sources;
    use crate::search::source::OPEN;

    #[test]
    fn a_link_s_action_comes_first_and_opens_at_once() {
        let link = "https://youtu.be/jNQXAC9IVRw";
        let r = crate::spotlight::sources::actions::tests::commands();
        patterns::register(&r);
        let sources = Sources::new([Fake::new(patterns::SOURCE).weight(Weight::Exact).source()]);
        let found = Patterns(&r).search(&Query { text: link.into(), candidates: 9 }, &AtomicBool::new(false));
        let file = Item::new("everything", "file", r"C:\a.url".into(), link.into(), String::new(), 0, Arc::new(()));
        let out = engine::merge(link, &[Ok(vec![file]), found], &sources, &Relevance, 9, |_| true);
        assert_eq!((out.items.len(), out.items[0].title.as_str()), (2, "Download video"));
        assert!(engine::sure(&out.items));
        // Enter's is all there is to do with it.
        let (it, offers) = (&out.items[0].item, Patterns(&r).offers(&out.items[0], link).unwrap());
        assert!(matches!(&offers[..], [Offer { act: Act::Work(_), meta, .. }] if meta.id == OPEN));
        for how in [Activation::Reveal, Activation::Admin] {
            assert!(matches!(Patterns(&r).activate(it, how), LaunchOutcome::Failed(_)));
        }
        assert!(crate::spotlight::links::of(it).is_some());
    }
}
