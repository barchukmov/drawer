//! Pinned and nicknamed items, at once: the bias list says which items the
//! query wants, and their own sources bring them back by id (from a cache
//! after the first time). The sources' own answers replace these copies
//! when they come; the ranker drops the duplicate.

use crate::core::refs::ItemRef;
use crate::platform::shell::LaunchOutcome;
use crate::spotlight::bias;
use crate::spotlight::item::{Item, Query};
use crate::spotlight::source::{Activation, Source};
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NAME: &str = "pinned";
/// A cached item is looked up again after this (a file's size or date may
/// have changed, an app may be gone).
const FRESH: Duration = Duration::from_secs(120);

static CACHE: Mutex<Option<HashMap<String, (Item, Instant)>>> = Mutex::new(None);

pub struct Pinned {
    /// The sources that can bring their items back.
    others: Vec<Arc<dyn Source>>,
}

impl Pinned {
    pub fn new(others: Vec<Arc<dyn Source>>) -> Self {
        Pinned { others }
    }

    fn resolve(&self, saved: &ItemRef) -> Option<Item> {
        // Saved items are at hand, and Settings may just have changed one.
        let kept = saved.source != crate::saved_texts::SOURCE;
        if let Some((item, at)) = CACHE.lock().unwrap_or_else(|p| p.into_inner()).as_ref().and_then(|c| c.get(&saved.id)).filter(|_| kept) {
            if at.elapsed() < FRESH {
                return Some(item.clone());
            }
        }
        let src = self.others.iter().find(|s| s.name() == saved.source)?;
        let mut item = src.resolve(&saved.id)?;
        item.cached = true;
        item.highlights.clear();
        CACHE.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).insert(saved.id.clone(), (item.clone(), Instant::now()));
        Some(item)
    }

    fn found(&self, text: &str) -> Vec<Item> {
        bias::current()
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
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, query: &Query, _cancel: &AtomicBool) -> Result<Vec<Item>, String> {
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
    use crate::saved_texts::{item, SavedText};
    use crate::spotlight::links;
    use crate::spotlight::sources::texts::Texts;

    #[test]
    fn a_saved_item_is_as_it_is_now() {
        let r: &'static Registry = Box::leak(Box::default());
        let found = |text: &str| Pinned::new(vec![Arc::new(Texts(vec![SavedText::plain("pinned test", text)], r))]).resolve(&item("pinned test")).unwrap();
        assert!(links::of(&found("https://a.b")).is_some());
        let now = found("hunter2");
        assert!(now.cached && links::of(&now).is_none());
    }
}
