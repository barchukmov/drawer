//! Runs the sources on background tasks, says when there is enough to show,
//! merges what they found and has the ranker order it.
//!
//! Sources take from under a millisecond (apps) to most of a second (files).
//! Showing each as it came made the list jump, so a search holds its results
//! until every source has something, for `HOLD` at most. A slow source has a
//! cheaper `first` answer for that; the rest of its results join later.

use super::fuzzy::fuzzy;
use super::item::{Item, Query};
use super::rank::Ranker;
use super::source::Source;
use futures::stream::FuturesUnordered;
use futures::StreamExt as _;
use gpui_kit::{BackgroundExecutor, Task};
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

/// A slot per source, empty until it has something.
pub type Answers = Vec<Option<Result<Vec<Item>, String>>>;

enum Event {
    /// `HOLD` is over.
    TimeUp,
    /// A slow source's `first` answer.
    First(usize, Option<Vec<Item>>),
    Answer(usize, Result<Vec<Item>, String>),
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
pub struct Search {
    sources: Vec<Arc<dyn Source>>,
    quick: Vec<bool>,
    text: String,
    limit: usize,
    cancel: Arc<AtomicBool>,
    bg: BackgroundExecutor,
    running: FuturesUnordered<Task<Event>>,
    /// What the slow sources' `first` found.
    firsts: Vec<Vec<Item>>,
    settled: Option<Task<()>>,
    pub answers: Answers,
    started: bool,
    left: usize,
    time_up: bool,
}

impl Search {
    /// `cancel` turns true once a newer query has replaced this one.
    pub fn new(sources: Vec<Arc<dyn Source>>, text: String, limit: usize, cancel: Arc<AtomicBool>, bg: BackgroundExecutor) -> Search {
        let running = FuturesUnordered::new();
        let timer = bg.timer(HOLD);
        running.push(bg.spawn(async move {
            timer.await;
            Event::TimeUp
        }));
        Search {
            quick: sources.iter().map(|s| s.quick()).collect(),
            answers: sources.iter().map(|_| None).collect(),
            firsts: sources.iter().map(|_| Vec::new()).collect(),
            settled: Some(bg.timer(SETTLE)),
            left: sources.len(),
            sources,
            text,
            limit,
            cancel,
            bg,
            running,
            started: false,
            time_up: false,
        }
    }

    /// Waits for the next change. None once it's over or cancelled.
    pub async fn next(&mut self) -> Option<Progress> {
        if !self.started {
            self.started = true;
            self.bg.timer(DEBOUNCE).await;
            if self.cancel.load(Ordering::Relaxed) {
                return None;
            }
            for (i, src) in self.sources.iter().cloned().enumerate() {
                let query = Query { text: self.text.clone(), limit: self.limit };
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
                let settled = self.settled.take().filter(|_| found.is_some());
                if let Some(found) = found.filter(|f| !f.is_empty()) {
                    self.firsts[i] = found.clone();
                    let narrowed = self.answers[i].take().and_then(Result::ok).unwrap_or_default();
                    self.answers[i] = Some(Ok(join(found, narrowed)));
                }
                let (src, cancel) = (self.sources[i].clone(), self.cancel.clone());
                let query = Query { text: self.text.clone(), limit: self.limit };
                self.running.push(self.bg.spawn(async move {
                    if let Some(settled) = settled {
                        settled.await;
                    }
                    Event::Answer(i, src.search(&query, &cancel))
                }));
            }
            Event::Answer(i, answer) => {
                let first = std::mem::take(&mut self.firsts[i]);
                self.answers[i] = Some(match answer {
                    Ok(items) => Ok(join(items, first)),
                    Err(_) if !first.is_empty() => {
                        crate::log!("spotlight: file search returned partial results");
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

/// Whether the top result is plainly what was typed (its nickname, what a
/// pasted link is for, or an app,
/// action or saved text with a word starting that way), so Enter can open it without
/// waiting for the slower sources.
pub fn sure(query: &str, items: &[Item]) -> bool {
    let Some(top) = items.first() else { return false };
    let launches = matches!(top.source, super::sources::apps::NAME | crate::actions::SOURCE | crate::saved_texts::SOURCE);
    top.alias.is_some() || top.source == crate::base::refs::PATTERNS || launches && fuzzy(query.trim(), &top.title).is_some_and(|m| m.score >= SURE)
}

/// A word-start match or better: where `rank::app_priority` gives its all.
const SURE: f32 = 70.;

pub struct Outcome {
    pub items: Vec<Item>,
    /// One line per failed source.
    pub errors: Vec<String>,
}

/// Merges the sources answered so far, ranks, keeps the best `limit`.
pub fn merge<'a>(query: &str, answered: impl IntoIterator<Item = &'a Result<Vec<Item>, String>>, ranker: &dyn Ranker, limit: usize) -> Outcome {
    let mut out = Outcome { items: Vec::new(), errors: Vec::new() };
    for r in answered {
        match r {
            Ok(items) => out.items.extend(items.iter().cloned()),
            Err(e) => out.errors.push(e.clone()),
        }
    }
    ranker.rank(query, &mut out.items);
    out.items.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{progress, sure, Answers, Item, Outcome};
    use std::sync::Arc;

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
        let found = |n: usize| Outcome { items: (0..n).map(|i| Item::new("everything", "file", i.to_string(), "x".into(), String::new(), i, Arc::new(()))).collect(), errors: vec![] };
        let slow: Answers = vec![Some(Ok(vec![])), None];
        let time_up = progress(&slow, &[true, false], 1, true);
        assert!(!time_up.replaces(&found(0))); // no apps, files still to come
        assert!(time_up.replaces(&found(1)));
        let all: Answers = vec![Some(Ok(vec![])), Some(Ok(vec![]))];
        assert!(progress(&all, &[true, false], 0, false).replaces(&found(0))); // "No results"
    }

    #[test]
    fn enter_is_sure_of_what_was_typed() {
        let item = |source, title: &str| Item::new(source, "k", title.into(), title.into(), String::new(), 0, Arc::new(()));
        let app = |title| item("apps", title);
        assert!(sure("photoshop", &[app("Adobe Photoshop 2026")]));
        assert!(sure("zed ", &[app("Zed")]));
        assert!(!sure("rpt", &[app("Reporter")])); // a loose match
        assert!(!sure("notes", &[item("everything", "notes.txt")]));
        assert!(!sure("zed", &[]));
        let mut named = item("everything", "blender.exe");
        named.alias = Some(("Debug Blender".into(), vec![]));
        assert!(sure("debug", &[named]));
    }
}
