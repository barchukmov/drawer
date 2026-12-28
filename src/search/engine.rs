//! Runs the sources on background tasks, says when there is enough to show,
//! merges what they found and has the ranker order it.
//!
//! Sources take from under a millisecond (apps) to most of a second (files).
//! Showing each as it came made the list jump, so a search holds its results
//! until every source has something, for `HOLD` at most. A slow source has a
//! cheaper `first` answer for that; the rest of its results join later.

use super::item::{Item, Kinds, Query};
use super::rank::{Ranked, Ranker};
use super::registry::Sources;
use super::source::{Answer, Unanswered};
use futures::future::{BoxFuture, Shared};
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Wait for a pause in typing before searching.
const DEBOUNCE: Duration = Duration::from_millis(30);
/// The longest results are held for a slow source, from the last keystroke.
/// Everything's first answer takes ~200 ms, unless it's busy.
const HOLD: Duration = Duration::from_millis(400);
/// A slow source's whole search waits this long after the keystroke: once
/// asked, Everything can't be stopped, and would hold up the next one's.
const SETTLE: Duration = Duration::from_millis(200);
/// The pause before files are listed. There's no first answer that would give the
/// typing time to settle, so it's longer than [`DEBOUNCE`].
const BROWSE_PAUSE: Duration = Duration::from_millis(120);

/// A slot per source, empty until it has something.
pub type Answers = Vec<Option<Answer>>;

/// Where the sources run, and what the time is: GPUI's threads, or a test's.
pub trait Runner: Clone + Send + 'static {
    /// Begins it on a worker thread. If what this gives is dropped, it needn't
    /// be finished.
    fn spawn<T: Send + 'static>(&self, work: impl Future<Output = T> + Send + 'static) -> BoxFuture<'static, T>;
    /// Ready this long after now, the moment it's called.
    fn timer(&self, after: Duration) -> BoxFuture<'static, ()>;
}

impl Runner for gpui_kit::BackgroundExecutor {
    fn spawn<T: Send + 'static>(&self, work: impl Future<Output = T> + Send + 'static) -> BoxFuture<'static, T> {
        gpui_kit::BackgroundExecutor::spawn(self, work).boxed()
    }

    fn timer(&self, after: Duration) -> BoxFuture<'static, ()> {
        gpui_kit::BackgroundExecutor::timer(self, after).boxed()
    }
}

enum Event {
    /// `HOLD` is over.
    TimeUp,
    /// A slow source's `first` answer.
    First(usize, Option<Vec<Item>>),
    Answer(usize, Answer),
}

/// `more` added to `items`, except the ones already there.
fn join(mut items: Vec<Item>, more: Vec<Item>) -> Vec<Item> {
    let have: std::collections::HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
    items.extend(more.into_iter().filter(|i| !have.contains(&i.id)));
    items
}

/// Where a search is, each time something changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    /// Show what there is: every source has something, or time is up.
    pub show: bool,
    /// Every quick source has answered.
    pub quick: bool,
    /// Every source has given its real answer.
    pub done: bool,
}

/// `left`: sources whose real answer is still to come.
fn progress(answers: &Answers, quick: &[bool], left: usize, time_up: bool) -> Progress {
    Progress {
        show: time_up || answers.iter().all(Option::is_some),
        quick: answers.iter().zip(quick).all(|(a, quick)| a.is_some() || !quick),
        done: left == 0,
    }
}

impl Progress {
    /// Whether to put `found` in place of the rows shown now. Nothing found
    /// yet is no reason to blank them: only once every source is done.
    pub fn replaces(&self, found: &Outcome) -> bool {
        self.show && (self.done || !found.items.is_empty() || !found.errors.is_empty())
    }
}

/// One search, from the keystroke that asked for it.
pub struct Search<R> {
    sources: Sources,
    quick: Vec<bool>,
    text: String,
    /// Only files of these kinds are asked for ([`Source::browse`](super::source::Source::browse)).
    files: Option<Kinds>,
    /// Before anyone is asked: something more may be typed.
    pause: Duration,
    candidates: usize,
    cancel: Arc<AtomicBool>,
    bg: R,
    running: FuturesUnordered<BoxFuture<'static, Event>>,
    /// What the slow sources' `first` found.
    firsts: Vec<Vec<Item>>,
    /// Every slow source waits for this one moment, however soon it has its
    /// `first`.
    settled: Shared<BoxFuture<'static, ()>>,
    pub answers: Answers,
    /// Why those that have only their `first` answer among `answers` found no more.
    pub failed: Vec<Unanswered>,
    started: bool,
    left: usize,
    time_up: bool,
}

impl<R: Runner> Search<R> {
    /// `candidates`: how many each source may find ([`candidates`]). `cancel`
    /// turns true once a newer query has replaced this one.
    pub fn new(sources: Sources, text: String, candidates: usize, cancel: Arc<AtomicBool>, bg: R) -> Search<R> {
        let running = FuturesUnordered::new();
        let timer = bg.timer(HOLD);
        running.push(bg.spawn(async move {
            timer.await;
            Event::TimeUp
        }));
        Search {
            quick: sources.all().iter().map(|s| s.quick()).collect(),
            answers: sources.all().iter().map(|_| None).collect(),
            firsts: sources.all().iter().map(|_| Vec::new()).collect(),
            settled: bg.timer(SETTLE).shared(),
            left: sources.all().len(),
            failed: Vec::new(),
            sources,
            text,
            files: None,
            pause: DEBOUNCE,
            candidates,
            cancel,
            bg,
            running,
            started: false,
            time_up: false,
        }
    }

    /// The same for a list of files: each source that has any is asked once, as
    /// there's no quicker answer to show meanwhile. `typing`: there may be more to
    /// come.
    pub fn browse(self, files: Kinds, typing: bool) -> Search<R> {
        Search { files: Some(files), pause: if typing { BROWSE_PAUSE } else { Duration::ZERO }, ..self }
    }

    /// Waits for the next change. None once it's over or cancelled.
    pub async fn next(&mut self) -> Option<Progress> {
        if !self.started {
            self.started = true;
            self.bg.timer(self.pause).await;
            if self.cancel.load(Ordering::Relaxed) {
                return None;
            }
            for (i, src) in self.sources.all().iter().cloned().enumerate() {
                let query = Query { text: self.text.clone(), candidates: self.candidates };
                if let Some(files) = self.files.clone() {
                    let cancel = self.cancel.clone();
                    self.running.push(self.bg.spawn(async move { Event::Answer(i, src.browse(&query, &files, &cancel).unwrap_or_else(|| Ok(Vec::new()))) }));
                    continue;
                }
                // An earlier search narrowed down will do to show until the
                // real answer comes, unless nothing is left of it.
                self.answers[i] = src.provisional(&query).filter(|items| !items.is_empty()).map(Ok);
                let cancel = self.cancel.clone();
                self.running.push(self.bg.spawn(async move {
                    if src.quick() {
                        Event::Answer(i, src.search(&query, &cancel))
                    } else {
                        Event::First(i, src.first(&query, &cancel))
                    }
                }));
            }
        }
        if self.left == 0 {
            return None;
        }
        let next = self.running.next().await?;
        if self.cancel.load(Ordering::Relaxed) {
            return None;
        }
        match next {
            Event::TimeUp => self.time_up = true,
            Event::First(i, found) => {
                // Without one, `search` has the answer at hand: no waiting.
                let settled = found.is_some().then(|| self.settled.clone());
                if let Some(found) = found.filter(|f| !f.is_empty()) {
                    self.firsts[i] = found.clone();
                    let narrowed = self.answers[i].take().and_then(Result::ok).unwrap_or_default();
                    self.answers[i] = Some(Ok(join(found, narrowed)));
                }
                let (src, cancel) = (self.sources.all()[i].clone(), self.cancel.clone());
                let query = Query { text: self.text.clone(), candidates: self.candidates };
                self.running.push(self.bg.spawn(async move {
                    if let Some(settled) = settled {
                        settled.await;
                        // Something else was typed: `next` drops this one's.
                        if cancel.load(Ordering::Relaxed) {
                            return Event::Answer(i, Ok(Vec::new()));
                        }
                    }
                    Event::Answer(i, src.search(&query, &cancel))
                }));
            }
            Event::Answer(i, answer) => {
                let first = std::mem::take(&mut self.firsts[i]);
                self.answers[i] = Some(match answer {
                    Ok(items) => Ok(join(items, first)),
                    Err(e) if !first.is_empty() => {
                        crate::log!("search: a source returned partial results");
                        self.failed.push(e);
                        Ok(first)
                    }
                    Err(e) => Err(e),
                });
                self.left -= 1;
            }
        }
        Some(progress(&self.answers, &self.quick, self.left, self.time_up))
    }
}

/// How many candidates to ask each source for, to show this many. Some may be
/// refused, and the ranker may put a source's fiftieth first.
pub const fn candidates(visible: usize) -> usize {
    let some = visible * 6;
    if some > 300 { some } else { 300 }
}

/// Whether the top result is plainly what was typed, so Enter can open it without
/// waiting for the slower sources.
pub fn sure(items: &[Ranked]) -> bool {
    items.first().is_some_and(Ranked::is_sure)
}

pub struct Outcome {
    pub items: Vec<Ranked>,
    /// One per source with nothing to say.
    pub errors: Vec<Unanswered>,
}

impl Outcome {
    /// Of a search for nothing.
    pub fn empty() -> Outcome {
        Outcome { items: Vec::new(), errors: Vec::new() }
    }
}

/// Merges the sources answered so far, ranks all of it, and keeps the best
/// `visible` that are `wanted`. That's asked from the best down, only until there
/// are enough, so it may look an item up: then this is for a worker thread.
pub fn merge<'a>(query: &str, answered: impl IntoIterator<Item = &'a Answer>, sources: &Sources, ranker: &dyn Ranker, visible: usize, wanted: impl Fn(&Item) -> bool) -> Outcome {
    let mut found: Vec<Ranked> = Vec::new();
    let mut errors = Vec::new();
    for r in answered {
        match r {
            Ok(items) => found.extend(items.iter().map(|i| Ranked::new(i.clone(), sources.weight(i)))),
            Err(e) => errors.push(e.clone()),
        }
    }
    ranker.rank(query, &mut found);
    Outcome { items: found.into_iter().filter(|r| wanted(&r.item)).take(visible).collect(), errors }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{candidates, merge, progress, sure, Answer, Answers, Outcome, Progress, Search};
    use crate::search::fake::{item, items, Clock, Fake};
    use crate::search::item::{Item, Kinds, SourceName};
    use crate::search::rank::{Ranked, Ranker as _, Relevance};
    use crate::search::registry::{Registry, Sources};
    use crate::search::source::Weight;
    use crate::settings::Settings;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn says(found: &Outcome) -> Vec<&str> {
        found.errors.iter().map(|e| e.text.as_str()).collect()
    }

    #[test]
    fn results_are_held_for_the_slow_source() {
        let quick = [true, true, false];
        let none: Answers = vec![None, None, None];
        assert!(!progress(&none, &quick, 3, false).show);
        let apps_only: Answers = vec![Some(Ok(vec![])), Some(Ok(vec![])), None];
        let p = progress(&apps_only, &quick, 1, false);
        assert!(!p.show && p.quick && !p.done);
        // Time's up: show what there is, files can still follow.
        let p = progress(&apps_only, &quick, 1, true);
        assert!(p.show && !p.done);
        // All have something, one only provisionally; a failure counts too.
        let all: Answers = vec![Some(Ok(vec![])), Some(Ok(vec![])), Some(Err("busy".into()))];
        assert!(progress(&all, &quick, 1, false).show);
        assert!(progress(&all, &quick, 0, false).done);
    }

    #[test]
    fn rows_stay_until_there_are_others() {
        let found = |n: usize| Outcome { items: (0..n).map(|i| item("files", &i.to_string()).into()).collect(), errors: vec![] };
        let slow: Answers = vec![Some(Ok(vec![])), None];
        let time_up = progress(&slow, &[true, false], 1, true);
        assert!(!time_up.replaces(&found(0))); // no apps, files still to come
        assert!(time_up.replaces(&found(1)));
        let all: Answers = vec![Some(Ok(vec![])), Some(Ok(vec![]))];
        assert!(progress(&all, &[true, false], 0, false).replaces(&found(0))); // "No results"
    }

    #[test]
    fn enter_is_sure_of_what_was_typed() {
        let sure_of = |query, title: &str, weight| {
            let mut rows = vec![Ranked::new(item("s", title), weight)];
            Relevance.rank(query, &mut rows);
            sure(&rows)
        };
        assert!(sure_of("photoshop", "Adobe Photoshop 2026", Weight::Launch));
        assert!(sure_of("zed ", "Zed", Weight::Launch));
        assert!(!sure_of("rpt", "Reporter", Weight::Launch)); // a loose match
        assert!(!sure_of("notes", "notes.txt", Weight::Ordinary));
        assert!(sure_of("https://a.b", "Download", Weight::Exact));
        assert!(!sure(&[]));
        let named = Ranked { alias: Some(("Debug Blender".into(), vec![])), ..item("files", "blender.exe").into() };
        assert!(sure(&[named.clone()]));
        assert!(!sure(&[item("files", "x").into(), named])); // only the first counts
    }

    fn sources<const N: usize>(all: [Fake; N]) -> Sources {
        Sources::new(all.map(Fake::source))
    }

    fn titles(found: &Outcome) -> Vec<&str> {
        found.items.iter().map(|r| r.title.as_str()).collect()
    }

    fn all_of(query: &str, sources: &Sources, visible: usize, wanted: impl Fn(&Item) -> bool) -> Outcome {
        let clock = Clock::default();
        let search = Search::new(sources.clone(), query.into(), candidates(visible), Arc::default(), clock.clone());
        let mut last = Outcome::empty();
        clock.follow(search, |_, _, answers| last = merge(query, answers.iter().flatten(), sources, &Relevance, visible, &wanted));
        last
    }

    #[test]
    fn a_source_is_asked_for_more_than_is_shown() {
        assert_eq!([2, 9, 50, 80].map(candidates), [300, 300, 300, 480]);
        let many: Vec<String> = (0..500).map(|i| format!("note {i:03}")).collect();
        let many = sources([Fake::new("files").finds(&many.iter().map(String::as_str).collect::<Vec<_>>())]);
        let mut found = Vec::new();
        let clock = Clock::default();
        clock.follow(Search::new(many.clone(), "note".into(), candidates(9), Arc::default(), clock.clone()), |_, _, a| found = a.clone());
        assert_eq!(found[0].as_ref().unwrap().as_ref().ok().unwrap().len(), 300);
        assert_eq!(all_of("note", &many, 9, |_| true).items.len(), 9);
    }

    /// Refusing the best ones makes room for the next, not a shorter list.
    #[test]
    fn what_is_not_wanted_takes_no_place() {
        let s = sources([Fake::new("files").finds(&["note 1", "note 2", "note 3", "note 4", "note 5"])]);
        assert_eq!(titles(&all_of("note", &s, 2, |_| true)), ["note 1", "note 2"]);
        assert_eq!(titles(&all_of("note", &s, 2, |i| !["note 1", "note 2"].contains(&i.title.as_str()))), ["note 3", "note 4"]);
        // And it's asked of no more than it takes.
        let asked = std::cell::Cell::new(0);
        all_of("", &sources([]), 2, |_| true);
        let answer: [Answer; 1] = [Ok(items("files", &["note 1", "note 2", "note 3", "note 4"]))];
        merge("note", &answer, &s, &Relevance, 2, |_| {
            asked.set(asked.get() + 1);
            true
        });
        assert_eq!(asked.get(), 2);
    }

    /// The ranker sees all of them: a source's last may be the best.
    #[test]
    fn the_best_is_picked_from_all_that_was_found() {
        let mut titles_in = vec!["a note of sorts"; 60];
        titles_in.push("note");
        let all: Vec<String> = titles_in.iter().enumerate().map(|(i, t)| if *t == "note" { t.to_string() } else { format!("{t} {i}") }).collect();
        let s = sources([Fake::new("files").finds(&all.iter().map(String::as_str).collect::<Vec<_>>())]);
        assert_eq!(titles(&all_of("note", &s, 2, |_| true))[0], "note");
    }

    #[test]
    fn a_failure_is_told_beside_the_results() {
        let s = sources([Fake::new("files").fails("It isn't running."), Fake::new("apps").weight(Weight::Launch).finds(&["Notes"])]);
        let found = all_of("not running", &s, 9, |_| true);
        assert_eq!(says(&found), ["It isn't running."]);
        assert_eq!(titles(&found), ["Notes"]); // no row says it, whatever is typed
        assert!(found.errors[0].fix.is_none());
    }

    /// The owner's weight goes with an item, whoever brought it.
    #[test]
    fn an_item_weighs_what_its_owner_does() {
        let s = sources([Fake::new("apps").weight(Weight::Launch).finds(&["Zed"]), Fake::new("files").finds(&["zed"])]);
        let brought: Answer = Ok(vec![Item { cached: true, ..item("apps", "Zed") }, item("files", "zed"), item("gone", "zed")]);
        let found = merge("zed", [&brought], &s, &Relevance, 9, |_| true);
        assert_eq!(found.items.iter().map(|r| (&*r.source, r.weight)).collect::<Vec<_>>(), [("apps", Weight::Launch), ("files", Weight::Ordinary), ("gone", Weight::Ordinary)]);
        assert!(sure(&found.items));
    }

    // ----------------------------------------------------------- lists of files ----

    /// Everyone has files here, and the source of files only is asked for them,
    /// once: at once, or when the typing has paused.
    #[test]
    fn files_are_asked_of_those_that_have_some() {
        for (typing, at_ms) in [(false, 0), (true, 120)] {
            let clock = Clock::default();
            let all = [apps().on(&clock), files().browses().provisional(&["notes old.txt"]).first(100, Some(&["x"])).takes(150).on(&clock)];
            let search = Search::new(sources(all), "notes".into(), 9, Arc::default(), clock.clone()).browse(Kinds::new(["txt"]), typing);
            let mut found = Vec::new();
            clock.follow(search, |ms, p, answers| found.push((ms, p.done, answers.iter().flatten().flatten().flatten().count())));
            assert_eq!(asked(&clock), [at(at_ms, "files browse")]);
            assert_eq!((found.first().unwrap().2, *found.last().unwrap()), (0, (at_ms + 150, true, 2)));
        }
    }

    #[test]
    fn a_list_of_files_replaced_within_the_pause_never_starts() {
        let (clock, cancel) = (Clock::default(), Arc::new(AtomicBool::new(false)));
        let search = Search::new(sources([files().browses().on(&clock)]), "n".into(), 9, cancel.clone(), clock.clone()).browse(Kinds::new(["txt"]), true);
        clock.at(119, move || cancel.store(true, Ordering::Relaxed));
        clock.follow(search, |_, _, _| panic!());
        assert!(asked(&clock).is_empty());
    }

    // -------------------------------------------------------- which there are ----

    #[test]
    fn a_source_may_be_registered_while_it_runs() {
        let r = Registry::default();
        r.register(|_| Fake::new("one").finds(&["note one"]).source());
        let before = r.open(&Settings::default());
        for n in 2..4 {
            r.register(move |_| Fake::new(&format!("made up {n}")).finds(&[&format!("note {n}")]).source());
        }
        assert_eq!(before.all().len(), 1); // a search under way keeps its own
        let now = r.open(&Settings::default());
        let found = all_of("note", &now, 9, |_| true);
        assert_eq!(found.items.len(), 3);
        for row in &found.items {
            assert_eq!(now.of(row).unwrap().name(), &*row.source);
            assert!(now.is_lasting(row));
        }
        assert!(before.of(&found.items.iter().find(|r| *r.source == *"made up 3").unwrap().item).is_none());
        assert_eq!(SourceName::from("one"), SourceName::from(&String::from("one")));
    }

    #[test]
    fn what_takes_long_is_begun_before_the_first_search() {
        static BEGUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let r = Registry::default();
        r.before_search(|| _ = BEGUN.fetch_add(1, Ordering::Relaxed));
        assert_eq!(BEGUN.load(Ordering::Relaxed), 0);
        r.prepare_search();
        assert_eq!(BEGUN.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn of_two_with_one_name_the_first_counts() {
        let s = sources([Fake::new("a").finds(&["first"]), Fake::new("a").finds(&["second"]), Fake::new("b")]);
        assert_eq!(s.all().len(), 2);
        assert!(s.is_lasting(&item("a", "first")) && !s.is_lasting(&item("a", "second")));
        assert_eq!(s.after(Fake::new("c").source()).all().iter().map(|s| s.name().to_string()).collect::<Vec<_>>(), ["c", "a", "b"]);
    }

    // ----------------------------------------------------------------- timing ----
    //
    // On a clock of their own (`fake::Clock`), so these times are exact and a
    // busy computer can't fail them.

    /// What was shown, and when: the time, how far it was, and the titles.
    type Shown = Vec<(u64, Progress, Vec<String>)>;

    fn timed(query: &str, clock: &Clock, all: Vec<Fake>) -> Shown {
        let s = Sources::new(all.into_iter().map(|f| f.on(clock).source()));
        let search = Search::new(s.clone(), query.into(), 300, Arc::default(), clock.clone());
        let mut shown = Vec::new();
        clock.follow(search, |ms, p, answers| {
            let found = merge(query, answers.iter().flatten(), &s, &Relevance, 9, |_| true);
            shown.push((ms, p, titles(&found).into_iter().map(String::from).collect()));
        });
        shown
    }

    /// The first time there's something to show.
    fn first_shown(shown: &Shown) -> (u64, &[String]) {
        let (ms, _, titles) = shown.iter().find(|(_, p, _)| p.show).unwrap();
        (*ms, titles)
    }

    fn asked(clock: &Clock) -> Vec<(u64, String)> {
        clock.asked()
    }

    fn at(ms: u64, what: &str) -> (u64, String) {
        (ms, what.into())
    }

    fn apps() -> Fake {
        Fake::new("apps").weight(Weight::Launch).finds(&["Notes"])
    }

    fn files() -> Fake {
        Fake::new("files").finds(&["notes.txt", "notes 2.txt"])
    }

    #[test]
    fn a_search_replaced_within_the_pause_never_starts() {
        for (replaced, starts) in [(0, false), (29, false), (31, true)] {
            let (clock, cancel) = (Clock::default(), Arc::new(AtomicBool::new(false)));
            let s = Sources::new([apps().on(&clock).takes(10).source(), files().on(&clock).first(100, None).source()]);
            let search = Search::new(s, "notes".into(), 300, cancel.clone(), clock.clone());
            clock.at(replaced, move || cancel.store(true, Ordering::Relaxed));
            let mut steps = 0;
            clock.follow(search, |_, _, _| steps += 1);
            assert_eq!(steps, 0, "{replaced}"); // and one under way shows nothing more
            assert_eq!(asked(&clock), if starts { vec![at(30, "apps all"), at(30, "files first")] } else { vec![] }, "{replaced}");
        }
    }

    #[test]
    fn results_wait_until_every_source_has_some() {
        let clock = Clock::default();
        let shown = timed("notes", &clock, vec![apps(), files().first(100, Some(&["notes.txt"])).takes(150)]);
        assert_eq!(first_shown(&shown), (130, &["Notes".to_string(), "notes.txt".into()][..]));
        assert!(shown[0].1.quick && !shown[0].1.show && shown[0].0 == 30);
        let (end, last, titles) = shown.last().unwrap();
        assert!(last.done && *end == 350 && titles.len() == 3);
    }

    #[test]
    fn they_wait_for_400_ms_at_most() {
        let clock = Clock::default();
        let shown = timed("notes", &clock, vec![apps(), files().first(900, Some(&["notes.txt"])).takes(150)]);
        let (ms, p, titles) = shown.iter().find(|s| s.1.show).unwrap();
        assert_eq!((*ms, p.done, titles.as_slice()), (400, false, &["Notes".to_string()][..]));
        assert_eq!(shown.last().unwrap().0, 30 + 900 + 150);
    }

    /// Nobody is asked for everything until the typing has settled.
    #[test]
    fn the_whole_search_of_a_slow_source_waits_until_200_ms() {
        for (first, whole) in [(70, 200), (100, 200), (170, 200), (250, 280)] {
            let clock = Clock::default();
            timed("notes", &clock, vec![files().first(first, Some(&["notes.txt"])).takes(150)]);
            assert_eq!(asked(&clock), [at(30, "files first"), at(whole, "files all")], "{first}");
        }
        // It found nothing: that's an answer too, and the rest still waits.
        let clock = Clock::default();
        let shown = timed("notes", &clock, vec![files().first(50, Some(&[])).takes(150)]);
        assert_eq!(asked(&clock)[1], at(200, "files all"));
        assert_eq!(first_shown(&shown).0, 350);
    }

    /// Whichever is the first of them to have a `first`, and also when one hasn't
    /// any or is later than that.
    #[test]
    fn every_slow_source_waits_until_200_ms() {
        let slow = |name: &str, first: u64, found: Option<&[&str]>| Fake::new(name).finds(&["notes"]).first(first, found).takes(50);
        let some = Some(&["notes"][..]);
        let clock = Clock::default();
        let shown = timed("notes", &clock, vec![slow("a", 40, some), slow("b", 70, some), slow("none", 20, None), slow("nothing", 90, Some(&[])), slow("late", 250, some)]);
        let whole: Vec<_> = asked(&clock).into_iter().filter(|(_, what)| what.ends_with(" all")).collect();
        assert_eq!(whole, [at(50, "none all"), at(200, "a all"), at(200, "b all"), at(200, "nothing all"), at(280, "late all")]);
        assert!(shown.last().unwrap().1.done);
        // Typed on before that: none of them was asked.
        let (clock, cancel) = (Clock::default(), Arc::new(AtomicBool::new(false)));
        let s = Sources::new([slow("a", 40, some), slow("b", 70, some)].map(|f| f.on(&clock).source()));
        let typed_on = cancel.clone();
        clock.at(199, move || typed_on.store(true, Ordering::Relaxed));
        clock.follow(Search::new(s, "notes".into(), 300, cancel, clock.clone()), |_, _, _| {});
        assert!(!asked(&clock).iter().any(|(_, what)| what.ends_with(" all")), "{:?}", asked(&clock));
    }

    #[test]
    fn without_a_first_answer_the_whole_search_follows_at_once() {
        let clock = Clock::default();
        let shown = timed("notes", &clock, vec![files().first(5, None).takes(10)]);
        assert_eq!(asked(&clock), [at(30, "files first"), at(35, "files all")]);
        assert_eq!(first_shown(&shown).0, 45);
    }

    #[test]
    fn a_provisional_answer_shows_until_the_real_one() {
        let clock = Clock::default();
        let shown = timed("notes", &clock, vec![apps(), files().provisional(&["notes old.txt"]).first(100, Some(&["notes.txt"])).takes(150)]);
        assert_eq!(first_shown(&shown), (30, &["Notes".to_string(), "notes old.txt".into()][..]));
        let (_, _, joined) = shown.iter().find(|s| s.0 == 130).unwrap();
        assert!(joined.iter().any(|t| t == "notes.txt") && joined.iter().any(|t| t == "notes old.txt"));
        assert!(!shown.last().unwrap().2.iter().any(|t| t == "notes old.txt"));
        // One with nothing in it isn't one.
        let clock = Clock::default();
        let shown = timed("notes", &clock, vec![apps(), files().provisional(&[]).first(100, Some(&["notes.txt"]))]);
        assert_eq!(first_shown(&shown).0, 130);
    }

    #[test]
    fn a_failure_after_the_first_answer_keeps_that_one() {
        let clock = Clock::default();
        let shown = timed("notes", &clock, vec![files().fails("busy").first(100, Some(&["notes.txt"])).takes(150)]);
        let (_, last, titles) = shown.last().unwrap();
        assert!(last.done && titles == &["notes.txt"]);
        // With nothing to keep, the failure is what it answers.
        let s = sources([Fake::new("files").fails("busy").first(100, Some(&[]))]);
        assert_eq!(says(&all_of("notes", &s, 9, |_| true)), ["busy"]);
    }

    /// When Enter may open the first row, by the list so far.
    #[test]
    fn enter_opens_a_sure_one_early_and_waits_with_the_rest() {
        let sure_at = |query: &str, title: &str| {
            let clock = Clock::default();
            let s = Sources::new([Fake::new("apps").weight(Weight::Launch).finds(&[title]).on(&clock).source(), files().first(100, Some(&["x"])).takes(150).on(&clock).source()]);
            let mut when = None;
            clock.follow(Search::new(s.clone(), query.into(), 300, Arc::default(), clock.clone()), |ms, p, answers| {
                let found = merge(query, answers.iter().flatten(), &s, &Relevance, 9, |_| true);
                if when.is_none() && p.quick && (p.done || sure(&found.items)) {
                    when = Some(ms);
                }
            });
            when.unwrap()
        };
        assert_eq!(sure_at("notes", "Notes"), 30);
        assert_eq!(sure_at("rpt", "Reporter"), 350);
    }
}
