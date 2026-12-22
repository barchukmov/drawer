//! Visual: how an item looks. The window draws the row frame (selection,
//! hover) and the preview pane; a view fills in the row and, optionally,
//! what the preview pane shows for the selected item.

use super::item::Item;
use gpui_kit::*;
use std::collections::HashMap;

pub trait ItemView {
    /// The row's content.
    fn row(&self, item: &Item, cx: &App) -> AnyElement;
    /// The pane beside the list, for the selected item. It fills the pane
    /// (about 400 × 400 px) and scrolls itself if it needs to. None: the
    /// window shows the item's title and subtitle there.
    fn preview(&self, _item: &Item, _cx: &App) -> Option<AnyElement> {
        None
    }
}

/// Views by `Item::kind`, with a plain one for kinds nobody registered.
pub struct Views {
    by_kind: HashMap<&'static str, Box<dyn ItemView>>,
    fallback: Box<dyn ItemView>,
}

impl Views {
    pub fn new(fallback: impl ItemView + 'static) -> Self {
        Views { by_kind: HashMap::new(), fallback: Box::new(fallback) }
    }

    pub fn with(mut self, kind: &'static str, view: impl ItemView + 'static) -> Self {
        self.by_kind.insert(kind, Box::new(view));
        self
    }

    pub fn get(&self, kind: &str) -> &dyn ItemView {
        self.by_kind.get(kind).map_or(self.fallback.as_ref(), |v| v.as_ref())
    }
}
