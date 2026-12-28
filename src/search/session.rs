//! One search box and what it found, as its window sees it: which query is in
//! it, which one the rows are for, and an Enter that came before the right rows.
//! The search bar, the item picker of Settings and the list of files to convert
//! each have one.
//!
//! It draws nothing and waits for nothing. A window tells it what happened
//! ([`search`](Session::search), [`arrived`](Session::arrived),
//! [`enter`](Session::enter)) and does what the [`Step`] says. [`Asked::run`] is
//! the work in between, all of it on worker threads: opening the sources, asking
//! them, ordering, and looking up what may be picked.
//!
//! Which row is selected is the list's to know (`core::cursor`). It hears from
//! here whether rows are for another query than those before ([`Show::fresh`]), so
//! the selection starts over, and says here when the user chose one
//! ([`chose`](Session::chose)): Enter is for that one then.

use super::engine::{self, Answers, Outcome, Progress, Runner};
use super::item::{Item, Kinds};
use super::rank::{AsFound, Ranked, Ranker, Relevance};
use super::registry::Sources;
use super::source::Unanswered;
use crate::core::commands::{Act, Offer};
use crate::spotlight::bias::{self, Bias};
use futures::stream::{self, BoxStream};
use futures::StreamExt as _;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Which of the results a window has use for. The best of those are shown: one
/// that's refused leaves its place to the next.
#[derive(Clone, Copy)]
pub enum Eligible {
    All,
    /// What its source can bring back by its id, as a shortcut has to, of the ids
    /// that pass this. Looked up on a worker thread, as it reads the disk: from the
    /// best down, once each, until the list is full or the search is over.
    Lasting(fn(&str) -> bool),
}

/// What the sources are asked.
#[derive(Clone, Debug, Default, PartialEq)]
struct Question {
    text: String,
    /// Only files of these kinds, as they come ([`Session::browse`]).
    files: Option<Kinds>,
}

/// `W`: what was asked of the top result before it was there; the key's command,
/// say.
pub struct Session<W> {
    visible: usize,
    eligible: Eligible,
    /// Of the last search. What an earlier one finds is dropped, also if that was
    /// for the same text.
    id: u64,
    question: Question,
    cancel: Arc<AtomicBool>,
    searching: bool,
    /// Found, but some sources haven't answered and it may change yet.
    held: Option<Found>,
    enter: Option<W>,
    /// What the ranking goes by changed during this search.
    changed: bool,

    // Of the rows that are shown.
    shown_for: Question,
    /// A warning may be shown before any source has found a row.
    has_rows: bool,
    /// There may be more of them.
    partial: bool,
    sources: Sources,
    unanswered: Vec<Unanswered>,
    /// What would help is being done.
    mending: bool,
}

/// A search to do ([`Asked::run`]).
pub struct Asked {
    id: u64,
    question: Question,
    /// Something more may be typed.
    typing: bool,
    visible: usize,
    eligible: Eligible,
    cancel: Arc<AtomicBool>,
}

/// What a search has so far, ordered and ready to show.
pub struct Found {
    id: u64,
    sources: Sources,
    outcome: Outcome,
    progress: Progress,
    bias: Arc<Bias>,
}

/// The search that something was begun for that takes a while.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct For(u64);

/// Rows to put in place of the others.
pub struct Show {
    pub rows: Vec<Ranked>,
    /// They're for another query than those before: the first is selected.
    pub fresh: bool,
    /// Pins and nicknames as they were ordered by.
    pub bias: Arc<Bias>,
    /// Those changed meanwhile, so they're to be ordered once more ([`ranked`]).
    pub again: bool,
}

/// What the window does now: first `show`, then `act` on the selected row.
pub struct Step<W> {
    pub show: Option<Show>,
    pub act: Option<W>,
}

impl<W> Step<W> {
    fn nothing() -> Step<W> {
        Step { show: None, act: None }
    }
}

impl<W> Session<W> {
    /// `visible`: how many results are shown at most.
    pub fn new(visible: usize, eligible: Eligible) -> Session<W> {
        Session {
            visible,
            eligible,
            id: 0,
            question: Question::default(),
            cancel: Arc::default(),
            searching: false,
            held: None,
            enter: None,
            changed: false,
            shown_for: Question::default(),
            has_rows: false,
            partial: false,
            sources: Sources::default(),
            unanswered: Vec::new(),
            mending: false,
        }
    }

    // ------------------------------------------------------ what happened ----

    /// This is in the box now, or it's to be searched for once more. The one under
    /// way is over. With nothing in the box there's no search, and no rows.
    pub fn search(&mut self, text: String) -> (Step<W>, Option<Asked>) {
        self.ask(Question { text, files: None });
        if self.question.text.trim().is_empty() {
            let nothing = Found { id: self.id, sources: Sources::default(), outcome: Outcome::empty(), progress: Progress { show: true, quick: true, done: true }, bias: Arc::default() };
            return (self.show(nothing), None);
        }
        (Step::nothing(), Some(self.begin(true)))
    }

    /// The same for a window that lists files of some `kinds`: newest first, and
    /// with nothing in the box, too. `typing`: the text just changed, so more may
    /// come; else they're looked for at once.
    pub fn browse(&mut self, text: String, kinds: Kinds, typing: bool) -> Asked {
        self.ask(Question { text, files: Some(kinds) });
        self.begin(typing)
    }

    fn ask(&mut self, question: Question) {
        self.stop();
        self.question = question;
        self.changed = false;
    }

    fn begin(&mut self, typing: bool) -> Asked {
        self.searching = true;
        self.cancel = Arc::default();
        Asked { id: self.id, question: self.question.clone(), typing, visible: self.visible, eligible: self.eligible, cancel: self.cancel.clone() }
    }

    /// Shows what was found, or holds it until the slower sources answer.
    pub fn arrived(&mut self, found: Found) -> Step<W> {
        if found.id != self.id {
            return Step::nothing();
        }
        self.searching = !found.progress.done;
        // Enter needn't wait for the rest of it.
        if found.progress.replaces(&found.outcome) || (self.enter.is_some() && found.is_sure()) {
            return self.show(found);
        }
        self.held = Some(found);
        Step::nothing()
    }

    /// Enter, or another key that opens. The rows may still be for the query
    /// before this one: then it waits for the right ones, until the top one is
    /// plainly what was typed or there are no more to come. `chosen`: the user
    /// went to the selected row since typing, so it's that one that's meant.
    pub fn enter(&mut self, what: W, chosen: bool) -> Step<W> {
        // With no row, wait even if the warning is for the right query. Only
        // the final empty answer can send Enter to the repair button.
        if (chosen || !self.is_stale()) && (self.has_rows || !self.searching) {
            self.enter = None;
            return Step { show: None, act: Some(what) };
        }
        self.enter = Some(what);
        match self.held.take_if(|f| f.is_sure()) {
            Some(found) => self.show(found),
            None => Step::nothing(),
        }
    }

    /// The user went to a row, or to something else than opening the top result.
    pub fn chose(&mut self) {
        self.enter = None;
    }

    /// The window closed. Nothing more comes of the search, nor of an Enter.
    pub fn close(&mut self) {
        self.stop();
    }

    /// A pin, a nickname or a rank changed. What's found from now on may have been
    /// ordered before that.
    pub fn changed(&mut self) {
        self.changed = true;
    }

    /// Begins to do what would help the source that couldn't answer. Until
    /// [`mended`](Session::mended) it isn't offered again.
    pub fn mend(&mut self) -> Option<(Offer, For)> {
        let fix = self.fix().filter(|f| matches!(f.act, Act::Work(_))).cloned()?;
        self.mending = true;
        Some((fix, For(self.id)))
    }

    pub fn is_mending(&self) -> bool {
        self.mending
    }

    /// That's over, however it went. Whether it still matters: not once there was
    /// another search, whose Enter may be waiting, or the window closed.
    pub fn mended(&mut self, what: For) -> bool {
        self.mending = false;
        what == For(self.id)
    }

    // -------------------------------------------------------- how it stands ----

    /// What was last searched for.
    pub fn query(&self) -> &str {
        &self.question.text
    }

    /// What the rows are for.
    pub fn shown_for(&self) -> &str {
        &self.shown_for.text
    }

    /// Whether the rows are for another query than the one in the box, or for other
    /// kinds of files.
    pub fn is_stale(&self) -> bool {
        self.question != self.shown_for
    }

    /// Whether more is to come for what's in the box.
    pub fn is_searching(&self) -> bool {
        self.searching
    }

    /// Whether there are no more rows than those shown, if any was asked for.
    pub fn is_all(&self) -> bool {
        !self.partial && (self.shown_for.files.is_some() || !self.shown_for.text.trim().is_empty())
    }

    /// Those that found the rows shown. They open them, and offer what can be done
    /// with them.
    pub fn sources(&self) -> &Sources {
        &self.sources
    }

    /// Why some sources have nothing among the rows.
    pub fn says(&self) -> Vec<String> {
        self.unanswered.iter().map(|u| u.text.clone()).collect()
    }

    /// What would help one of those, for a button.
    pub fn fix(&self) -> Option<&Offer> {
        self.unanswered.iter().find_map(|u| u.fix.as_ref()).filter(|_| !self.mending)
    }

    fn stop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.id += 1;
        (self.held, self.enter, self.searching) = (None, None, false);
    }

    fn show(&mut self, found: Found) -> Step<W> {
        let ready = found.progress.done || found.is_sure();
        let fresh = self.is_stale();
        self.held = None;
        self.shown_for.clone_from(&self.question);
        self.has_rows = !found.outcome.items.is_empty();
        self.partial = !found.progress.done;
        self.sources = found.sources;
        self.unanswered = found.outcome.errors;
        let show = Show { rows: found.outcome.items, fresh, bias: found.bias, again: self.changed };
        Step { show: Some(show), act: if ready { self.enter.take() } else { None } }
    }
}

impl<W> Drop for Session<W> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Found {
    fn is_sure(&self) -> bool {
        engine::sure(&self.outcome.items)
    }
}

// ------------------------------------------------------- on worker threads ----

/// Where a search is, between what it finds.
enum Stage<R> {
    Begins(Box<dyn FnOnce() -> Sources + Send>),
    Runs(engine::Search<R>, Sources, LookedUp),
}

/// Whether an item was there, by its id. One that's gone, or on a drive that's
/// slow to say so, isn't looked up again as more is found.
type LookedUp = HashMap<String, bool>;

impl Asked {
    /// Does the search, and gives what there is each time that's more. `open` makes
    /// the sources, and may read files. It ends early once another search replaced
    /// this one, or if what this gives is dropped.
    pub fn run<R: Runner>(self, open: impl FnOnce() -> Sources + Send + 'static, bg: R) -> BoxStream<'static, Found> {
        let asked = Arc::new(self);
        let begins = Stage::Begins(Box::new(open));
        stream::unfold(begins, move |stage| bg.spawn(asked.clone().next(stage, bg.clone()))).boxed()
    }

    async fn next<R: Runner>(self: Arc<Self>, stage: Stage<R>, bg: R) -> Option<(Found, Stage<R>)> {
        let (mut search, sources, mut looked) = match stage {
            Stage::Begins(open) => {
                let sources = open();
                let search = |candidates| engine::Search::new(sources.clone(), self.question.text.clone(), candidates, self.cancel.clone(), bg);
                let search = match &self.question.files {
                    None => search(engine::candidates(self.visible)),
                    // They come in order, and only of those kinds: no more than are shown.
                    Some(kinds) => search(self.visible).browse(kinds.clone(), self.typing),
                };
                (search, sources, LookedUp::new())
            }
            Stage::Runs(search, sources, looked) => (search, sources, looked),
        };
        loop {
            let progress = search.next().await?;
            // The quick ones may have what Enter waits for.
            if !progress.show && !progress.quick {
                continue;
            }
            let mut outcome = self.best(&search.answers, &sources, &mut looked);
            outcome.errors.extend(search.failed.iter().cloned());
            if self.cancel.load(Ordering::Relaxed) {
                return None;
            }
            if !outcome.errors.is_empty() && progress.replaces(&outcome) {
                crate::log!("search: {} sources couldn't answer", outcome.errors.len());
            }
            // They're ordered by it.
            let found = Found { id: self.id, sources: sources.clone(), outcome, progress, bias: bias::current() };
            return Some((found, Stage::Runs(search, sources, looked)));
        }
    }

    /// The best of what the sources answered so far that can be used.
    fn best(&self, answered: &Answers, sources: &Sources, looked: &mut LookedUp) -> Outcome {
        let looked = RefCell::new(looked);
        let kinds = self.question.files.as_ref();
        let is_one = |i: &Item| kinds.is_none_or(|kinds| sources.preview(i).is_some_and(|f| !f.is_dir && kinds.has(&f.path)));
        let wanted = |i: &Item| match self.eligible {
            _ if !is_one(i) => false,
            Eligible::All => true,
            Eligible::Lasting(accept) => {
                if self.cancel.load(Ordering::Relaxed) || !accept(&i.id) {
                    return false;
                }
                *looked.borrow_mut().entry(i.id.clone()).or_insert_with(|| sources.is_lasting(i))
            }
        };
        let ranker: &dyn Ranker = if kinds.is_some() { &AsFound } else { &Relevance };
        engine::merge(&self.question.text, answered.iter().flatten(), sources, ranker, self.visible, wanted)
    }
}

/// The rows in the order they have by now, and the pins and nicknames that go with
/// it. Reads files.
pub fn ranked(query: &str, mut rows: Vec<Ranked>) -> (Vec<Ranked>, Arc<Bias>) {
    Relevance.rank(query, &mut rows);
    (rows, bias::current())
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{Asked, Eligible, Found, Session, Show, Step};
    use crate::core::commands::{Act, After, Offer};
    use crate::core::cursor::{Cursor, Policy};
    use crate::search::fake::{commands, Clock, Fake};
    use crate::search::item::Kinds;
    use crate::search::registry::Sources;
    use crate::search::source::{Unanswered, Weight, OPEN};
    use futures::StreamExt as _;
    use std::sync::Arc;

    /// A window as the bar and the picker are: its list, and what it opened.
    struct Window {
        clock: Clock,
        sources: Sources,
        session: Session<&'static str>,
        titles: Vec<String>,
        cursor: Cursor<String>,
        /// The time, the key, and what it was for.
        opened: Vec<(u64, &'static str, Option<String>)>,
        /// Each time there were other rows: when, and which.
        shown: Vec<(u64, Vec<String>)>,
    }

    impl Window {
        fn new(clock: &Clock, sources: Vec<Fake>) -> Window {
            Window::with(clock, sources, Session::new(9, Eligible::All))
        }

        fn with(clock: &Clock, sources: Vec<Fake>, session: Session<&'static str>) -> Window {
            let sources = Sources::new(sources.into_iter().map(|f| f.on(clock).source()));
            Window { clock: clock.clone(), sources, session, titles: vec![], cursor: Cursor::new(Policy::Follow), opened: vec![], shown: vec![] }
        }

        fn step(&mut self, Step { show, act }: Step<&'static str>) {
            if let Some(Show { rows, fresh, .. }) = show {
                self.titles = rows.iter().map(|r| r.title.clone()).collect();
                if fresh { self.cursor.reset(self.titles.clone(), None) } else { self.cursor.refresh(self.titles.clone()) }
                self.shown.push((self.clock.now(), self.titles.clone()));
            }
            if let Some(key) = act {
                self.opened.push((self.clock.now(), key, self.cursor.selected().cloned()));
            }
        }

        fn typed(&mut self, text: &str) -> Option<Asked> {
            let (step, asked) = self.session.search(text.into());
            self.step(step);
            if self.session.is_stale() {
                self.cursor.follow();
            }
            asked
        }

        fn enter(&mut self) {
            let step = self.session.enter("enter", self.cursor.moved());
            self.step(step);
        }

        fn down(&mut self) {
            self.cursor.move_by(1);
            self.session.chose();
        }

        /// All that a search finds, before the window hears of it.
        fn found(&self, asked: Option<Asked>) -> Vec<Found> {
            let sources = self.sources.clone();
            let mut found = asked.unwrap().run(move || sources, self.clock.clone());
            let clock = self.clock.clone();
            std::iter::from_fn(|| clock.run(found.next())).collect()
        }

        /// The search to its end, with something done after each time there's more.
        fn follow(&mut self, asked: Option<Asked>, mut then: impl FnMut(&mut Window)) {
            let sources = self.sources.clone();
            let mut found = asked.unwrap().run(move || sources, self.clock.clone());
            while let Some(f) = self.clock.clone().run(found.next()) {
                let step = self.session.arrived(f);
                self.step(step);
                then(self);
            }
        }

        fn search(&mut self, text: &str) {
            let asked = self.typed(text);
            self.follow(asked, |_| {});
        }
    }

    fn apps() -> Fake {
        Fake::new("apps").weight(Weight::Launch).finds(&["Notes"])
    }

    fn files() -> Fake {
        Fake::new("files").finds(&["notes.txt", "notes 2.txt"]).first(100, Some(&["notes.txt"])).takes(150)
    }

    /// One that can't answer, and what would help.
    fn down() -> Unanswered {
        let fix = Offer { meta: commands().find(OPEN).unwrap().meta, label: Some("Start it".into()), act: Act::Work(Arc::new(|| Ok(After::Changed))) };
        Unanswered { text: "It isn't running.".into(), fix: Some(fix) }
    }

    #[test]
    fn rows_are_shown_together_and_then_kept_up() {
        let mut w = Window::new(&Clock::default(), vec![apps(), files()]);
        let asked = w.typed("notes");
        assert!(w.session.is_searching() && w.session.is_stale() && !w.session.is_all());
        w.follow(asked, |w| assert_eq!(w.session.is_searching(), w.clock.now() < 350));
        // Held until both have something.
        assert_eq!(w.shown.iter().map(|(ms, rows)| (*ms, rows.len())).collect::<Vec<_>>(), [(130, 2), (350, 3)]);
        assert!(w.session.is_all() && !w.session.is_stale() && w.session.shown_for() == "notes");
        assert_eq!(w.session.sources().all().len(), 2);
    }

    #[test]
    fn with_nothing_typed_there_is_no_search_and_no_row() {
        let mut w = Window::new(&Clock::default(), vec![apps(), files().fails(down())]);
        w.search("notes");
        for nothing in ["", "  "] {
            assert!(w.typed(nothing).is_none());
            assert!(w.titles.is_empty() && !w.session.is_searching() && !w.session.is_all() && w.session.fix().is_none());
        }
        w.enter(); // nothing is selected, which the window has to say
        assert_eq!(w.opened, [(350, "enter", None)]);
    }

    /// Typed, changed, and typed again: the text alone doesn't tell them apart.
    #[test]
    fn an_earlier_search_for_the_same_text_never_shows() {
        let clock = Clock::default();
        let mut w = Window::new(&clock, vec![Fake::new("files").finds(&["notes old.txt"])]);
        let asked = w.typed("notes");
        let old = w.found(asked);
        assert!(!old.is_empty());
        w.typed("notes 2");
        w.sources = Sources::new([Fake::new("files").finds(&["notes new.txt"]).source()]);
        let asked = w.typed("notes");
        for found in old {
            let step = w.session.arrived(found);
            assert!(step.show.is_none() && step.act.is_none());
        }
        w.follow(asked, |_| {});
        assert_eq!(w.titles, ["notes new.txt"]);
    }

    #[test]
    fn a_search_that_was_replaced_ends() {
        for gone in [false, true] {
            let mut w = Window::new(&Clock::default(), vec![apps(), files()]);
            let asked = w.typed("notes").unwrap();
            let sources = w.sources.clone();
            let clock = w.clock.clone();
            let mut found = asked.run(move || sources, clock.clone());
            assert!(clock.run(found.next()).is_some());
            if gone { drop(w) } else { w.session.close() }
            assert!(clock.run(found.next()).is_none(), "{gone}");
        }
    }

    // ------------------------------------------------------------------ enter ----

    #[test]
    fn an_early_enter_opens_what_was_plainly_typed_once() {
        let mut w = Window::new(&Clock::default(), vec![apps(), files()]);
        let asked = w.typed("notes");
        w.enter();
        assert!(w.opened.is_empty());
        w.follow(asked, |_| {});
        assert_eq!(w.opened, [(30, "enter", Some("Notes".into()))]); // not waiting for the files
        // Pressed once they're there, but not shown.
        let mut w = Window::new(&Clock::default(), vec![apps(), files()]);
        let asked = w.typed("notes");
        let mut pressed = false;
        w.follow(asked, |w| {
            if !std::mem::replace(&mut pressed, true) {
                assert!(w.titles.is_empty());
                w.enter();
            }
        });
        assert_eq!(w.opened, [(30, "enter", Some("Notes".into()))]);
    }

    #[test]
    fn an_early_enter_waits_for_the_rest_if_it_is_not_sure() {
        let loose = || Fake::new("apps").weight(Weight::Launch).finds(&["Reporter"]);
        let mut w = Window::new(&Clock::default(), vec![loose(), Fake::new("files").finds(&["rpt"]).first(100, Some(&["x"])).takes(150)]);
        let asked = w.typed("rpt");
        w.enter();
        w.follow(asked, |_| {});
        assert_eq!(w.opened, [(350, "enter", Some("rpt".into()))]);
        // The rows are for what's in the box: at once.
        w.enter();
        assert_eq!(w.opened.len(), 2);
    }

    #[test]
    fn enter_on_an_empty_warning_waits_for_the_slow_source() {
        for titles in [&["notes.txt"][..], &[]] {
            let slow = Fake::new("files").first(500, None).finds(titles);
            let mut w = Window::new(&Clock::default(), vec![Fake::new("saved").fails(down()), slow]);
            let asked = w.typed("notes");
            let mut pressed = false;
            w.follow(asked, |w| {
                if !pressed && w.clock.now() == 400 {
                    assert!(w.titles.is_empty() && w.session.is_searching() && w.session.fix().is_some());
                    w.enter();
                    assert!(w.opened.is_empty());
                    pressed = true;
                }
            });
            assert!(pressed);
            assert_eq!(w.opened, [(530, "enter", titles.first().map(|s| s.to_string()))]);
        }
    }

    #[test]
    fn an_early_enter_is_forgotten_with_its_query_or_by_moving() {
        let mut w = Window::new(&Clock::default(), vec![apps(), files()]);
        w.typed("not");
        w.enter();
        w.search("notes"); // typed on
        assert!(w.opened.is_empty());
        let asked = w.typed("notes ");
        w.enter();
        w.down();
        w.follow(asked, |_| {});
        assert!(w.opened.is_empty());
    }

    #[test]
    fn nothing_opens_once_the_window_closed() {
        let mut w = Window::new(&Clock::default(), vec![apps(), files()]);
        let asked = w.typed("notes");
        w.enter();
        let sources = w.sources.clone();
        let mut found = asked.unwrap().run(move || sources, w.clock.clone());
        let first = w.clock.clone().run(found.next()).unwrap();
        w.session.close();
        let step = w.session.arrived(first);
        w.step(step);
        assert!(w.opened.is_empty() && w.shown.is_empty() && !w.session.is_searching());
        w.search("notes"); // it opens again
        assert!(w.opened.is_empty() && w.titles.len() == 3);
    }

    /// Of the rows of the query before: what the user sees selected is what opens,
    /// but only if they went there after typing.
    #[test]
    fn a_row_chosen_among_the_old_ones_opens_and_no_other() {
        let mut w = Window::new(&Clock::default(), vec![apps(), files()]);
        w.search("notes");
        w.down();
        let chosen = w.cursor.selected().cloned();
        w.typed("notes 2");
        w.enter(); // moved before typing: it's for the new ones
        assert!(w.opened.is_empty());
        w.down();
        w.cursor.move_by(-1);
        w.enter();
        assert_eq!(w.opened.iter().map(|o| o.2.clone()).collect::<Vec<_>>(), [chosen]);
    }

    // -------------------------------------------------------------- selection ----

    #[test]
    fn later_results_keep_the_row_the_user_went_to() {
        let mut w = Window::new(&Clock::default(), vec![apps(), files()]);
        let asked = w.typed("notes");
        w.follow(asked, |w| {
            if w.clock.now() == 130 {
                w.down();
            }
        });
        assert_eq!((w.titles.len(), w.cursor.selected().unwrap().as_str()), (3, "notes.txt"));
        // The same search again, as when the window opens, keeps it too.
        w.search("notes");
        assert_eq!(w.cursor.selected().unwrap(), "notes.txt");
        // Another query starts over.
        w.search("note");
        assert_eq!(w.cursor.index(), Some(0));
    }

    #[test]
    fn rows_found_before_a_pin_are_ordered_once_more() {
        let mut w = Window::new(&Clock::default(), vec![apps()]);
        let asked = w.typed("notes");
        let found = w.found(asked).pop().unwrap();
        w.session.changed();
        assert!(w.session.arrived(found).show.unwrap().again);
        let asked = w.typed("notes");
        let found = w.found(asked).pop().unwrap();
        assert!(!w.session.arrived(found).show.unwrap().again);
    }

    // ------------------------------------------------------------ eligibility ----

    fn picker(clock: &Clock, visible: usize, sources: Vec<Fake>) -> Window {
        Window::with(clock, sources, Session::new(visible, Eligible::Lasting(|id| !id.ends_with("5.txt"))))
    }

    /// Refusing the best ones makes room for the next.
    #[test]
    fn a_third_hit_is_shown_if_the_first_two_are_gone() {
        let all = ["note 1.txt", "note 2.txt", "note 3.txt"];
        let mut w = picker(&Clock::default(), 2, vec![Fake::new("files").finds(&all).only(&["note 3.txt"])]);
        w.search("note");
        assert_eq!(w.titles, ["note 3.txt"]);
        let mut w = picker(&Clock::default(), 2, vec![Fake::new("files").finds(&["note 5.txt", "note 6.txt", "note 7.txt", "note 8.txt"])]);
        w.search("note");
        assert_eq!(w.titles, ["note 6.txt", "note 7.txt"]);
    }

    /// All that a source was asked for are looked at, and each once, however often
    /// there's more.
    #[test]
    fn all_candidates_are_looked_up_until_the_list_is_full() {
        let titles: Vec<String> = (0..300).map(|i| format!("a{i:03}")).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        for (there, shown, asked) in [(vec!["a150"], 1, 300), (vec!["a299"], 1, 300), (titles.clone(), 50, 50)] {
            let fake = Fake::new("files").finds(&titles).only(&there).first(100, Some(&titles)).takes(100);
            let looked = fake.looked_up();
            let mut w = picker(&Clock::default(), 50, vec![fake, apps()]);
            w.search("a");
            assert_eq!((w.titles.iter().filter(|t| t.starts_with('a')).count(), looked.lock().unwrap().len()), (shown, asked), "{}", there[0]);
        }
    }

    /// They may be on a drive that's slow to say it's gone.
    #[test]
    fn nothing_is_looked_up_for_a_search_that_is_over() {
        let fake = Fake::new("files").finds(&["a1", "a2", "a3"]).only(&[]);
        let looked = fake.looked_up();
        let mut w = picker(&Clock::default(), 2, vec![fake]);
        let asked = w.typed("a").unwrap();
        w.session.close();
        let sources = w.sources.clone();
        let found = asked.best(&vec![Some(Ok(crate::search::fake::items("files", &["a1", "a2"])))], &sources, &mut Default::default());
        assert!(found.items.is_empty() && looked.lock().unwrap().is_empty());
    }

    // --------------------------------------------------------- lists of files ----

    fn texts() -> Kinds {
        Kinds::new(["txt", "md"])
    }

    /// In the order they come, whatever their names, and only files of the kinds
    /// that were asked for.
    #[test]
    fn with_nothing_typed_the_files_are_listed_as_they_come() {
        let listed = Fake::new("files").finds(&["z.txt", "folder", "a.png", "a.MD", "b.txt"]).browses().takes(150);
        let mut w = Window::new(&Clock::default(), vec![apps(), listed]);
        assert!(!w.session.is_stale());
        for (text, typing) in [("", false), ("a", true)] {
            let asked = w.session.browse(text.into(), texts(), typing);
            assert!(w.session.is_stale() && w.session.is_searching());
            w.follow(Some(asked), |_| {});
            assert_eq!(w.titles, ["z.txt", "a.MD", "b.txt"]);
            assert!(w.session.is_all() && !w.session.is_searching() && w.session.query() == text);
        }
        assert_eq!(w.shown.iter().map(|s| s.0).collect::<Vec<_>>(), [150, 150 + 120 + 150]);
        assert_eq!(w.clock.asked().iter().filter(|(_, what)| what != "files browse").count(), 0);
    }

    /// The text is the same, and yet the rows are for something else.
    #[test]
    fn enter_waits_for_the_files_of_another_kind() {
        let mut w = Window::new(&Clock::default(), vec![Fake::new("files").finds(&["a.txt", "b.png"]).browses().takes(50)]);
        let asked = w.session.browse(String::new(), texts(), false);
        w.follow(Some(asked), |_| {});
        let asked = w.session.browse(String::new(), Kinds::new(["png"]), false);
        w.cursor.follow();
        w.enter();
        assert!(w.opened.is_empty());
        w.follow(Some(asked), |_| {});
        assert_eq!(w.opened, [(100, "enter", Some("b.png".into()))]);
        // The same again, as when the window opens: those there are still right.
        w.session.browse(String::new(), Kinds::new(["png"]), false);
        assert!(!w.session.is_stale());
        w.enter();
        assert_eq!(w.opened.len(), 2);
    }

    #[test]
    fn a_list_that_was_replaced_never_shows() {
        let mut w = Window::new(&Clock::default(), vec![Fake::new("files").finds(&["a.txt", "b.png"]).browses()]);
        let asked = w.session.browse(String::new(), texts(), false);
        let old = w.found(Some(asked));
        w.session.browse(String::new(), Kinds::new(["png"]), false);
        assert!(!old.is_empty() && old.into_iter().all(|f| w.session.arrived(f).show.is_none()));
    }

    #[test]
    fn without_the_source_of_files_there_is_only_a_notice() {
        let mut w = Window::new(&Clock::default(), vec![apps(), Fake::new("files").browses().fails(down())]);
        let asked = w.session.browse(String::new(), texts(), false);
        w.follow(Some(asked), |_| {});
        assert!(w.titles.is_empty() && w.session.says() == ["It isn't running."] && w.session.fix().is_some());
    }

    // ------------------------------------------------------ what couldn't answer ----

    #[test]
    fn a_source_that_is_down_is_a_notice_and_no_row() {
        let mut w = Window::new(&Clock::default(), vec![apps(), Fake::new("files").fails(down()).first(100, None)]);
        w.search("notes");
        assert_eq!((w.titles.as_slice(), w.session.says()), (&["Notes".to_string()][..], vec!["It isn't running.".to_string()]));
        assert_eq!(w.session.fix().unwrap().label(), "Start it");
        w.search("notes 2"); // and it's told again
        assert!(w.session.fix().is_some());
    }

    /// It went away between its first answer and the whole one: its rows stay, and
    /// so does what it says.
    #[test]
    fn what_a_source_found_before_it_went_down_stays_with_the_notice() {
        let mut w = Window::new(&Clock::default(), vec![apps(), files().fails(down())]);
        w.search("notes");
        assert_eq!(w.titles.len(), 2);
        assert_eq!(w.session.says(), ["It isn't running."]);
        assert!(w.session.fix().is_some());
    }

    #[test]
    fn what_would_help_is_offered_once_and_ends_with_its_search() {
        let mut w = Window::new(&Clock::default(), vec![Fake::new("files").fails(down())]);
        w.search("notes");
        let (fix, what) = w.session.mend().unwrap();
        assert!(matches!(fix.act, Act::Work(_)));
        assert!(w.session.is_mending() && w.session.fix().is_none() && w.session.mend().is_none());
        assert!(w.session.mended(what)); // it failed, say: it's there to try again
        assert!(w.session.fix().is_some() && !w.session.is_mending());

        // Another query was typed meanwhile, and Enter pressed: that stays.
        let (_, what) = w.session.mend().unwrap();
        let asked = w.typed("notes 2");
        w.enter();
        assert!(!w.session.mended(what));
        w.follow(asked, |_| {});
        assert_eq!(w.opened.len(), 1);
        // Or the window closed, or the same was searched for again.
        for again in [false, true] {
            let (_, what) = w.session.mend().unwrap();
            if again { w.search("notes 2") } else { w.session.close() }
            assert!(!w.session.mended(what), "{again}");
        }
    }
}
