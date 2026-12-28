//! What a source is asked, and what it finds.

use std::any::Any;
use std::fmt;
use std::ops::{Deref, Range};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

pub struct Query {
    pub text: String,
    /// How many a source may return: its best. More than are shown, as some may
    /// not be wanted (`engine::merge`), and the ranker may think otherwise.
    pub candidates: usize,
}

/// Kinds of files, by their extensions in lower case: what a window lists that's
/// for some files only (`Session::browse`).
#[derive(Clone, Debug, PartialEq)]
pub struct Kinds(Arc<[&'static str]>);

impl Kinds {
    pub fn new(extensions: impl IntoIterator<Item = &'static str>) -> Kinds {
        Kinds(extensions.into_iter().collect())
    }

    pub fn extensions(&self) -> &[&'static str] {
        &self.0
    }

    /// By its name alone.
    pub fn has(&self, file: &Path) -> bool {
        file.extension().is_some_and(|e| self.0.iter().any(|k| e.eq_ignore_ascii_case(k)))
    }
}

/// The name of a source, which needn't be built in. Cheap to clone. Only the
/// registry (`registry::Sources`) finds a source by it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SourceName(Arc<str>);

impl<T: AsRef<str> + ?Sized> From<&T> for SourceName {
    fn from(name: &T) -> Self {
        SourceName(name.as_ref().into())
    }
}

impl Deref for SourceName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SourceName {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// What a row shows before its title, whatever it is of.
#[derive(Clone, Debug, PartialEq)]
pub enum Icon {
    /// A Lucide icon by its name. One that isn't bundled gets another.
    Sign(String),
    /// The same, tinted: of something Drawer does itself.
    Own(String),
    /// What Windows has for this: a path, or `shell:AppsFolder\...`. An image
    /// file is shown itself.
    Shell(String),
    /// This image.
    Image(Arc<gpui_kit::Image>),
    /// A file or folder: the sign of its type, or what's in it if it's an image.
    /// With a nickname, what Windows has for it.
    File { path: PathBuf, is_dir: bool, modified: Option<SystemTime> },
}

/// How a source found an item, for what its title doesn't tell the ranker.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Evidence {
    /// The byte ranges of the title that matched, by the source's own rules
    /// (Everything's syntax). Empty: the ranker marks what it matches.
    pub marks: Vec<Range<usize>>,
    /// It was found by something else it's known by, a keyword or its program's
    /// name, which matched this well (0..100, as `fuzzy` has it).
    pub other_name: Option<f32>,
}

impl Evidence {
    pub fn marked(marks: Vec<Range<usize>>) -> Evidence {
        Evidence { marks, other_name: None }
    }

    pub fn other_name(score: f32) -> Evidence {
        Evidence { marks: Vec::new(), other_name: Some(score) }
    }
}

/// Something a source found, or brought back by its id. All of it is the
/// source's word; what the ranker makes of it is in `rank::Ranked`.
#[derive(Clone)]
pub struct Item {
    /// The source that made it, which also opens it.
    pub source: SourceName,
    /// Unique across all sources, and the same in every search (the full path,
    /// say), as picks, pins, nicknames and shortcuts go by it.
    pub id: String,
    pub title: String,
    pub subtitle: String,
    /// At the end of its row, in a word: a file's size.
    pub detail: String,
    pub icon: Option<Icon>,
    pub evidence: Evidence,
    /// Position in the source's own order (0 = its best).
    pub source_rank: usize,
    /// The source's own nudge to the score: apps up, noisy paths down, often
    /// opened files up. Roughly -60..+30.
    pub boost: f32,
    /// Brought back by its id rather than found by this search; the source's
    /// fresh copy, when it comes, replaces it.
    pub cached: bool,
    /// The source's own data, for its activation. No one else's to read.
    pub data: Arc<dyn Any + Send + Sync>,
}

impl Item {
    /// An item with no icon, evidence or boost yet.
    pub fn new(source: impl Into<SourceName>, id: String, title: String, subtitle: String, source_rank: usize, data: Arc<dyn Any + Send + Sync>) -> Item {
        Item { source: source.into(), id, title, subtitle, detail: String::new(), icon: None, evidence: Evidence::default(), source_rank, boost: 0., cached: false, data }
    }

    pub fn data<T: 'static>(&self) -> Option<&T> {
        self.data.downcast_ref()
    }
}
