//! The user's saved items (`crate::saved_texts`), found by name. Picking one
//! has the tray copy it.

use crate::platform::shell::LaunchOutcome;
use super::actions::{only_open, only_opens, ActionHit, KIND};
use crate::clipboard::{ask, Do};
use crate::core::commands::{Act, After, Offer};
use crate::core::registry::Registry;
use crate::core::content::{Body, Icon};
use crate::saved_texts::{self as texts, SavedText};
use crate::spotlight::fuzzy::fuzzy;
use crate::spotlight::item::{Item, Query};
use crate::spotlight::source::{Activation, Source};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Named by the user, to be found: above apps and actions that match as well.
const BOOST: f32 = 30.;
/// Weaker matches are noise.
const MIN_MATCH: f32 = 45.;
/// Of the text, below the name.
const SHOWN: usize = 200;

pub struct Texts<'a>(pub Vec<SavedText>, pub &'a Registry);

fn item(t: &SavedText) -> Item {
    let (what, icon) = match t.whole() {
        None => (t.text.0.chars().take(SHOWN).map(|c| if c.is_whitespace() { ' ' } else { c }).collect(), "copy"),
        Some(e) => (e.content.title(), match e.content.body {
            Body::Image(_) => "file-image",
            Body::Files(_) => "file",
            Body::Text(_) => "file-text",
        }),
    };
    // For Copy URL: whether it has one is asked for each row, and at each key.
    let link = t.content().link().map(String::from);
    let mut it = Item::new(texts::SOURCE, KIND, texts::item_id(&t.name), t.name.clone(), format!("Copy {what}"), 0, Arc::new(ActionHit { icon: icon.into(), text: link }));
    it.boost = BOOST;
    // What it looks like, until a nickname says otherwise.
    it.nick_icon = t.whole().and_then(|e| match e.content.icon() {
        Icon::Picture(f) | Icon::OfFile(f) => Some(f.to_string_lossy().into_owned()),
        Icon::Swatch(_) | Icon::Sign(_) => None,
    });
    it
}

impl Texts<'_> {
    fn find(&self, query: &str) -> Vec<Item> {
        let mut found: Vec<(f32, Item)> = self
            .0
            .iter()
            .filter(|t| t.is_set())
            .filter_map(|t| {
                let m = fuzzy(query, &t.name).filter(|m| m.score >= MIN_MATCH)?;
                let mut it = item(t);
                it.highlights = m.ranges;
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
    fn name(&self) -> &'static str {
        texts::SOURCE
    }

    fn search(&self, query: &Query, _cancel: &AtomicBool) -> Result<Vec<Item>, String> {
        Ok(self.find(&query.text))
    }

    fn provisional(&self, query: &Query) -> Option<Vec<Item>> {
        Some(self.find(&query.text))
    }

    fn activate(&self, item: &Item, how: Activation) -> LaunchOutcome {
        if let Err(e) = only_opens(how) {
            return LaunchOutcome::Failed(e);
        }
        let Some(name) = texts::name_of(&item.id) else { return LaunchOutcome::Failed("not a saved item".into()) };
        ask(Do::CopySaved, name).into()
    }

    /// The tray looks it up again, and keeps it out of the clipboard history.
    fn offers(&self, item: &Item, _query: &str) -> Vec<Offer> {
        let Some(name) = texts::name_of(&item.id).map(String::from) else { return Vec::new() };
        only_open(self.1, Act::Work(Arc::new(move || {
            ask(Do::CopySaved, &name)?;
            Ok(After::Opened)
        })))
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        texts::find(&self.0, texts::name_of(id)?).map(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spotlight::engine;
    use crate::spotlight::rank::Relevance;
    use gpui_kit::AssetSource as _;

    #[test]
    fn a_name_typed_brings_its_text_first() {
        let t = SavedText::plain;
        let commands = Registry::default();
        let texts = Texts(vec![t("work mail", "me@example.com"), t("notes", "https://example.com/?key=1"), t("notes old", "")], &commands);
        let file = Item::new("everything", "file", r"C:\notes".into(), "notes".into(), String::new(), 0, Arc::new(()));
        let mut app = Item::new("apps", "app", "Notes".into(), "Notes".into(), String::new(), 0, Arc::new(()));
        app.boost = 15.;
        let out = engine::merge("notes", &[Ok(vec![file, app]), Ok(texts.find("notes"))], &Relevance, 9);
        assert_eq!((out.items.len(), out.items[0].id.as_str()), (3, "text:notes")); // the empty one isn't offered
        assert!(engine::sure("notes", &out.items));
        assert!(texts.find("").is_empty() && texts.find("example").is_empty());
        assert_eq!(texts.resolve("text:Work mail").map(|i| i.title), Some("work mail".into()));
        assert!(texts.resolve("text:gone").is_none());
        for icon in ["copy", "file-image", "file", "file-text"] {
            assert!(crate::icons::Assets.load(&format!("icons/{icon}.svg")).unwrap().is_some());
        }
    }
}
