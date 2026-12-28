//! One History over the two lists, what was copied and what was dictated, for
//! the window that shows both. Each list stays its own, with its own rules and
//! its own thread that writes it; here they are only read, merged and filtered.
//! No windows and no disk.
//!
//! What the window does with it, `list` being its `ui::list::List`:
//!
//! - it reads both lists on a worker, or the one that changed, and gives the
//!   [`Snapshot`] each ([`copies`](Snapshot::copies), [`dictations`](Snapshot::dictations));
//! - it shows them: `list.read(Ok(snapshot.rows()), change, |all| matching(all, filter, query))`,
//!   then `list.warn` with [`problem`](Snapshot::problem), if there is one;
//! - `change` is [`opened`] as it opens or the query changes, `Change::Refresh`
//!   for news of a list, and [`filtered`] with another [`Filter`], which takes
//!   `list.arrange`;
//! - what the user asks for goes to the list that has the entry: [`target`].
//!   Keep is the clipboard's `Pin` and the dictations' `Keep`; Clear is the
//!   clipboard's alone, and [`Snapshot::clearing`] says what it will do.
//!
//! What can be done with a row, and by which keys, is in [`commands`].

pub mod commands;

use super::list::Change;
use crate::clipboard::store as clips;
use crate::collections::Record as _;
use crate::core::content::{Body, Look, Origin};
use crate::core::refs::Place;
use crate::dictation::store as dictations;
use std::cmp::Reverse;
use std::sync::Arc;

/// The list an entry is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Clipboard,
    Dictation,
}

impl Source {
    fn prefix(self) -> &'static str {
        match self {
            Source::Clipboard => "clipboard:",
            Source::Dictation => "dictation:",
        }
    }

    /// Where the keys for its entries are listed.
    pub fn place(self) -> Place {
        match self {
            Source::Clipboard => Place::Clipboard,
            Source::Dictation => Place::Dictation,
        }
    }

    /// The id of its entry `id` among those of both lists, which may each have
    /// one with that id.
    pub fn row_id(self, id: &str) -> String {
        format!("{}{id}", self.prefix())
    }
}

/// The list and the entry's id there, of a [`Row::id`].
pub fn target(row_id: &str) -> Option<(Source, &str)> {
    [Source::Clipboard, Source::Dictation].into_iter().find_map(|s| Some((s, row_id.strip_prefix(s.prefix()).filter(|id| !id.is_empty())?)))
}

/// An entry as its own list has it. Shared, as it's shown while the lists are
/// read again.
#[derive(Clone, Debug)]
pub enum Entry {
    Copy(Arc<clips::Entry>),
    Dictation(Arc<dictations::Entry>),
}

#[derive(Clone)]
pub struct Row {
    id: String,
    pub entry: Entry,
}

/// Only which it is: what's in it is the user's.
impl std::fmt::Debug for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Row({})", self.id)
    }
}

impl From<clips::Entry> for Row {
    fn from(e: clips::Entry) -> Row {
        Row { id: Source::Clipboard.row_id(e.id()), entry: Entry::Copy(e.into()) }
    }
}

impl From<dictations::Entry> for Row {
    fn from(e: dictations::Entry) -> Row {
        Row { id: Source::Dictation.row_id(e.id()), entry: Entry::Dictation(e.into()) }
    }
}

impl Row {
    /// `clipboard:<id>` or `dictation:<id>`: what a list of these selects by.
    pub fn id(&self) -> &String {
        &self.id
    }

    pub fn source(&self) -> Source {
        match self.entry {
            Entry::Copy(_) => Source::Clipboard,
            Entry::Dictation(_) => Source::Dictation,
        }
    }

    /// Seconds since 1970; 0 if not known, which is before any other.
    pub fn time(&self) -> u64 {
        match &self.entry {
            Entry::Copy(e) => e.time,
            Entry::Dictation(e) => e.time,
        }
    }

    /// Whether the user wants it kept. On disk it's `pinned` of a copy.
    pub fn kept(&self) -> bool {
        match &self.entry {
            Entry::Copy(e) => e.pinned,
            Entry::Dictation(e) => e.kept,
        }
    }

    /// What a query is looked for in.
    fn words(&self) -> String {
        match &self.entry {
            Entry::Copy(e) => {
                let content = match &e.content.body {
                    Body::Text(t) => t.start.clone(),
                    Body::Files(files) => files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>().join("\n"),
                    Body::Image(_) => "image".into(),
                };
                format!("{content}\n{}", e.content.origin.name())
            }
            Entry::Dictation(e) => format!("{}\n{}\n{}", e.text, e.raw, e.app),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Text,
    Links,
    Files,
    Images,
    Dictations,
    ScreenText,
    Kept,
}

/// In the order the window has them.
pub const FILTERS: [(Filter, &str); 8] = [
    (Filter::All, "All"),
    (Filter::Text, "Text"),
    (Filter::Links, "Links"),
    (Filter::Files, "Files"),
    (Filter::Images, "Images"),
    (Filter::Dictations, "Dictations"),
    (Filter::ScreenText, "Screen text"),
    (Filter::Kept, "Kept"),
];

impl Filter {
    /// The one after it, and after the last the first.
    pub fn next(self) -> Filter {
        let at = FILTERS.iter().position(|f| f.0 == self).unwrap_or(0);
        FILTERS[(at + 1) % FILTERS.len()].0
    }

    /// The kinds of copies are the clipboard window's. A dictation that couldn't
    /// be saved is a copy, and the only one there is, so it's found with the
    /// other dictations too.
    pub fn takes(self, row: &Row) -> bool {
        let content = match (self, &row.entry) {
            (Filter::All, _) => return true,
            (Filter::Kept, _) => return row.kept(),
            (Filter::Dictations, Entry::Dictation(_)) => return true,
            (_, Entry::Dictation(_)) => return false,
            (_, Entry::Copy(e)) => &e.content,
        };
        match self {
            Filter::Text => matches!(content.body, Body::Text(_)) && content.look() != Look::Link,
            Filter::Links => content.look() == Look::Link,
            Filter::Files => matches!(content.body, Body::Files(_)),
            Filter::Images => matches!(content.body, Body::Image(_)),
            Filter::Dictations => content.origin == Origin::Dictation,
            Filter::ScreenText => content.origin == Origin::Screen,
            Filter::All | Filter::Kept => true,
        }
    }
}

/// What the window shows of `all`, by place there: what the filter takes and
/// has every word of the query, in the same order.
pub fn matching(all: &[Row], filter: Filter, query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let has = |row: &Row| {
        words.is_empty() || {
            let all = row.words().to_lowercase();
            words.iter().all(|w| all.contains(w))
        }
    };
    (0..all.len()).filter(|&i| filter.takes(&all[i]) && has(&all[i])).collect()
}

/// The window opened, or another query was typed: it starts on the first row.
pub fn opened() -> Change {
    Change::Reset(None)
}

/// Another filter was chosen: it stays on the entry that was selected, if that
/// is still among the rows, or else starts on the first.
pub fn filtered(selected: Option<&Row>) -> Change {
    Change::Reset(selected.map(|row| row.id.clone()))
}

/// What Clear will do, for the user to agree to. Dictations aren't cleared with
/// the History: there's a Clear of their own in Settings, which leaves the kept
/// ones too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clearing {
    /// So many copies go.
    pub gone: usize,
    /// So many stay, as they're kept.
    pub kept: usize,
}

/// Both lists as they were last read.
#[derive(Default)]
pub struct Snapshot {
    copies: Side,
    dictations: Side,
}

/// One list. If it can't be read it stays what it was: that's not an empty one,
/// and no reason not to show the other.
#[derive(Default)]
struct Side {
    /// In the list's own order. None if it never could be read.
    rows: Option<Vec<Row>>,
    problem: Option<String>,
}

impl Side {
    fn read<E: Into<Row>>(&mut self, list: Result<Vec<E>, String>) {
        match list {
            Ok(list) => *self = Side { rows: Some(list.into_iter().map(Into::into).collect()), problem: None },
            Err(why) => self.problem = Some(why),
        }
    }

    fn rows(&self) -> &[Row] {
        self.rows.as_deref().unwrap_or_default()
    }
}

impl Snapshot {
    /// From `clipboard::store::read`.
    pub fn copies(&mut self, list: Result<Vec<clips::Entry>, String>) {
        self.copies.read(list);
    }

    /// From `dictation::store::read`.
    pub fn dictations(&mut self, list: Result<Vec<dictations::Entry>, String>) {
        self.dictations.read(list);
    }

    /// Both together, the newest first; kept ones aren't above the others, they
    /// have a filter. Each list's own order stays, also where its times don't
    /// agree with it, as after the clock was set back. At the same second a copy
    /// comes first.
    pub fn rows(&self) -> Vec<Row> {
        let (mut copies, mut dictations) = (self.copies.rows().iter().peekable(), self.dictations.rows().iter().peekable());
        let mut rows = Vec::with_capacity(copies.len() + dictations.len());
        loop {
            let next = match (copies.peek(), dictations.peek()) {
                (Some(c), Some(d)) if Reverse(c.time()) <= Reverse(d.time()) => copies.next(),
                (Some(_), None) => copies.next(),
                _ => dictations.next(),
            };
            match next {
                Some(row) => rows.push(row.clone()),
                None => return rows,
            }
        }
    }

    /// What couldn't be read, for the user. It isn't for the log.
    pub fn problem(&self) -> Option<String> {
        let all: Vec<&str> = [&self.copies, &self.dictations].iter().filter_map(|s| s.problem.as_deref()).collect();
        (!all.is_empty()).then(|| all.join(" · "))
    }

    /// None if what's in the clipboard history isn't known now.
    pub fn clearing(&self) -> Option<Clearing> {
        let rows = self.copies.rows.as_ref().filter(|_| self.copies.problem.is_none())?;
        let kept = rows.iter().filter(|r| r.kept()).count();
        Some(Clearing { gone: rows.len() - kept, kept })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::store::{Copied, Copies, Edit};
    use crate::collections::{Collection, Handles as _};
    use crate::ui::list::model::Model;
    use crate::ui::list::Policy;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    pub(super) fn copy(id: &str, time: u64, text: &str) -> clips::Entry {
        let row = json!({"id": id, "kind": "text", "time": time, "app": "Zed", "pinned": false, "text": text, "long": false, "chars": text.chars().count(),
            "files": [], "w": 0, "h": 0, "bytes": text.len(), "hash": 1});
        clips::Entry::from_json(&row, Path::new("")).unwrap()
    }

    pub(super) fn dictation(id: &str, time: u64, text: &str) -> dictations::Entry {
        dictations::Entry { id: id.into(), time, app: "Blender".into(), text: text.into(), raw: format!("um {text}"), ..Default::default() }
    }

    fn snapshot(copies: Vec<clips::Entry>, dictations: Vec<dictations::Entry>) -> Snapshot {
        let mut s = Snapshot::default();
        s.copies(Ok(copies));
        s.dictations(Ok(dictations));
        s
    }

    fn ids(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.id.as_str()).collect()
    }

    /// The list as the window has it: `ui::list`'s own, without what's drawn.
    struct Shown {
        snapshot: Snapshot,
        filter: Filter,
        query: &'static str,
        list: Model<Row, ()>,
    }

    impl Shown {
        fn new(snapshot: Snapshot, filter: Filter) -> Shown {
            let mut s = Shown { snapshot, filter, query: "", list: Model::new(Policy::Stay, Row::id) };
            s.read(opened());
            s
        }

        fn read(&mut self, change: Change) {
            self.list.read(Ok(self.snapshot.rows()), change, |all| matching(all, self.filter, self.query));
        }

        fn filter(&mut self, filter: Filter) {
            self.filter = filter;
            let change = filtered(self.list.current());
            self.list.arrange(matching(&self.snapshot.rows(), filter, self.query), change);
        }

        fn select(&mut self, id: &str) {
            assert!(self.list.cursor.select(&id.to_string()), "{id}");
        }

        fn on(&self) -> &str {
            self.list.current().map_or("-", |r| r.id.as_str())
        }

        fn shown(&self) -> Vec<&str> {
            (0..self.list.len()).map(|i| self.list.get(i).unwrap().id.as_str()).collect()
        }
    }

    #[test]
    fn an_id_names_the_list_too() {
        assert_eq!((Source::Clipboard.row_id("1-1"), Source::Dictation.row_id("1-1")), ("clipboard:1-1".into(), "dictation:1-1".into()));
        assert_eq!((target("clipboard:1-1"), target("dictation:1-1")), (Some((Source::Clipboard, "1-1")), Some((Source::Dictation, "1-1"))));
        for bad in ["", "1-1", "clipboard:", "dictation", "saved:1-1", "Clipboard:1-1"] {
            assert_eq!(target(bad), None, "{bad}");
        }
        assert_eq!(format!("{:?}", Row::from(copy("1-1", 5, "hush"))), "Row(clipboard:1-1)");
    }

    #[test]
    fn both_lists_by_time_each_in_its_own_order() {
        let copies = vec![copy("6", 60, ""), copy("5", 40, ""), copy("4", 40, ""), copy("2", 0, ""), copy("1", 0, "")];
        let said = vec![dictation("6", 70, ""), dictation("5", 40, ""), dictation("4", 10, ""), dictation("1", 0, "")];
        let both = snapshot(copies, said);
        let rows = both.rows();
        // Those whose time isn't known are the oldest.
        assert_eq!(ids(&rows), ["dictation:6", "clipboard:6", "clipboard:5", "clipboard:4", "dictation:5", "dictation:4", "clipboard:2", "clipboard:1", "dictation:1"]);
        assert_eq!(ids(&both.rows()), ids(&rows));

        // The clock was set back: the newest copy is still above the others.
        let both = snapshot(vec![copy("3", 20, ""), copy("2", 90, "")], vec![dictation("1", 50, "")]);
        assert_eq!(ids(&both.rows()), ["dictation:1", "clipboard:3", "clipboard:2"]);
        // A kept one stays where it is.
        let mut kept = copy("1", 10, "");
        kept.pinned = true;
        assert_eq!(ids(&snapshot(vec![copy("2", 20, ""), kept], vec![]).rows()), ["clipboard:2", "clipboard:1"]);
        assert!(snapshot(vec![], vec![]).rows().is_empty());
    }

    #[test]
    fn each_filter_takes_its_own() {
        let mut copies = vec![copy("9", 9, "plain"), copy("8", 8, "https://a.b"), copy("7", 7, "read"), copy("6", 6, "unsaved"), copy("5", 5, "clean"), copy("4", 4, ""), copy("3", 3, "")];
        for (at, origin) in [(2, Origin::Screen), (3, Origin::Dictation), (4, Origin::Cleaned)] {
            copies[at].content.origin = origin;
        }
        copies[5].content.body = Body::Files(vec![r"C:\a\b.mov".into()]);
        copies[6].content.body = Body::Image(crate::core::content::ImageRef { png: PathBuf::new(), size: (1, 1), bytes: 0 });
        (copies[1].pinned, copies[6].pinned) = (true, true);
        let said = vec![dictation("2", 2, "one"), dictations::Entry { kept: true, ..dictation("1", 1, "https://a.b") }];
        let rows = snapshot(copies, said).rows();
        let found = |filter, query: &str| matching(&rows, filter, query).into_iter().map(|i| rows[i].id.as_str().replace("clipboard:", "c").replace("dictation:", "d")).collect::<Vec<_>>().join(" ");
        for (filter, ids) in [
            (Filter::All, "c9 c8 c7 c6 c5 c4 c3 d2 d1"),
            (Filter::Text, "c9 c7 c6 c5"),
            (Filter::Links, "c8"),
            (Filter::Files, "c4"),
            (Filter::Images, "c3"),
            (Filter::Dictations, "c6 d2 d1"),
            (Filter::ScreenText, "c7"),
            (Filter::Kept, "c8 c3 d1"),
        ] {
            assert_eq!(found(filter, " "), ids, "{filter:?}");
        }
        // Every word, in what the entry says and in the program it's from.
        for (query, ids) in [("A.B", "c8 d1"), ("zed plain", "c9"), ("drawer", "c7 c6 c5"), ("um one", "d2"), ("blender", "d2 d1"), ("mov c:", "c4"), ("image", "c3"), ("plain one", "")] {
            assert_eq!(found(Filter::All, query), ids, "{query}");
        }
        assert_eq!(found(Filter::Kept, "a.b"), "c8 d1");
        let round: Vec<Filter> = std::iter::successors(Some(Filter::All), |f| Some(f.next())).take(FILTERS.len() + 1).collect();
        assert_eq!(round[..FILTERS.len()], FILTERS.map(|f| f.0));
        assert_eq!(round[FILTERS.len()], Filter::All);
    }

    /// Both lists have a `2`: it's the other one that must never be selected.
    #[test]
    fn the_selection_goes_by_list_and_id_through_filters_and_news() {
        let copies = || vec![copy("3", 30, "c3"), copy("2", 20, "c2"), copy("1", 10, "c1")];
        let said = || vec![dictation("2", 25, "d2"), dictation("1", 15, "d1")];
        let mut s = Shown::new(snapshot(copies(), said()), Filter::All);
        assert_eq!((s.on(), s.shown()), ("clipboard:3", vec!["clipboard:3", "dictation:2", "clipboard:2", "dictation:1", "clipboard:1"]));
        s.select("dictation:2");
        // Another filter that has it, and back.
        for filter in [Filter::Dictations, Filter::All] {
            s.filter(filter);
            assert_eq!(s.on(), "dictation:2");
        }
        s.select("clipboard:2");
        for filter in [Filter::Text, Filter::All] {
            s.filter(filter);
            assert_eq!(s.on(), "clipboard:2");
        }
        // One that hasn't: the first there, and that stays selected.
        s.filter(Filter::Dictations);
        assert_eq!(s.on(), "dictation:2");
        s.filter(Filter::Images);
        assert_eq!(s.on(), "-");
        s.filter(Filter::All);
        assert_eq!(s.on(), "clipboard:3");

        // News of either list, with something new above.
        s.select("clipboard:2");
        s.snapshot.dictations(Ok([vec![dictation("3", 50, "d3")], said()].concat()));
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.list.cursor.index()), ("clipboard:2", Some(3)));
        // Copied again, it moved up.
        s.snapshot.copies(Ok(vec![copy("2", 60, "c2"), copy("3", 30, "c3"), copy("1", 10, "c1")]));
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.list.cursor.index()), ("clipboard:2", Some(0)));
        // It went: the row after it, of whichever list, not the dictation `2`.
        s.snapshot.copies(Ok(vec![copy("3", 30, "c3"), copy("1", 10, "c1")]));
        s.read(Change::Refresh);
        assert_eq!(s.on(), "dictation:3");
        // The oldest were trimmed under the selection.
        s.select("clipboard:1");
        s.snapshot.copies(Ok(vec![copy("3", 30, "c3")]));
        s.read(Change::Refresh);
        assert_eq!(s.on(), "dictation:1");
        // Another query starts over.
        s.query = "d";
        s.read(opened());
        assert_eq!(s.on(), "dictation:3");
    }

    /// From the key to the news of what came of it. Both lists have a `2`.
    #[test]
    fn a_command_leaves_the_selection_on_its_entry_or_the_next() {
        use crate::base::messages::{asked, ClipboardVerb, DictationVerb, Request, ToTray};
        let (r, cfg) = (crate::spotlight::keys::tests::commands(), crate::settings::Settings::default());
        let now = commands::Now { cfg: &cfg, playing: None };
        let said = |kept| vec![dictations::Entry { kept, ..dictation("2", 25, "d2") }, dictation("1", 15, "d1")];
        let mut s = Shown::new(snapshot(vec![copy("3", 30, "c3"), copy("2", 20, "c2"), copy("1", 10, "c1")], said(false)), Filter::All);
        let press = |s: &Shown, id: &str| {
            let chosen = commands::by_key(&r, s.list.current(), &r.find(id).unwrap().meta, now).unwrap();
            let Ok(commands::Step::Begin { work, .. }) = chosen.step(now) else { panic!("{id}") };
            work().unwrap();
            asked()
        };
        let to_said = |what| [ToTray::Dictation(Request { what, id: "2".into() })];

        s.select("dictation:2");
        let menu = s.list.current().unwrap().clone();
        let remove = commands::offers(&r, Some(&menu), now).into_iter().find(|o| o.meta.id == "dictation:remove").unwrap();
        assert_eq!(press(&s, "dictation:keep"), to_said(DictationVerb::Keep));
        s.snapshot.dictations(Ok(said(true)));
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.list.current().unwrap().kept()), ("dictation:2", true));
        // Let go where only the kept are shown, it goes from there.
        s.filter(Filter::Kept);
        assert_eq!(press(&s, "dictation:keep"), to_said(DictationVerb::Unkeep));
        s.snapshot.dictations(Ok(said(false)));
        s.read(Change::Refresh);
        assert_eq!(s.on(), "-");
        s.filter(Filter::All);

        // Removed: the row after it, which has the same id in the other list.
        s.select("dictation:2");
        assert_eq!(press(&s, "dictation:remove"), to_said(DictationVerb::Remove));
        s.snapshot.dictations(Ok(said(false)[1..].to_vec()));
        s.read(Change::Refresh);
        assert_eq!(s.on(), "clipboard:2");
        // The menu from before is for the one that went, not for that row.
        assert_eq!(commands::by_label(&r, &s.snapshot.rows(), &menu, &remove, now).err().unwrap().text, "That dictation is gone.");

        // Copied again, it moves up.
        assert_eq!(press(&s, "clipboard:copy"), [ToTray::Clipboard(Request { what: ClipboardVerb::Copy, id: "2".into() })]);
        s.snapshot.copies(Ok(vec![copy("2", 60, "c2"), copy("3", 30, "c3"), copy("1", 10, "c1")]));
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.list.cursor.index()), ("clipboard:2", Some(0)));
    }

    #[test]
    fn a_list_that_cannot_be_read_stays_and_the_other_goes_on() {
        let mut s = Shown::new(snapshot(vec![copy("2", 20, "a"), copy("1", 10, "b")], vec![dictation("1", 15, "c")]), Filter::All);
        s.select("clipboard:1");
        s.snapshot.copies(Err("Copies unread".into()));
        s.snapshot.dictations(Ok(vec![dictation("2", 30, "d"), dictation("1", 15, "c")]));
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.shown()), ("clipboard:1", vec!["dictation:2", "clipboard:2", "dictation:1", "clipboard:1"]));
        assert_eq!((s.snapshot.problem().as_deref(), s.snapshot.clearing()), (Some("Copies unread"), None));
        s.snapshot.dictations(Err("Dictations unread".into()));
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.shown().len(), s.snapshot.problem().as_deref()), ("clipboard:1", 4, Some("Copies unread · Dictations unread")));
        s.snapshot.copies(Ok(vec![]));
        s.snapshot.dictations(Ok(vec![]));
        assert_eq!((s.snapshot.rows().len(), s.snapshot.problem()), (0, None));
        // Not read even once isn't empty either.
        let mut never = Snapshot::default();
        assert_eq!(never.clearing(), None);
        never.copies(Err("Copies unread".into()));
        assert_eq!((never.rows().len(), never.problem().is_some(), never.clearing()), (0, true, None));
    }

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// From the lists on disk: Keep, trimming, Clear, and what's selected then.
    #[test]
    fn clearing_the_history_takes_the_copies_that_are_not_kept() {
        let t = Temp(std::env::temp_dir().join(format!("drawer-test-one-history-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&t.0);
        let (clips_dir, said_dir) = (t.0.join("clipboard"), t.0.join("dictation"));
        let mut copies = Collection::open(clips_dir.clone(), Copies).unwrap();
        let mut said = Collection::open(said_dir.clone(), dictations::Dictations).unwrap();
        for text in ["a", "b", "c"] {
            copies.copied(Copied::Text { text: text.into(), html: None, rtf: None }, "Zed".into(), None).outcome.whole().unwrap();
            said.recorded(dictation(&said.new_id(), 1, text), None).outcome.whole().unwrap();
        }
        let read = |s: &mut Snapshot| {
            s.copies(clips::read(&clips_dir));
            s.dictations(dictations::read(&said_dir));
        };
        let (pin, keep) = (copies.entries()[1].id.clone(), said.entries()[2].id.clone());
        Copies::run(&mut copies, Edit::Pin, &pin).outcome.whole().unwrap();
        said.keep(&keep, true).outcome.whole().unwrap();

        let mut s = Snapshot::default();
        read(&mut s);
        let mut s = Shown::new(s, Filter::Kept);
        assert_eq!(s.shown(), [Source::Clipboard.row_id(&pin), Source::Dictation.row_id(&keep)]);
        s.filter(Filter::All);
        s.select(&Source::Dictation.row_id(&keep));
        // Both lists are at their limits, and the kept one isn't in the way.
        said.recorded(dictation(&said.new_id(), 2, "d"), Some(1)).outcome.whole().unwrap();
        read(&mut s.snapshot);
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.list.len()), (Source::Dictation.row_id(&keep).as_str(), 5));

        let clearing = s.snapshot.clearing().unwrap();
        assert_eq!(clearing, Clearing { gone: 2, kept: 1 });
        let cleared = copies.clear().outcome.whole().unwrap();
        assert_eq!((cleared.gone, cleared.kept), (clearing.gone, clearing.kept));
        read(&mut s.snapshot);
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.list.len()), (Source::Dictation.row_id(&keep).as_str(), 3));
        assert_eq!(said.entries().len(), 2);
    }
}
