//! What can be done with the text itself (`crate::patterns`): what a link is to
//! can be downloaded, say. Picking one hands it to the tray.

use crate::platform::shell::LaunchOutcome;
use crate::core::commands::{Act, After, Command, Offer};
use crate::core::registry::Registry;
use crate::patterns;
use crate::search::item::{Icon, Item, Query};
use crate::search::source::{only_open, only_opens, Activation, Answer, Source, Weight};
use crate::spotlight::links;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The text is of the very form this is for: above anything found by name.
const BOOST: f32 = 1000.;

pub struct Patterns<'a>(pub &'a Registry);

fn item((c, text): (Command, String)) -> Item {
    let m = &c.meta;
    let mut it = Item::new(patterns::SOURCE, patterns::item_id(m, &text), m.title.clone(), m.subtitle.clone(), 0, Arc::new(()));
    it.icon = Some(Icon::Own(m.icon.clone()));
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
        let url = links::copy(self.0, &text);
        let open = Act::Work(Arc::new(move || {
            patterns::ask_tray(&c.meta, &text)?;
            Ok(After::Opened)
        }));
        Some(only_open(self.0, open).into_iter().chain(url).collect())
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        patterns::by_item_id(self.0, id).map(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::commands::{Does, Meta};
    use crate::search::engine;
    use crate::search::fake::Fake;
    use crate::search::rank::Relevance;
    use crate::search::registry::Sources;
    use crate::search::source::{COPY_URL, OPEN};

    #[test]
    fn a_link_s_action_comes_first_and_opens_at_once() {
        let link = "https://youtu.be/jNQXAC9IVRw";
        let r = crate::search::fake::commands();
        patterns::register(&r);
        let sources = Sources::new([Fake::new(patterns::SOURCE).weight(Weight::Exact).source()]);
        let found = Patterns(&r).search(&Query { text: link.into(), candidates: 9 }, &AtomicBool::new(false));
        let file = Item::new("everything", r"C:\a.url".into(), link.into(), String::new(), 0, Arc::new(()));
        let out = engine::merge(link, &[Ok(vec![file]), found], &sources, &Relevance, 9, |_| true);
        assert_eq!(out.items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Download video", "Download audio", link]);
        assert!(engine::sure(&out.items));
        // Enter's, and the link itself, is all there is to do with it.
        let (it, offers) = (&out.items[0].item, Patterns(&r).offers(&out.items[0], link).unwrap());
        assert_eq!(offers.iter().map(|o| o.meta.id.as_str()).collect::<Vec<_>>(), [OPEN, COPY_URL]);
        assert!(offers.iter().all(|o| matches!(o.act, Act::Work(_))));
        assert!(it.icon == Some(Icon::Own("download".into())) && Patterns(&r).files(it).is_empty() && Patterns(&r).preview(it).is_none());
        for how in [Activation::Reveal, Activation::Admin] {
            assert!(matches!(Patterns(&r).activate(it, how), LaunchOutcome::Failed(_)));
        }
    }

    /// A text needn't be a link.
    #[test]
    fn a_text_that_is_no_address_has_none_to_copy() {
        let r = crate::search::fake::commands();
        patterns::register(&r);
        let mut mail = r.all().into_iter().find(|c| matches!(c.does, Does::Text { .. })).unwrap();
        mail.meta = Arc::new(Meta { id: "pattern:mail".into(), ..(*mail.meta).clone() });
        mail.does = Does::Text { read: Arc::new(|t| t.contains('@').then(|| t.into())), run: Arc::new(|_, _| Err("no".into())) };
        r.register(mail).unwrap();
        let it = Patterns(&r).resolve("pattern:mail:me@example.com").unwrap();
        assert_eq!(Patterns(&r).offers(&it, "").unwrap().iter().map(|o| o.meta.id.clone()).collect::<Vec<_>>(), [OPEN]);
    }
}
