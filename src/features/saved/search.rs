//! The user's saved items (`crate::saved_texts`), found by name. Picking one
//! has the tray copy it.

use crate::base::messages::LinkMark;
use crate::base::notices::Problem;
use crate::base::refs::SEARCH;
use crate::clipboard::{ask, Do};
use crate::core::commands::{Act, After, Offer};
use crate::core::content::{self, Body};
use crate::core::registry::Registry;
use crate::core::steps;
use crate::core::text::Kept;
use crate::platform::shell::LaunchOutcome;
use crate::saved_texts::{self as texts, Now, SavedId, SavedItem};
use crate::search::item::{Evidence, Icon, Item, Query};
use crate::search::source::{offer, only_open, only_opens, Activation, Answer, Source, Weight};
use crate::spotlight::fuzzy::fuzzy;
use crate::settings::{self, Settings};
use crate::spotlight::links;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Named by the user, to be found: above apps and actions that match as well.
const BOOST: f32 = 30.;
/// Weaker matches are noise.
const MIN_MATCH: f32 = 45.;
/// Of the text, below the name.
const SHOWN: usize = 200;

/// Reads the saved items as they are at that moment.
type Look = fn() -> Result<Now, String>;

pub struct Texts<'a> {
    /// As they were when the search began, or why that isn't known.
    now: Result<Now, String>,
    commands: &'a Registry,
    /// They say whether a text goes to a cloud service.
    cfg: Settings,
    /// For what's copied later than that.
    look: Look,
}

/// What there is to one besides its row.
struct Held {
    /// Which link it is, if it is one. Not the link: it may hold a key, and
    /// nobody but the tray gets to see that.
    link: Option<LinkMark>,
    files: Vec<PathBuf>,
    /// The text steps that can be done, by their action's id, and what each is
    /// called on this.
    steps: Vec<(&'static str, String)>,
}

fn item(t: &SavedItem, cfg: &Settings) -> Item {
    let (what, sign) = match t.whole() {
        None => (t.text.0.chars().take(SHOWN).map(|c| if c.is_whitespace() { ' ' } else { c }).collect(), "copy"),
        Some(e) => (e.content.title(), match e.content.body {
            Body::Image(_) => "file-image",
            Body::Files(_) => "file",
            Body::Text(_) => "file-text",
        }),
    };
    let content = t.content();
    let steps = steps::for_kept().filter_map(|(s, k)| Some((s.meta.id.as_str(), k.label(&content, cfg)?))).collect();
    let held = Held { link: content.link().map(LinkMark::of), files: content.files(), steps };
    let mut it = Item::new(texts::SOURCE, t.id.to_ref(), t.name.clone(), format!("Copy {what}"), 0, Arc::new(held));
    it.boost = BOOST;
    // What it looks like, until a nickname says otherwise.
    it.icon = Some(match t.whole().map(|e| e.content.icon()) {
        Some(content::Icon::Picture(f) | content::Icon::OfFile(f)) => Icon::Shell(f.to_string_lossy().into_owned()),
        _ => Icon::Own(sign.into()),
    });
    it
}

impl<'a> Texts<'a> {
    /// With them as they are now. Reads files.
    pub fn read(commands: &'a Registry) -> Self {
        Texts::new(texts::now(), commands)
    }

    pub fn new(now: Result<Now, String>, commands: &'a Registry) -> Self {
        Texts { now, commands, cfg: settings::get(), look: texts::now }
    }

    fn find(&self, query: &str) -> Vec<Item> {
        let mut found: Vec<(f32, Item)> = self
            .now
            .iter()
            .flat_map(|now| &now.items)
            .filter(|t| t.is_set())
            .filter_map(|t| {
                let m = fuzzy(query, &t.name).filter(|m| m.score >= MIN_MATCH)?;
                let mut it = item(t, &self.cfg);
                it.evidence = Evidence::marked(m.ranges);
                Some((m.score, it))
            })
            .collect();
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (rank, (_, it)) in found.iter_mut().enumerate() {
            it.source_rank = rank;
        }
        found.into_iter().map(|(_, it)| it).collect()
    }
}

impl Source for Texts<'_> {
    fn name(&self) -> &str {
        texts::SOURCE
    }

    fn search(&self, query: &Query, _cancel: &AtomicBool) -> Answer {
        self.now.as_ref().map(|_| self.find(&query.text)).map_err(|e| e.as_str().into())
    }

    fn provisional(&self, query: &Query) -> Option<Vec<Item>> {
        Some(self.find(&query.text))
    }

    fn weight(&self) -> Weight {
        Weight::Launch
    }

    fn activate(&self, item: &Item, how: Activation) -> LaunchOutcome {
        if let Err(e) = only_opens(how) {
            return LaunchOutcome::Failed(e);
        }
        let Some(id) = SavedId::of_ref(&item.id) else { return LaunchOutcome::Failed("not a saved item".into()) };
        ask(Do::CopySaved, id.as_str()).into()
    }

    /// The tray looks it up again, and keeps it out of the History.
    fn offers(&self, item: &Item, _query: &str) -> Option<Vec<Offer>> {
        let Some(id) = SavedId::of_ref(&item.id) else { return Some(Vec::new()) };
        let url = item.data::<Held>().and_then(|h| h.link).and_then(|link| {
            let (id, look) = (id.clone(), self.look);
            links::copying(self.commands, move || {
                let (what, which) = copying(&id, link, look())?;
                ask(what, &which)
            })
        });
        let steps: Vec<Offer> = item.data::<Held>().map_or(Vec::new(), |h| {
            let offered = steps::for_kept().filter_map(|(s, k)| {
                let (step, label) = h.steps.iter().find(|(step, _)| *step == s.meta.id)?.clone();
                let (id, look, shown) = (id.clone(), self.look, label.clone());
                let work = move || {
                    same_step(look()?.get(&id), k, &shown, &settings::get())?;
                    ask(Do::StepSaved(step.into()), id.as_str())?;
                    Ok(After::Hide)
                };
                Some(Offer { label: Some(label), ..offer(self.commands, &steps::command_id(SEARCH, k), Act::Work(Arc::new(work)))? })
            });
            offered.collect()
        });
        let open = Act::Work(Arc::new(move || {
            ask(Do::CopySaved, id.as_str())?;
            Ok(After::Opened)
        }));
        Some(only_open(self.commands, open).into_iter().chain(url).chain(steps).collect())
    }

    fn files(&self, item: &Item) -> Vec<PathBuf> {
        item.data::<Held>().map_or(Vec::new(), |h| h.files.clone())
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        self.now.as_ref().ok()?.of_ref(id).map(|t| item(t, &self.cfg))
    }

    /// A list that can't be read isn't one without it.
    fn missing(&self, _id: &str) -> Option<Problem> {
        self.now.as_ref().err().map(|e| e.as_str().into())
    }
}

/// Whether the item is still what the step was offered on: it may hold something
/// else by now, or go to a cloud service, which the user wasn't told.
fn same_step(now: Option<&SavedItem>, step: &Kept, shown: &str, cfg: &Settings) -> Result<(), String> {
    let item = now.ok_or("That saved item is gone.")?;
    if step.label(&item.content(), cfg).as_deref() != Some(shown) {
        return Err(format!("{} has changed. Search again.", item.name));
    }
    Ok(())
}

/// What to ask the tray for, to copy the link that was offered: the row may be
/// minutes old. The tray looks again when it's its turn, and keeps it out of the
/// History.
fn copying(id: &SavedId, link: LinkMark, now: Result<Now, String>) -> Result<(Do, String), String> {
    texts::same_link(now?.get(id).ok_or("That saved item is gone.")?, link)?;
    Ok((Do::CopySavedLink(link), id.as_str().into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved_texts::tests::now_with;
    use crate::search::engine;
    use crate::search::fake::{self, Fake};
    use crate::search::rank::Relevance;
    use crate::search::registry::Sources;
    use crate::search::source::{COPY_URL, OPEN};

    #[test]
    fn a_name_typed_brings_its_text_first() {
        let commands = Registry::default();
        let texts = Texts::new(Ok(now_with(&[("work mail", "me@example.com"), ("notes", "https://example.com/?key=1"), ("notes old", "")])), &commands);
        let file = Item::new("everything", r"C:\notes".into(), "notes".into(), String::new(), 0, Arc::new(()));
        let mut app = Item::new("apps", "Notes".into(), "Notes".into(), String::new(), 0, Arc::new(()));
        app.boost = 15.;
        let sources = Sources::new([texts::SOURCE, "apps"].map(|name| Fake::new(name).weight(Weight::Launch).source()));
        let out = engine::merge("notes", &[Ok(vec![file, app]), Ok(texts.find("notes"))], &sources, &Relevance, 9, |_| true);
        assert_eq!((out.items.len(), out.items[0].id.as_str()), (3, "saved:2-1")); // the empty one isn't offered
        assert!(engine::sure(&out.items));
        assert!(texts.find("").is_empty() && texts.find("example").is_empty());
        assert_eq!(texts.resolve("saved:1-1").map(|i| i.title), Some("work mail".into()));
        assert!(texts.resolve("saved:9-1").is_none() && texts.resolve("text:notes").is_none());
    }

    #[test]
    fn a_link_has_its_address_to_copy_and_the_row_does_not_hold_it() {
        let r = fake::commands();
        let texts = Texts::new(Ok(now_with(&[("note", "x"), ("site", "https://a.b/?key=1")])), &r);
        let ids = |id: &str| texts.offers(&texts.resolve(id).unwrap(), "").unwrap().iter().map(|o| o.meta.id.clone()).collect::<Vec<_>>();
        assert_eq!((ids("saved:1-1"), ids("saved:2-1")), (vec![OPEN.to_string()], vec![OPEN.to_string(), COPY_URL.to_string()]));
        let site = texts.resolve("saved:2-1").unwrap();
        assert_eq!(site.data::<Held>().unwrap().link, Some(LinkMark::of("https://a.b/?key=1")));
        assert!(texts.files(&site).is_empty() && texts.preview(&site).is_none());
        assert_eq!(site.icon, Some(Icon::Own("copy".into())));
        // What isn't a saved item is offered nothing.
        assert!(texts.offers(&fake::item(texts::SOURCE, "x"), "").unwrap().is_empty());
    }

    /// The row may be minutes old: Settings changed what's saved meanwhile.
    #[test]
    fn a_saved_link_is_looked_up_again_when_it_is_copied() {
        let (id, link) = (SavedId::parse("1-1").unwrap(), LinkMark::of("https://a.b/?key=1"));
        let copying = |now| copying(&id, link, now);
        let holds = |text| Ok(now_with(&[("Key", text)]));
        assert_eq!(copying(holds("https://a.b/?key=1")), Ok((Do::CopySavedLink(link), "1-1".into())));
        assert_eq!(copying(holds("hunter2")), Err("Key has changed. Search again.".into()));
        assert_eq!(copying(holds("https://a.b/?key=2")), Err("Key has changed. Search again.".into()));
        assert!(copying(Ok(Now::default())).is_err());
        assert_eq!(copying(Err("unreadable".into())), Err("unreadable".into()));
    }

    /// The offer is the one that looks, and asks the tray for nothing then.
    #[test]
    fn a_link_that_changed_is_not_copied() {
        let r = fake::commands();
        let mut texts = Texts::new(Ok(now_with(&[("Key", "https://a.b/?key=1")])), &r);
        texts.look = || Ok(now_with(&[("Key", "hunter2")]));
        let offers = texts.offers(&texts.resolve("saved:1-1").unwrap(), "").unwrap();
        let Act::Work(copy) = &offers.iter().find(|o| o.meta.id == COPY_URL).unwrap().act else { panic!() };
        assert_eq!(copy().unwrap_err().text, "Key has changed. Search again.");
    }

    /// It's cleaned up as it was offered, or not at all.
    #[test]
    fn a_text_is_not_sent_to_the_cloud_unless_the_offer_said_so() {
        use crate::settings::{Engine, Secret};
        let (_, clean) = steps::for_kept().next().unwrap();
        let (local, cloud) = (Settings::default(), Settings { engine: Engine::Cloud, gemini_key: Secret("k".into()), ..Settings::default() });
        let now = now_with(&[("Key", "um one"), ("site", "https://a.b")]);
        let (text, link) = (now.items.first(), now.items.get(1));
        assert_eq!(same_step(text, clean, "Copy cleaned text", &local), Ok(()));
        assert_eq!(same_step(text, clean, "Copy cleaned text, with a cloud service", &cloud), Ok(()));
        let changed = Err("Key has changed. Search again.".to_string());
        assert_eq!(same_step(text, clean, "Copy cleaned text", &cloud), changed);
        assert!(same_step(link, clean, "Copy cleaned text", &local).is_err()); // it's a link by now
        assert_eq!(same_step(None, clean, "Copy cleaned text", &local), Err("That saved item is gone.".into()));
    }

    /// Not the same as having none.
    #[test]
    fn a_list_that_cannot_be_read_is_an_error() {
        let commands = Registry::default();
        let texts = Texts::new(Err("unreadable".into()), &commands);
        let found = texts.search(&Query { text: "notes".into(), candidates: 9 }, &AtomicBool::new(false));
        assert_eq!(found.err().map(|e| e.text).as_deref(), Some("unreadable"));
        assert!(texts.resolve("saved:1-1").is_none());
        // Nor is what a shortcut opens gone.
        assert_eq!(texts.missing("saved:1-1").map(|p| p.text).as_deref(), Some("unreadable"));
        assert!(Texts::new(Ok(Now::default()), &commands).missing("saved:1-1").is_none());
    }
}
