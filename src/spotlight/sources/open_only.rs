//! For tests: a source that finds one thing and opens it, and does no more. It's
//! this file and its line in the list (`super::register`); nothing else in Drawer
//! knows of it. If that stops being enough, these tests should fail.

use crate::platform::shell::LaunchOutcome;
use crate::search::item::{Icon, Item, Query, PLAIN};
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
    fn called(n: usize, outcome: LaunchOutcome) -> OpenOnly {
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

mod tests {
    use super::*;
    use crate::core::commands::{Act, After};
    use crate::core::refs::{ItemRef, Place};
    use crate::search::engine::{self, Outcome};
    use crate::search::fake::{Clock, Fake};
    use crate::search::rank::Relevance;
    use crate::search::registry::{Registry, Sources};
    use crate::search::source::OPEN;
    use crate::spotlight::keys::tests::{commands, keys_agree};
    use crate::spotlight::offers::{self, Target};
    use crate::spotlight::links;
    use crate::spotlight::sources::{actions, apps, everything, register, with_pinned};

    /// The list as it is, without the user's saved items and files.
    fn registered() -> Sources {
        let r = Registry::default();
        register(&r);
        r.open(&crate::settings::Settings::default())
    }

    fn searched(sources: Sources) -> Outcome {
        let mut found = Outcome::empty();
        let clock = Clock::default();
        let search = engine::Search::new(sources.clone(), TYPED.into(), 9, Arc::default(), clock.clone());
        clock.follow(search, |_, _, answers| found = engine::merge(TYPED, answers.iter().flatten(), &sources, &Relevance, 9, |_| true));
        found
    }

    /// It, and one that finds files.
    fn some(outcome: LaunchOutcome) -> Sources {
        Sources::new([Arc::new(OpenOnly::called(7, outcome)) as Arc<dyn Source>, Fake::new("files").finds(&["zqx.txt"]).source()])
    }

    #[test]
    fn its_line_in_the_list_is_all_it_needs() {
        let all = registered();
        let names: Vec<&str> = all.all().iter().map(|s| s.name()).collect();
        assert_eq!(names, ["patterns", "texts", "actions", "apps", "everything", "plugin-1"]);
        assert_eq!(with_pinned(all.clone()).all()[0].name(), "pinned");
        assert!(all.find("plugin-1").is_some());
    }

    #[test]
    fn it_is_an_ordinary_row_drawn_plainly() {
        let out = searched(some(LaunchOutcome::Opened));
        let row = &out.items[0];
        assert_eq!((out.items.len(), row.title.as_str(), &*row.source), (2, TYPED, "plugin-7"));
        assert!(row.score > out.items[1].score && row.highlights == [0..3, 4..9, 10..13, 14..20]);
        assert!(!row.is_sure()); // Enter waits for the rest
        assert!(![everything::KIND, apps::KIND, actions::KIND].contains(&row.kind)); // `Views` has no more
    }

    /// As the bar gets them, for Enter and the menu alike.
    #[test]
    fn enter_asks_its_owner_and_the_outcome_is_heard() {
        let commands = commands();
        for (outcome, then) in [
            (LaunchOutcome::Opened, Ok(After::Opened)),
            (LaunchOutcome::Declined, Ok(After::Stay)),
            (LaunchOutcome::Failed("no water".into()), Err("no water".into())),
        ] {
            let sources = some(outcome);
            let row = searched(sources.clone()).items.remove(0);
            let offers = offers::offers(&commands, &sources, &Target::new(row.item, Arc::default()), TYPED);
            keys_agree(&commands, Place::Search, &offers);
            let Act::Work(open) = &offers.iter().find(|o| o.meta.id == OPEN).unwrap().act else { panic!() };
            assert_eq!(open(), then);
        }
    }

    #[test]
    fn nothing_more_is_made_up_for_it() {
        let (commands, sources) = (commands(), some(LaunchOutcome::Opened));
        let it = searched(sources.clone()).items.remove(0).item;
        assert!(!sources.is_lasting(&it)); // so no shortcut, and not in the picker
        assert!(sources.files(&it).is_empty() && sources.preview(&it).is_none() && links::of(&it).is_none());
        let offers = offers::offers(&commands, &sources, &Target::new(it, Arc::default()), "");
        let ids: Vec<_> = offers.iter().map(|o| o.meta.id.as_str()).collect();
        assert!(ids.contains(&OPEN));
        for id in ["search:reveal", "search:admin", "search:convert", "search:copy-url", "search:favorite-folder"] {
            assert!(!ids.contains(&id), "{id}");
        }
    }

    /// What's pinned or bound keeps pointing at it, and leads nowhere meanwhile.
    #[test]
    fn without_it_what_points_at_it_is_only_missing() {
        let sources = some(LaunchOutcome::Opened);
        let it = searched(sources.clone()).items.remove(0).item;
        let to = ItemRef { source: it.source.to_string(), id: it.id.clone(), title: it.title.clone() };
        let mut bias = crate::spotlight::bias::Bias::default();
        bias.set_pinned(to.clone(), true);
        let without = Sources::new([Fake::new("files").source()]);
        assert!(without.of(&it).is_none() && without.resolve(&to).is_none() && !without.is_lasting(&it));
        assert!(without.offers(&commands(), &it, "").is_empty());
        assert_eq!(bias.titled(|item| without.resolve(item).map(|_| unreachable!())).again().pinned, [to]);
    }
}
