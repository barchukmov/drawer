//! Which sources there are.
//!
//! A [`Registry`] is the list they're registered in, once, by how to make one.
//! They're made anew for every search ([`Registry::open`]), with the settings and
//! the user's lists as they are then: the [`Sources`] of that search.
//!
//! A source that isn't registered is no error. What's pinned, nicknamed or given
//! a shortcut keeps its name and shows as missing.

use super::item::Item;
use super::source::{Activation, Preview, Source, Weight};
use crate::base::notices::Problem;
use crate::core::commands::{after_launch, Act, Offer};
use crate::core::refs::ItemRef;
use crate::core::registry::Registry as Commands;
use crate::platform::shell::LaunchOutcome;
use crate::base::refs::SAVED;
use crate::optional::Feature;
use crate::settings::Settings;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

type Make = Arc<dyn Fn(&Settings) -> Arc<dyn Source> + Send + Sync>;

/// The list may grow while Drawer runs. The next search has the new one.
#[derive(Default)]
pub struct Registry {
    makes: RwLock<Vec<Make>>,
    /// By the names of their sources (see [`Registry::before_shortcuts`]).
    ahead: RwLock<Vec<(&'static str, fn())>>,
    /// See [`Registry::before_search`].
    before: RwLock<Vec<fn()>>,
}

impl Registry {
    /// `make` runs on a worker thread, at every search: it may read a file the
    /// user could have changed, but nothing slow.
    pub fn register(&self, make: impl Fn(&Settings) -> Arc<dyn Source> + Send + Sync + 'static) {
        self.makes.write().unwrap_or_else(|p| p.into_inner()).push(Arc::new(make));
    }

    /// For a source that needs long to find an item the first time: `read` begins
    /// that ahead, on a thread of its own, in the tray, once a shortcut opens one.
    /// Called again whenever the shortcuts change.
    pub fn before_shortcuts(&self, name: &'static str, read: fn()) {
        self.ahead.write().unwrap_or_else(|p| p.into_inner()).push((name, read));
    }

    /// The shortcuts open these now. Instant: it makes no source.
    pub fn prepare_shortcuts<'a>(&self, items: impl Iterator<Item = &'a ItemRef> + Clone) {
        for (name, read) in self.ahead.read().unwrap_or_else(|p| p.into_inner()).iter() {
            if items.clone().any(|i| i.source == *name) {
                read();
            }
        }
    }

    /// For a source that needs long to answer the first time: `read` begins that
    /// ahead, on a thread of its own, as the process with the search in it starts.
    pub fn before_search(&self, read: fn()) {
        self.before.write().unwrap_or_else(|p| p.into_inner()).push(read);
    }

    /// There will be searches in this process. Instant: it makes no source.
    pub fn prepare_search(&self) {
        for read in self.before.read().unwrap_or_else(|p| p.into_inner()).iter() {
            read();
        }
    }

    /// The sources for these settings. For a worker thread.
    pub fn open(&self, settings: &Settings) -> Sources {
        let makes = self.makes.read().unwrap_or_else(|p| p.into_inner()).clone(); // one may register another
        Sources::new(makes.iter().map(|make| make(settings)).filter(|s| s.name() != SAVED || settings.is_on(Feature::Saved)))
    }
}

/// The sources of a search, in the order they were registered. Whoever has an
/// item, or a reference to one, gets to its source here.
#[derive(Clone, Default)]
pub struct Sources(Arc<Vec<Arc<dyn Source>>>);

impl Sources {
    /// Of two with the same name, the first counts: there would be no telling
    /// whose an item is.
    pub fn new(all: impl IntoIterator<Item = Arc<dyn Source>>) -> Sources {
        let mut list: Vec<Arc<dyn Source>> = Vec::new();
        for source in all {
            if list.iter().any(|s| s.name() == source.name()) {
                crate::log!("search: a source has the name of another, so it's left out");
            } else {
                list.push(source);
            }
        }
        Sources(Arc::new(list))
    }

    /// With this one before the others.
    pub fn after(self, first: Arc<dyn Source>) -> Sources {
        Sources::new(std::iter::once(first).chain(self.0.iter().cloned()))
    }

    pub fn all(&self) -> &[Arc<dyn Source>] {
        &self.0
    }

    pub fn find(&self, name: &str) -> Option<&Arc<dyn Source>> {
        self.0.iter().find(|s| s.name() == name)
    }

    /// The one that made it.
    pub fn of(&self, item: &Item) -> Option<&Arc<dyn Source>> {
        self.find(&item.source)
    }

    pub fn weight(&self, item: &Item) -> Weight {
        self.of(item).map_or(Weight::Ordinary, |s| s.weight())
    }

    /// The item a reference is to, as it is now. For a worker thread, as is
    /// [`is_lasting`](Sources::is_lasting).
    pub fn resolve(&self, item: &ItemRef) -> Option<Item> {
        self.find(&item.source)?.resolve(&item.id)
    }

    /// Whether it can be brought back by its id, as a shortcut has to.
    pub fn is_lasting(&self, item: &Item) -> bool {
        self.of(item).is_some_and(|s| s.resolve(&item.id).is_some())
    }

    /// Opens what a reference is to, as Enter would. For a launch thread.
    pub fn open(&self, to: &ItemRef) -> Result<LaunchOutcome, Problem> {
        let Some(source) = self.find(&to.source) else {
            return Err(format!("{} can't be opened by a shortcut.", to.title).into());
        };
        match source.resolve(&to.id) {
            Some(item) => Ok(source.activate(&item, Activation::Open)),
            // Not gone, if that can't be told.
            None => Err(source.missing(&to.id).unwrap_or_else(|| format!("{} is gone, so its shortcut does nothing.", to.title).into())),
        }
    }

    /// What its source does with it. Instant.
    pub fn offers(&self, commands: &Commands, item: &Item, query: &str) -> Vec<Offer> {
        let Some(source) = self.of(item) else { return Vec::new() };
        source.offers(item, query).unwrap_or_else(|| {
            let (source, item) = (source.clone(), item.clone());
            super::source::only_open(commands, Act::Work(Arc::new(move || after_launch(source.activate(&item, Activation::Open)))))
        })
    }

    /// The files it's dragged out as. Instant.
    pub fn files(&self, item: &Item) -> Vec<PathBuf> {
        self.of(item).map_or(Vec::new(), |s| s.files(item))
    }

    /// The file to show beside it. Instant.
    pub fn preview(&self, item: &Item) -> Option<Preview> {
        self.of(item)?.preview(item)
    }
}
