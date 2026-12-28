//! For tests: a source that finds one thing and opens it, and does no more. It's
//! this file and its line in the list (`super::register`); nothing else in Drawer
//! knows of it. If that stops being enough, these tests should fail, and those of
//! what Enter does with it in `spotlight::offers`.

use crate::platform::shell::LaunchOutcome;
use crate::search::engine::{self, Outcome};
use crate::search::fake::{Clock, Fake};
use crate::search::item::{Icon, Item, Query, PLAIN};
use crate::search::rank::Relevance;
use crate::search::registry::Sources;
use crate::search::source::{Activation, Answer, Source};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// What it's found by. Not what anyone else has.
const TYPED: &str = "zqx water the plants";

pub struct OpenOnly {
    name: String,
    outcome: LaunchOutcome,
}

impl Default for OpenOnly {
    fn default() -> Self {
        OpenOnly::called(1, LaunchOutcome::Opened)
    }
}

impl OpenOnly {
    /// Its name is made up while running.
    pub fn called(n: usize, outcome: LaunchOutcome) -> OpenOnly {
        OpenOnly { name: format!("plugin-{n}"), outcome }
    }
}

impl Source for OpenOnly {
    fn name(&self) -> &str {
        &self.name
    }

    fn search(&self, query: &Query, _: &AtomicBool) -> Answer {
        if !TYPED.starts_with(query.text.trim()) || query.text.len() < 3 {
            return Ok(Vec::new());
        }
        let mut it = Item::new(self.name(), PLAIN, "chore/17".into(), TYPED.into(), "In the garden".into(), 0, Arc::new(()));
        it.icon = Some(Icon::Sign("sprout".into()));
        Ok(vec![it])
    }

    fn activate(&self, _: &Item, _: Activation) -> LaunchOutcome {
        self.outcome.clone()
    }
}

/// It, and one that finds files.
pub fn some(outcome: LaunchOutcome) -> Sources {
    Sources::new([Arc::new(OpenOnly::called(7, outcome)) as Arc<dyn Source>, Fake::new("files").finds(&["zqx.txt"]).source()])
}

/// What it's found by, searched for.
pub fn searched(sources: &Sources) -> Outcome {
    let (mut found, clock) = (Outcome::empty(), Clock::default());
    let search = engine::Search::new(sources.clone(), TYPED.into(), 9, Arc::default(), clock.clone());
    clock.follow(search, |_, _, answers| found = engine::merge(TYPED, answers.iter().flatten(), sources, &Relevance, 9, |_| true));
    found
}

mod tests {
    use super::*;
    use crate::core::refs::ItemRef;
    use crate::search::registry::Registry;
    use crate::spotlight::sources::{actions, apps, everything, register, with_pinned};

    #[test]
    fn its_line_in_the_list_is_all_it_needs() {
        // The list as it is, without the user's saved items and files.
        let r = Registry::default();
        register(&r);
        let all = r.open(&crate::settings::Settings::default());
        let names: Vec<&str> = all.all().iter().map(|s| s.name()).collect();
        assert_eq!(names, ["patterns", "texts", "actions", "apps", "everything", "plugin-1"]);
        assert_eq!(with_pinned(all.clone()).all()[0].name(), "pinned");
    }

    #[test]
    fn it_is_an_ordinary_row_drawn_plainly() {
        let out = searched(&some(LaunchOutcome::Opened));
        let row = &out.items[0];
        assert_eq!((out.items.len(), row.title.as_str(), &*row.source), (2, TYPED, "plugin-7"));
        assert!(row.score > out.items[1].score && !row.highlights.is_empty());
        assert!(!row.is_sure()); // Enter waits for the rest
        assert!(![everything::KIND, apps::KIND, actions::KIND].contains(&row.kind)); // `Views` has no more
    }

    /// A pin or a shortcut has a reference, which leads nowhere meanwhile.
    #[test]
    fn without_it_a_reference_is_only_missing() {
        let it = searched(&some(LaunchOutcome::Opened)).items.remove(0).item;
        let to = ItemRef { source: it.source.to_string(), id: it.id.clone(), title: it.title.clone() };
        let without = Sources::new([Fake::new("files").source()]);
        assert!(without.of(&it).is_none() && without.resolve(&to).is_none() && !without.is_lasting(&it));
    }
}
