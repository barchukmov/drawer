//! The commands for the window in front (`crate::actions`, and any other that's
//! registered), found by title or keyword. Picking one hands it to the tray,
//! which runs it on the window the bar was opened over.

use crate::platform::shell::LaunchOutcome;
use crate::actions;
use crate::base::messages::Mode;
use crate::core::commands::{Act, After, Command, Does, How, Offer};
use crate::core::registry::Registry;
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

/// What Enter does, among the search bar's commands (`spotlight::keys`).
pub const OPEN: &str = "search:open";

/// What the view needs, and what else there is to one of these.
pub struct ActionHit {
    /// A Lucide icon, which may not be bundled (`icons::bundled`).
    pub icon: String,
    /// What a command for texts was found by, tidied; of a saved item, the link
    /// if it is one, which may hold a key.
    pub text: Option<String>,
}

/// The offer of an item that Enter does something with, and that's all.
pub fn only_open(commands: &Registry, act: Act) -> Vec<Offer> {
    commands.find(OPEN).map(|c| Offer { meta: c.meta, label: None, act }).into_iter().collect()
}

/// The same for `Source::activate`: these are in no folder, and no program to
/// open as administrator. Else Ctrl+Enter would run them like Enter.
pub fn only_opens(how: Activation) -> Result<(), String> {
    let what = match how {
        Activation::Open => return Ok(()),
        Activation::Reveal => "Show in folder",
        Activation::Admin => "Open as administrator",
    };
    Err(format!("\"{what}\" can't be done here."))
}

/// The mode of the search window that a command shows: no need to ask the tray.
pub fn mode_of(id: &str) -> Option<Mode> {
    match id {
        "action:clipboard" => Some(Mode::Clipboard),
        "action:dictations" => Some(Mode::Dictation),
        "action:convert" => Some(Mode::Convert),
        _ => None,
    }
}

/// What the bar does once the tray took one. "The tray took it" isn't "it
/// opened": of a launch, a UAC prompt may not even be up yet.
fn after(how: How) -> After {
    if how == How::Launch { After::Hide } else { After::Opened }
}

pub struct Actions<'a>(pub &'a Registry);

fn item(c: &Command) -> Item {
    let m = &c.meta;
    Item::new(actions::SOURCE, KIND, m.id.clone(), m.title.clone(), m.subtitle.clone(), 0, Arc::new(ActionHit { icon: m.icon.clone(), text: None }))
}

impl Source for Actions<'_> {
    fn name(&self) -> &'static str {
        actions::SOURCE
    }

    fn search(&self, query: &Query, _cancel: &AtomicBool) -> Result<Vec<Item>, String> {
        Ok(find(self.0, &query.text))
    }

    fn provisional(&self, query: &Query) -> Option<Vec<Item>> {
        Some(find(self.0, &query.text)) // a dozen titles: instant
    }

    fn activate(&self, item: &Item, how: Activation) -> LaunchOutcome {
        if let Err(e) = only_opens(how) {
            return LaunchOutcome::Failed(e);
        }
        let Some(a) = self.0.find(&item.id).and_then(|c| c.global()) else { return LaunchOutcome::Failed("not an action".into()) };
        // Opened: the tray took it. For a launch that's not enough to count
        // the pick, so the bar asks for those itself, with the search.
        actions::ask_tray(&a.meta, None).into()
    }

    fn offers(&self, item: &Item, query: &str) -> Vec<Offer> {
        let Some(a) = self.0.find(&item.id).and_then(|c| c.global()) else { return Vec::new() };
        if let Some(mode) = mode_of(&item.id) {
            return only_open(self.0, Act::Switch(mode));
        }
        // Of a launch only the tray hears whether it opened, so it counts it,
        // for this search.
        let after = after(a.how);
        let query = (after == After::Hide).then(|| query.to_string());
        only_open(self.0, Act::Work(Arc::new(move || {
            actions::ask_tray(&a.meta, query.as_deref())?;
            Ok(after)
        })))
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        let mut it = item(&self.0.find(id).filter(|c| c.global().is_some())?);
        it.boost = BOOST;
        Some(it)
    }
}

/// The actions the query matches, best first.
fn find(commands: &Registry, text: &str) -> Vec<Item> {
    let q = text.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(f32, Item)> = Vec::new();
    for c in commands.all().iter().filter(|c| matches!(c.does, Does::Global { in_bar: true, .. })) {
        let by_title = fuzzy(q, &c.meta.title).filter(|m| m.score >= MIN_MATCH);
        let by_keyword = fuzzy(q, &c.meta.keywords).map(|m| m.score).filter(|&s| s >= MIN_MATCH);
        let (score, highlights, boost) = match (by_title, by_keyword) {
            (Some(m), _) => (m.score, m.ranges, BOOST),
            // Only a keyword matched: the ranker sees no title match, so the
            // boost carries part of it, as for an app found by its exe name.
            (None, Some(s)) => (s * 0.7, Vec::new(), BOOST + s * 0.4 + app_priority(s)),
            (None, None) => continue,
        };
        let mut it = item(c);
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
pub mod tests {
    use super::*;
    use crate::core::commands::Meta;
    use crate::core::refs::Place;
    use crate::spotlight::rank::{Ranker, Relevance};

    /// The actions, and Enter.
    pub fn commands() -> Registry {
        let r = Registry::default();
        actions::register(&r);
        let open = Meta { id: OPEN.into(), title: "Open".into(), subtitle: String::new(), keywords: String::new(), icon: String::new(), default_key: None, place: Place::Search };
        r.register(Command { meta: Arc::new(open), late: false, does: Does::Offered }).unwrap();
        r
    }

    fn titles(q: &str) -> Vec<String> {
        find(&commands(), q).into_iter().map(|i| i.title).collect()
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
        let r = commands();
        assert!(Actions(&r).resolve("action:search-bar").is_some()); // still bindable
        assert!(Actions(&r).resolve(OPEN).is_none() && Actions(&r).resolve("action:gone").is_none());
    }

    #[test]
    fn a_command_registered_later_is_found_too() {
        let r = commands();
        let mut late = r.find("action:zed").unwrap();
        late.meta = Arc::new(Meta { id: "action:late".into(), title: "Water the plants".into(), icon: "no-such-icon".into(), ..(*late.meta).clone() });
        assert!(find(&r, "water").is_empty() && Actions(&r).resolve("action:late").is_none());
        r.register(late).unwrap();
        assert_eq!(find(&r, "water")[0].id, "action:late");
        assert_eq!(Actions(&r).resolve("action:late").unwrap().data::<ActionHit>().unwrap().icon, "no-such-icon");
    }

    #[test]
    fn the_tray_counts_the_launches_it_does() {
        let r = commands();
        let of = |id: &str| after(r.find(&format!("action:{id}")).unwrap().global().unwrap().how);
        assert_eq!(["terminal", "7zip", "zed", "zoom-room"].map(of), [After::Hide; 4]);
        assert_eq!(["layout-swap", "ocr", "dictate", "settings"].map(of), [After::Opened; 4]);
    }

    /// What there is to do with one is what Enter does; the other keys say so.
    #[test]
    fn only_enter_runs_one() {
        let r = commands();
        let source = Actions(&r);
        for (id, mode) in [("action:zed", None), ("action:ocr", None), ("action:clipboard", Some(Mode::Clipboard)), ("action:dictations", Some(Mode::Dictation)), ("action:convert", Some(Mode::Convert))] {
            let it = source.resolve(id).unwrap();
            let offers = source.offers(&it, "q");
            assert_eq!(offers.iter().map(|o| o.meta.id.as_str()).collect::<Vec<_>>(), [OPEN], "{id}");
            match &offers[0].act {
                Act::Switch(m) => assert_eq!(Some(*m), mode, "{id}"),
                Act::Work(_) => assert_eq!(mode, None, "{id}"),
                Act::Host => panic!("{id}"),
            }
            for (how, what) in [(Activation::Reveal, "Show in folder"), (Activation::Admin, "Open as administrator")] {
                assert_eq!(source.activate(&it, how), LaunchOutcome::Failed(format!("\"{what}\" can't be done here.")));
            }
        }
        // Gone since it was found.
        let gone = Item::new(actions::SOURCE, KIND, "action:gone".into(), "X".into(), String::new(), 0, Arc::new(()));
        assert!(source.offers(&gone, "q").is_empty());
    }

    #[test]
    fn ranks_like_an_app_against_files() {
        let mut items = find(&commands(), "terminal");
        let mut file = Item::new("everything", "file", r"C:\Users\me\terminal-notes.txt".into(), "terminal-notes.txt".into(), String::new(), 0, Arc::new(()));
        file.boost = 2.;
        items.push(file);
        Relevance.rank("terminal", &mut items);
        assert_eq!(items[0].title, "Open Terminal here");
    }
}
