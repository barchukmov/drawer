//! The History: what was copied and what was dictated, together. On disk they're
//! two lists, each with its own rules and its own thread that writes it; here
//! they are only read, merged and filtered. No windows and no disk in this
//! file.
//!
//! - [`pane`] is the search window's History mode, which shows both;
//! - [`commands`] is what can be done with a row, and by which keys;
//! - [`copies`] and [`said`] are what's particular to each kind of row: its
//!   commands, how it looks, its preview; [`playback`] plays a recording.
//!
//! What the pane does with this, `list` being its `ui::list::List`:
//!
//! - it reads both lists on a worker, or the one that changed, and gives the
//!   [`Snapshot`] each ([`copies`](Snapshot::copies), [`dictations`](Snapshot::dictations));
//! - it shows them: `list.read(Ok(snapshot.rows()), change, |all| matching(all, filter, query))`,
//!   then `list.warn` with [`problem`](Snapshot::problem), if there is one;
//! - `change` is [`opened`] as the query changes, [`Opening::change`] for news
//!   of a list, and [`filtered`] with another [`Filter`], which takes
//!   `list.arrange`;
//! - what the user asks for goes to the list that has the entry. Keep is the
//!   clipboard's `Pin` and the dictations' `Keep`. Clear, in Settings, is for
//!   both, and leaves what's kept.

pub mod commands;
pub mod copies;
pub mod pane;
mod playback;
pub mod said;

use super::list::Change;
use crate::base::messages::Mode;
use crate::clipboard::store as clips;
use crate::collections::Record as _;
use crate::core::content::{Body, Look, Origin};
use crate::core::refs::Place;
use crate::dictation::store as dictations;
use gpui_kit::Keystroke;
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
    /// The one the History opens with: all of it, unless the dictations were
    /// asked for.
    pub fn of(mode: Mode) -> Filter {
        if mode == Mode::Dictations { Filter::Dictations } else { Filter::All }
    }

    /// Whether what `mode` is for shows already, so its shortcut hides the
    /// window. From the dictations alone, the History's shows all of it.
    pub fn shows(self, mode: Mode) -> bool {
        match mode {
            Mode::History => self != Filter::Dictations,
            Mode::Dictations => self == Filter::Dictations,
            Mode::Search | Mode::Convert => false,
        }
    }

    /// What to say if there's nothing of the kind. `dictate`: the keys to do so.
    pub fn nothing(self, dictate: Option<&str>) -> String {
        let nothing = match self {
            Filter::All => "Nothing copied or dictated yet",
            Filter::Text => "No text copied yet",
            Filter::Links => "No links copied yet",
            Filter::Files => "No files copied yet",
            Filter::Images => "No images copied yet",
            Filter::Dictations => return dictate.map_or("Nothing dictated yet".into(), |keys| format!("Nothing dictated yet. Press {keys} to dictate.")),
            Filter::ScreenText => "No text read from the screen yet",
            Filter::Kept => "Nothing kept yet",
        };
        nothing.into()
    }

    /// The one after it, and after the last the first.
    pub fn next(self) -> Filter {
        let at = FILTERS.iter().position(|f| f.0 == self).unwrap_or(0);
        FILTERS[(at + 1) % FILTERS.len()].0
    }

    /// A dictation that couldn't be saved is a copy, and the only one there is,
    /// so it's found with the other dictations too.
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

/// Whether the window shows, and what it still waits for since it opened: both
/// lists, and its keys. Until then it shows what it had, and that may have
/// changed.
#[derive(Default)]
pub struct Opening {
    shown: bool,
    waits_for: Vec<Part>,
    /// The last key for the selected row, if it waits for all that.
    held: Option<Held>,
}

/// A key for the selected row, pressed before it was known which one that is.
pub struct Held {
    pub key: Keystroke,
    /// The row that was selected then, if any was: the one the user saw.
    row: Option<String>,
}

impl Held {
    /// Whether the key may do `command` to the row that's selected `now`. Copying
    /// is meant for the newest, also if that just came. Anything else is only for
    /// the row it was pressed on.
    pub fn may(&self, command: &str, now: Option<&Row>) -> bool {
        commands::COPIES.contains(&command) || self.row.as_ref() == now.map(Row::id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    List(Source),
    Keys,
}

impl Opening {
    pub const PARTS: [Part; 3] = [Part::List(Source::Clipboard), Part::List(Source::Dictation), Part::Keys];

    pub fn begun() -> Opening {
        Opening { waits_for: Self::PARTS.into(), ..Opening::default() }
    }

    /// The window shows now. Returns what to read, which is all of it.
    pub fn show(&mut self) -> [Source; 2] {
        self.shown = true;
        [Source::Clipboard, Source::Dictation]
    }

    pub fn hide(&mut self) {
        (self.shown, self.held) = (false, None);
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// Whether to read a list that changed now. Hidden, there's no need: that's
    /// done as the window shows, whatever happened to it since.
    pub fn reads_news(&self) -> bool {
        self.shown
    }

    pub fn came(&mut self, part: Part) {
        self.waits_for.retain(|p| *p != part);
    }

    pub fn is_over(&self) -> bool {
        self.waits_for.is_empty()
    }

    /// The key waits, instead of any before it.
    pub fn hold(&mut self, key: Keystroke, row: Option<&Row>) {
        self.held = Some(Held { key, row: row.map(|r| r.id.clone()) });
    }

    /// The user did something else since: the key isn't about that.
    pub fn forget(&mut self) {
        self.held = None;
    }

    /// The key that waited, once all is there.
    pub fn release(&mut self) -> Option<Held> {
        if self.is_over() { self.held.take() } else { None }
    }

    /// What a list that comes in now does to the selection: as the window opens
    /// it's the first row that's selected, unless the user went to another.
    pub fn change(&self, moved: bool) -> Change {
        if self.is_over() || moved { Change::Refresh } else { opened() }
    }

    /// Whether a key for the selected row has to wait: the row isn't known yet.
    pub fn waits(&self, moved: bool) -> bool {
        !self.is_over() && !moved
    }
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

    /// Whether there's a row with this [`Row::id`].
    pub fn has(&self, id: &str) -> bool {
        [&self.copies, &self.dictations].iter().any(|s| s.rows().iter().any(|r| r.id == id))
    }

    /// What couldn't be read, for the user. It isn't for the log.
    pub fn problem(&self) -> Option<String> {
        let all: Vec<&str> = [&self.copies, &self.dictations].iter().filter_map(|s| s.problem.as_deref()).collect();
        (!all.is_empty()).then(|| all.join(" · "))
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
        assert_eq!(s.snapshot.problem().as_deref(), Some("Copies unread"));
        s.snapshot.dictations(Err("Dictations unread".into()));
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.shown().len(), s.snapshot.problem().as_deref()), ("clipboard:1", 4, Some("Copies unread · Dictations unread")));
        s.snapshot.copies(Ok(vec![]));
        s.snapshot.dictations(Ok(vec![]));
        assert_eq!((s.snapshot.rows().len(), s.snapshot.problem()), (0, None));
        // Not read even once isn't empty either.
        let mut never = Snapshot::default();
        never.copies(Err("Copies unread".into()));
        assert_eq!((never.rows().len(), never.problem().is_some()), (0, true));
    }

    #[test]
    fn each_way_in_opens_its_filter() {
        use crate::spotlight::sources::actions::mode_of;
        for (id, mode, flag, filter) in [
            ("action:clipboard", Mode::History, "--show-history", Filter::All),
            ("action:dictations", Mode::Dictations, "--show-dictations", Filter::Dictations),
        ] {
            assert_eq!((mode_of(id), mode.flag(), Filter::of(mode)), (Some(mode), flag, filter));
            assert!(filter.shows(mode));
        }
        // From one to the other, it changes the filter; it doesn't hide.
        assert!(!Filter::All.shows(Mode::Dictations) && !Filter::Dictations.shows(Mode::History));
        for (filter, name) in FILTERS {
            assert!(!(filter.shows(Mode::History) && filter.shows(Mode::Dictations)), "{name}");
            assert!(![Mode::Search, Mode::Convert].iter().any(|m| filter.shows(*m)), "{name}");
        }
        assert_eq!(Filter::Dictations.nothing(Some("Ctrl+Alt+D")), "Nothing dictated yet. Press Ctrl+Alt+D to dictate.");
        assert_eq!((Filter::Dictations.nothing(None), Filter::All.nothing(Some("x"))), ("Nothing dictated yet".into(), "Nothing copied or dictated yet".into()));
    }

    /// It opens on the rows of the last time, and something was copied since.
    #[test]
    fn a_key_waits_until_it_is_known_what_is_selected() {
        let before = || snapshot(vec![copy("2", 20, "c2"), copy("1", 10, "c1")], vec![dictation("1", 15, "d1")]);
        let newer = || Ok(vec![copy("3", 30, "c3"), copy("2", 20, "c2"), copy("1", 10, "c1")]);
        let come = |s: &mut Shown, o: &mut Opening, part| {
            let change = o.change(s.list.cursor.moved());
            o.came(part);
            s.read(change);
        };
        let [copies, said, keys] = Opening::PARTS;
        for order in [[copies, said, keys], [keys, said, copies], [said, copies, keys]] {
            let (mut s, mut o) = (Shown::new(before(), Filter::All), Opening::begun());
            assert_eq!(s.on(), "clipboard:2");
            for part in order {
                assert!(o.waits(s.list.cursor.moved()), "{part:?}");
                if part == copies {
                    s.snapshot.copies(newer());
                }
                come(&mut s, &mut o, part);
            }
            assert!(o.is_over() && !o.waits(false));
            assert_eq!(s.on(), "clipboard:3");
            // From now on it stays on its entry.
            s.snapshot.copies(Ok(vec![copy("4", 40, "c4"), copy("3", 30, "c3")]));
            s.read(o.change(s.list.cursor.moved()));
            assert_eq!(s.on(), "clipboard:3");
        }
        // The user went to one meanwhile: that's the one.
        let (mut s, mut o) = (Shown::new(before(), Filter::All), Opening::begun());
        s.select("dictation:1");
        assert!(!o.waits(s.list.cursor.moved()));
        s.snapshot.copies(newer());
        come(&mut s, &mut o, copies);
        assert_eq!(s.on(), "dictation:1");
        // It can't be read: that's an answer too.
        let mut o = Opening::begun();
        s.snapshot.copies(Err("Copies unread".into()));
        Opening::PARTS.into_iter().for_each(|p| come(&mut s, &mut o, p));
        assert!(o.is_over());
        assert_eq!((s.on(), s.shown().len()), ("dictation:1", 4));
    }

    /// What a key that waited does once all is there, as the window has it: what
    /// the tray is asked. `came` is what's copied by then.
    fn held(key: &'static str, came: Vec<clips::Entry>, meanwhile: impl FnOnce(&mut Shown, &mut Opening)) -> Vec<crate::base::messages::ToTray> {
        use crate::base::messages::asked;
        let (r, cfg) = (crate::spotlight::keys::tests::commands(), crate::settings::read_with("", &crate::spotlight::keys::tests::commands()));
        let now = commands::Now { cfg: &cfg, playing: None };
        let (mut s, mut o) = (Shown::new(snapshot(vec![copy("2", 20, "c2"), copy("1", 10, "c1")], vec![dictation("1", 15, "d1")]), Filter::All), Opening::begun());
        assert_eq!(s.on(), "clipboard:2");
        o.show();
        asked();
        o.hold(Keystroke::parse(key).unwrap(), s.list.current());
        meanwhile(&mut s, &mut o);
        s.snapshot.copies(Ok(came));
        for part in Opening::PARTS {
            assert!(o.release().is_none(), "before {part:?}");
            let change = o.change(s.list.cursor.moved());
            o.came(part);
            s.read(change);
        }
        let Some(held) = o.release() else { return asked() };
        assert!(o.release().is_none());
        let m = &held.key.modifiers;
        let hotkey = crate::bindings::pressed(&held.key.key, m.control, m.alt, m.shift, m.platform).unwrap();
        let look = |place| r.pressed(&cfg.window_bindings(), place, hotkey).map(|c| c.map(|c| c.meta));
        let command = commands::pressed(s.list.current(), look).unwrap().unwrap();
        if held.may(&command.id, s.list.current()) {
            let chosen = commands::by_key(&r, s.list.current(), &command, now).unwrap();
            let Ok(commands::Step::Begin { work, .. }) = chosen.step(now) else { panic!("{key}") };
            work().unwrap();
        }
        asked()
    }

    #[test]
    fn a_key_that_waits_is_only_for_the_row_it_was_pressed_on() {
        use crate::base::messages::{ClipboardVerb as C, Request, ToTray};
        let same = || vec![copy("2", 20, "c2"), copy("1", 10, "c1")];
        let newer = || vec![copy("3", 30, "c3"), copy("2", 20, "c2"), copy("1", 10, "c1")];
        let to = |what, id: &str| vec![ToTray::Clipboard(Request { what, id: id.into() })];
        let clean = || C::Step(crate::core::steps::CLEAN.into());
        let nothing = |_: &mut Shown, _: &mut Opening| {};
        // Nothing came in between: it's done to that row.
        for (key, what) in [("delete", C::Remove), ("ctrl-e", clean()), ("ctrl-p", C::Pin), ("enter", C::Copy)] {
            assert_eq!(held(key, same(), nothing), to(what, "2"), "{key}");
        }
        // Something newer did. Only what copies is for that.
        for key in ["delete", "ctrl-e", "ctrl-p"] {
            assert_eq!(held(key, newer(), nothing), [], "{key}");
        }
        assert_eq!(held("enter", newer(), nothing), to(C::Copy, "3"));
        assert_eq!(held("shift-enter", newer(), nothing), to(C::CopyPlain, "3"));
        // The row it was for went, and another is in its place.
        assert_eq!(held("delete", vec![copy("1", 10, "c1")], nothing), []);

        // The user went to another row: whether or not the window forgot the key,
        // nothing is removed there. It does, so nothing is copied either.
        for id in ["clipboard:1", "dictation:1"] {
            for came in [same(), newer()] {
                assert_eq!(held("delete", came.clone(), |s, _| s.select(id)), [], "{id}");
                for key in ["delete", "ctrl-e", "enter"] {
                    let went = |s: &mut Shown, o: &mut Opening| {
                        s.select(id);
                        o.forget();
                    };
                    assert_eq!(held(key, came.clone(), went), [], "{key} {id}");
                }
            }
        }
        // It closed meanwhile, and what came then is for nobody.
        assert_eq!(held("enter", same(), |_, o| o.hide()), []);
    }

    /// Whatever is copied while the window is hidden, nothing is read for it; as
    /// it shows, everything is.
    #[test]
    fn a_hidden_window_reads_nothing_until_it_shows() {
        let mut o = Opening::default();
        assert!(!o.reads_news() && !o.is_shown());
        for _ in 0..2 {
            o = Opening::begun();
            assert!(!o.reads_news());
            assert_eq!(o.show(), [Source::Clipboard, Source::Dictation]);
            assert!(o.reads_news());
            Opening::PARTS.into_iter().for_each(|p| o.came(p));
            assert!(o.reads_news() && o.is_over());
            o.hide();
            assert!(!o.reads_news());
        }
    }

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Both lists on disk, in folders of the test's, and three entries in each.
    struct Lists {
        copies: Collection<Copies>,
        said: Collection<dictations::Dictations>,
        t: Temp,
    }

    impl Lists {
        fn new(name: &str) -> Lists {
            let t = Temp(std::env::temp_dir().join(format!("drawer-test-one-history-{name}-{}", std::process::id())));
            let _ = std::fs::remove_dir_all(&t.0);
            let mut lists = Lists::open(t);
            for text in ["a", "b", "c"] {
                lists.copy(text, None);
                lists.dictate(text, None);
            }
            lists
        }

        fn open(t: Temp) -> Lists {
            let copies = Collection::open(t.0.join("clipboard"), Copies).unwrap();
            let said = Collection::open(t.0.join("dictation"), dictations::Dictations).unwrap();
            Lists { copies, said, t }
        }

        /// Drawer was closed and started again.
        fn again(self) -> Lists {
            let Lists { copies, said, t } = self;
            drop((copies, said));
            Lists::open(t)
        }

        fn copy(&mut self, text: &str, limit: Option<usize>) {
            self.copies.copied(Copied::Text { text: text.into(), html: None, rtf: None }, "Zed".into(), limit).outcome.whole().unwrap();
        }

        fn dictate(&mut self, text: &str, limit: Option<usize>) {
            let new = dictation(&self.said.new_id(), 1, text);
            self.said.recorded(new, limit).outcome.whole().unwrap();
        }

        /// As the window reads them.
        fn read(&self, s: &mut Snapshot) {
            s.copies(clips::read(&self.t.0.join("clipboard")));
            s.dictations(dictations::read(&self.t.0.join("dictation")));
        }
    }

    #[test]
    fn what_is_kept_stays_after_a_restart_trimming_and_clear() {
        let mut lists = Lists::new("kept");
        let (pin, keep) = (lists.copies.entries()[1].id.clone(), lists.said.entries()[2].id.clone());
        Copies::run(&mut lists.copies, Edit::Pin, &pin).outcome.whole().unwrap();
        lists.said.keep(&keep, true).outcome.whole().unwrap();
        let (pin, keep) = (Source::Clipboard.row_id(&pin), Source::Dictation.row_id(&keep));

        let mut lists = lists.again();
        let mut s = Snapshot::default();
        lists.read(&mut s);
        let mut s = Shown::new(s, Filter::Kept);
        assert_eq!(s.shown(), [pin.as_str(), &keep]);
        s.filter(Filter::All);
        s.select(&keep);
        // Both lists are at their limits, and the kept ones aren't in the way.
        lists.dictate("d", Some(1));
        lists.copy("d", Some(1));
        lists.read(&mut s.snapshot);
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.list.len()), (keep.as_str(), 4));

        // Clear, of each list, in Settings.
        let gone = lists.copies.clear().outcome.whole().unwrap();
        assert_eq!((gone.gone, gone.kept), (1, 1));
        lists.read(&mut s.snapshot);
        s.read(Change::Refresh);
        assert_eq!((s.on(), s.list.len()), (keep.as_str(), 3));
        lists.said.clear().outcome.whole().unwrap();
        let lists = lists.again();
        lists.read(&mut s.snapshot);
        s.read(Change::Refresh);
        let mut left = s.shown();
        left.sort();
        assert_eq!((s.on(), left), (keep.as_str(), vec![pin.as_str(), &keep]));
    }

    /// The text of a dictation goes on the clipboard, which is watched for copies.
    #[test]
    fn a_dictation_is_there_once_and_the_same_text_copied_is_another() {
        use crate::platform::fake;
        for saved in [true, false] {
            let mut lists = Lists::new(&format!("once-{saved}"));
            if saved {
                lists.dictate("Send it.", None);
            }
            crate::dictation::session::pasted("Send it.", saved);
            assert_eq!(fake::text().as_deref(), Some("Send it."));
            crate::clipboard::notice(&mut lists.copies, "Zed");
            let mut s = Snapshot::default();
            lists.read(&mut s);
            let mut s = Shown::new(s, Filter::All);
            s.query = "send it.";
            for (filter, rows) in [(Filter::All, 1), (Filter::Dictations, 1), (Filter::Text, usize::from(!saved))] {
                s.filter(filter);
                assert_eq!(s.list.len(), rows, "{filter:?}, saved: {saved}");
            }
            if saved {
                // It goes by who put it there, never by what it says.
                fake::copies(fake::OTHER, "Send it.");
                crate::clipboard::notice(&mut lists.copies, "Zed");
                lists.read(&mut s.snapshot);
                s.filter(Filter::All);
                s.read(Change::Refresh);
                assert_eq!(s.list.len(), 2);
            }
        }
    }

    #[test]
    fn a_damaged_list_is_told_and_the_other_goes_on() {
        let mut lists = Lists::new("damaged");
        let mut s = Snapshot::default();
        lists.read(&mut s);
        let mut s = Shown::new(s, Filter::All);
        for (folder, says) in [("dictation", "Could not read the dictations"), ("clipboard", "Could not read the copies")] {
            let file = lists.t.0.join(folder).join("history.jsonl");
            let whole = std::fs::read(&file).unwrap();
            std::fs::write(&file, "not a list").unwrap();
            if folder == "dictation" {
                lists.copy("new", None);
            }
            lists.read(&mut s.snapshot);
            s.read(Change::Refresh);
            let why = s.snapshot.problem().unwrap();
            assert!(why.starts_with(says) && !why.contains(" · "), "{why}");
            // The one it couldn't read has the rows it had.
            assert_eq!(s.list.len(), 7);
            std::fs::write(&file, whole).unwrap();
        }
        lists.read(&mut s.snapshot);
        assert_eq!(s.snapshot.problem(), None);
    }
}
