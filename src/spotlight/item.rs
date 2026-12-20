//! What passes between the layers: a query in, items out.

use std::any::Any;
use std::ops::Range;
use std::sync::Arc;

pub struct Query {
    pub text: String,
    /// Max items to show; sources may return up to this many each.
    pub limit: usize,
}

/// One result. Sources fill everything but `score`; the ranker sets that.
#[derive(Clone)]
pub struct Item {
    /// The source that made it, which also opens it.
    pub source: &'static str,
    /// Which view draws it.
    pub kind: &'static str,
    /// Stable across searches (e.g. the full path), to keep a row expanded
    /// and to remember picks.
    pub id: String,
    pub title: String,
    pub subtitle: String,
    /// Byte ranges of `title` to highlight as matched. A source may fill it
    /// (Everything reports its own); otherwise the ranker does.
    pub highlights: Vec<Range<usize>>,
    /// Position in the source's own order (0 = its best).
    pub source_rank: usize,
    /// The source's own nudge to the score: apps up, noisy paths down, often
    /// opened files up. Roughly -60..+30.
    pub boost: f32,
    pub score: f32,
    /// Brought back from the bias list's cache rather than found by this
    /// search; the source's fresh copy, when it comes, replaces it.
    pub cached: bool,
    /// The nickname the query found this item by, and the byte ranges of it
    /// the query matched. The row shows it as the title, the real name below.
    pub alias: Option<(String, Vec<Range<usize>>)>,
    /// The picture its nickname gives it (`Nick::icon`), shown in place of
    /// its own icon.
    pub nick_icon: Option<String>,
    /// The source's own data, for its view and its activation.
    pub data: Arc<dyn Any + Send + Sync>,
}

impl Item {
    /// An item with no highlights, boost or score yet.
    pub fn new(source: &'static str, kind: &'static str, id: String, title: String, subtitle: String, source_rank: usize, data: Arc<dyn Any + Send + Sync>) -> Item {
        Item { source, kind, id, title, subtitle, highlights: Vec::new(), source_rank, boost: 0., score: 0., cached: false, alias: None, nick_icon: None, data }
    }

    pub fn data<T: 'static>(&self) -> Option<&T> {
        self.data.downcast_ref()
    }
}
