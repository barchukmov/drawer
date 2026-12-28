//! Visual: how an item looks. The window draws the row frame (selection,
//! hover); a view fills in the row.

use crate::search::rank::Ranked;
use gpui_kit::*;
use std::collections::HashMap;

pub trait ItemView {
    /// The row's content.
    fn row(&self, item: &Ranked, cx: &App) -> AnyElement;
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
