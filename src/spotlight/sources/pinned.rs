//! Pinned and nicknamed items, at once: the bias list says which items the
//! query wants, and their own sources bring them back by id (from a cache
//! after the first time). The sources' own answers replace these copies
//! when they come; the ranker drops the duplicate.

use crate::base::refs::SAVED;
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
        // Saved items are at hand, and Settings may just have changed one.
        let kept = saved.source != SAVED;
        if let Some((item, at)) = CACHE.lock().unwrap_or_else(|p| p.into_inner()).as_ref().and_then(|c| c.get(&saved.id)).filter(|_| kept) {
            if at.elapsed() < FRESH {
                return Some(item.clone());
            }
        }
        let mut item = self.others.resolve(saved)?;
        item.cached = true;
        item.evidence = Evidence::default(); // not of this search
        CACHE.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).insert(saved.id.clone(), (item.clone(), Instant::now()));
        Some(item)
    }

    /// A saved item as it's called now: the list has its name from when it was
    /// pinned or nicknamed.
    fn renamed(&self, saved: &ItemRef) -> Option<ItemRef> {
        let item = self.resolve(saved).filter(|_| saved.source == SAVED)?;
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
    use crate::core::registry::Registry;
    use crate::saved_texts::tests::now_with;
    use crate::search::fake::{item, Fake};
    use crate::spotlight::links;
    use crate::spotlight::sources::texts::Texts;
    use std::sync::Arc;

    fn pinned(name: &str, text: &str) -> Pinned {
        let r: &'static Registry = Box::leak(Box::default());
        Pinned::new(Sources::new([Arc::new(Texts::new(Ok(now_with(&[(name, text)])), r)) as Arc<dyn Source>]))
    }

    #[test]
    fn a_saved_item_is_as_it_is_now() {
        let item = &now_with(&[("pinned test", "")]).items[0].item_ref();
        let found = |text: &str| pinned("pinned test", text).resolve(item).unwrap();
        assert!(links::of(&found("https://a.b")).is_some());
        let now = found("hunter2");
        assert!(now.cached && links::of(&now).is_none());
    }

    /// The pin and the nickname are for the item, not for its name.
    #[test]
    fn a_renamed_one_is_found_by_its_new_name() {
        let item = now_with(&[("pinned test", "x")]).items[0].item_ref();
        let mut bias = Bias::default();
        bias.set_pinned(item.clone(), true);
        let ids = |p: &Pinned, query: &str| p.found_in(&bias, query).into_iter().map(|i| (i.id, i.title)).collect::<Vec<_>>();
        let renamed = pinned("ideas", "x");
        assert_eq!(ids(&renamed, "ide"), [(item.id.clone(), "ideas".to_string())]);
        assert!(ids(&renamed, "pinned").is_empty());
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
