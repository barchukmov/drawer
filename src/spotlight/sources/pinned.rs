//! Pinned and nicknamed items, at once: the bias list says which items the
//! query wants, and their own sources bring them back by id (of a slow source,
//! from a cache after the first time). The sources' own answers replace these copies
//! when they come; the ranker drops the duplicate.

use crate::core::refs::ItemRef;
use crate::platform::shell::LaunchOutcome;
use crate::search::item::{Evidence, Item, Query};
use crate::search::registry::Sources;
use crate::search::source::{Activation, Answer, Source};
use crate::spotlight::bias::{self, Bias};
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const NAME: &str = "pinned";
/// A cached item is looked up again after this (a file's size or date may
/// have changed, an app may be gone).
const FRESH: Duration = Duration::from_secs(120);

static CACHE: Mutex<Option<HashMap<String, (Item, Instant)>>> = Mutex::new(None);

pub struct Pinned {
    /// The sources that can bring their items back.
    others: Sources,
}

impl Pinned {
    pub fn new(others: Sources) -> Self {
        Pinned { others }
    }

    fn resolve(&self, saved: &ItemRef) -> Option<Item> {
        // The others have theirs at hand, as they are now.
        let kept = !self.others.find(&saved.source)?.quick();
        if let Some((item, at)) = CACHE.lock().unwrap_or_else(|p| p.into_inner()).as_ref().and_then(|c| c.get(&saved.id)).filter(|_| kept) {
            if at.elapsed() < FRESH {
                return Some(item.clone());
            }
        }
        let mut item = self.others.resolve(saved)?;
        item.cached = true;
        item.evidence = Evidence::default(); // not of this search
        if kept {
            CACHE.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).insert(saved.id.clone(), (item.clone(), Instant::now()));
        }
        Some(item)
    }

    /// The item as it's called now: the list has its name from when it was
    /// pinned or nicknamed.
    fn renamed(&self, saved: &ItemRef) -> Option<ItemRef> {
        let item = self.resolve(saved)?;
        Some(ItemRef { source: saved.source.clone(), id: item.id, title: item.title })
    }

    fn found(&self, text: &str) -> Vec<Item> {
        self.found_in(&bias::current(), text)
    }

    fn found_in(&self, bias: &Bias, text: &str) -> Vec<Item> {
        bias.titled(|s| self.renamed(s))
            .wanted(text)
            .iter()
            .filter_map(|s| self.resolve(s))
            .enumerate()
            .map(|(rank, mut it)| {
                it.source_rank = rank;
                it
            })
            .collect()
    }
}

impl Source for Pinned {
    fn name(&self) -> &str {
        NAME
    }

    fn search(&self, query: &Query, _cancel: &AtomicBool) -> Answer {
        Ok(self.found(&query.text))
    }

    fn activate(&self, _item: &Item, _how: Activation) -> LaunchOutcome {
        // Items keep their own source's name, so this is never asked.
        LaunchOutcome::Failed("Pinned items open through their own source.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::fake::{item, Fake};
    use std::sync::Arc;

    fn pinned(source: Fake) -> Pinned {
        Pinned::new(Sources::new([source.source()]))
    }

    fn called(id: &str, title: &str) -> Vec<Item> {
        vec![Item { id: id.into(), ..item("s", title) }]
    }

    /// One that has its items at hand is asked each time, as they may just have
    /// changed. Looking a file up takes longer.
    #[test]
    fn only_a_slow_source_s_items_are_kept() {
        let resolved = |source: Fake, id: &str| pinned(source).resolve(&ItemRef { source: "s".into(), id: id.into(), title: "old".into() }).map(|i| (i.title, i.cached));
        assert_eq!(resolved(Fake::new("s").has(called("pinned-quick", "a")), "pinned-quick"), Some(("a".into(), true)));
        assert_eq!(resolved(Fake::new("s").has(called("pinned-quick", "b")), "pinned-quick"), Some(("b".into(), true)));
        assert_eq!(resolved(Fake::new("s"), "pinned-quick"), None);
        assert_eq!(resolved(Fake::new("s").first(1, None).has(called("pinned-slow", "a")), "pinned-slow"), Some(("a".into(), true)));
        assert_eq!(resolved(Fake::new("s").first(1, None).has(called("pinned-slow", "b")), "pinned-slow"), Some(("a".into(), true)));
    }

    /// The pin and the nickname are for the item, not for its name.
    #[test]
    fn a_renamed_one_is_found_by_its_new_name() {
        let mut bias = Bias::default();
        bias.set_pinned(ItemRef { source: "s".into(), id: "pinned-1".into(), title: "pinned test".into() }, true);
        let renamed = pinned(Fake::new("s").has(called("pinned-1", "ideas")));
        let ids = |query: &str| renamed.found_in(&bias, query).into_iter().map(|i| (i.id, i.title)).collect::<Vec<_>>();
        assert_eq!(ids("ide"), [("pinned-1".to_string(), "ideas".to_string())]);
        assert!(ids("pinned").is_empty());
    }

    /// Its row comes back as soon as its source does.
    #[test]
    fn one_whose_source_is_missing_has_no_row() {
        let back = item("made up", "pinned elsewhere");
        let mut bias = Bias::default();
        bias.set_pinned(ItemRef { source: back.source.to_string(), id: back.id.clone(), title: back.title.clone() }, true);
        let found = |all: Vec<Arc<dyn Source>>| Pinned::new(Sources::new(all)).found_in(&bias, "pinned else");
        assert!(found(vec![Fake::new("files").source()]).is_empty());
        let there = found(vec![Fake::new("made up").finds(&["pinned elsewhere"]).source()]);
        assert_eq!((there.len(), &*there[0].source), (1, "made up")); // its owner's, not "pinned"
        assert!(there[0].cached);
    }
}
