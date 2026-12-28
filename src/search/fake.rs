//! For tests: sources that find what they're told to, and a clock that jumps to
//! the next thing that happens. So a test knows to the millisecond when a search
//! does what, however busy the computer is.

use super::engine::{Answers, Progress, Runner, Search};
use super::item::{Item, Kinds, Query};
use super::source::{Activation, Answer, Preview, Source, Unanswered, Weight, ADMIN, COPY_URL, OPEN, REVEAL};
use crate::core::commands::{Command, Does, Meta};
use crate::core::refs::Place;
use crate::core::registry::Registry;
use crate::platform::shell::LaunchOutcome;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use futures::FutureExt as _;
use std::future::Future;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

/// An item of a fake source. Its id is `<source>:<title>`.
pub fn item(source: &str, title: &str) -> Item {
    Item::new(source, format!("{source}:{title}"), title.into(), String::new(), 0, Arc::new(()))
}

pub fn items(source: &str, titles: &[&str]) -> Vec<Item> {
    titles.iter().enumerate().map(|(rank, title)| Item { source_rank: rank, ..item(source, title) }).collect()
}

/// The bar's commands that a source does.
pub fn commands() -> Registry {
    let r = Registry::default();
    for id in [OPEN, REVEAL, ADMIN, COPY_URL] {
        let meta = Meta { id: id.into(), title: id.into(), subtitle: String::new(), keywords: String::new(), icon: String::new(), default_key: None, place: Place::Search };
        r.register(Command { meta: Arc::new(meta), late: false, does: Does::Offered }).unwrap();
    }
    r
}

type At = (Duration, Box<dyn FnOnce() + Send>);

#[derive(Default)]
struct Time {
    now: Duration,
    /// What the work under way has taken so far.
    spent: Duration,
    waiting: Vec<At>,
    /// What the sources were asked, and when.
    asked: Vec<(u64, String)>,
}

#[derive(Clone, Default)]
pub struct Clock(Arc<Mutex<Time>>);

impl Clock {
    pub fn now(&self) -> u64 {
        self.0.lock().unwrap().now.as_millis() as u64
    }

    /// Has this happen at a time.
    pub fn at(&self, ms: u64, what: impl FnOnce() + Send + 'static) {
        self.0.lock().unwrap().waiting.push((Duration::from_millis(ms), Box::new(what)));
    }

    /// What the sources were asked: when, whose, and which question.
    pub fn asked(&self) -> Vec<(u64, String)> {
        self.0.lock().unwrap().asked.clone()
    }

    fn work(&self, what: String, takes: u64) {
        let mut t = self.0.lock().unwrap();
        let now = t.now.as_millis() as u64;
        t.asked.push((now, what));
        t.spent += Duration::from_millis(takes);
    }

    /// Goes on until it's done.
    pub fn run<T>(&self, work: impl Future<Output = T>) -> T {
        let mut work = std::pin::pin!(work);
        loop {
            if let Poll::Ready(done) = work.as_mut().poll(&mut Context::from_waker(futures::task::noop_waker_ref())) {
                return done;
            }
            let mut t = self.0.lock().unwrap();
            // The first of those that are next, in the order they were asked for.
            let next = (0..t.waiting.len()).min_by_key(|&i| t.waiting[i].0).expect("it waits for nothing");
            let (at, what) = t.waiting.remove(next);
            t.now = t.now.max(at);
            drop(t);
            what();
        }
    }

    /// The search to its end: when, how far it is and what it has.
    pub fn follow(&self, mut search: Search<Clock>, mut each: impl FnMut(u64, Progress, &Answers)) {
        while let Some(p) = self.run(search.next()) {
            each(self.now(), p, &search.answers);
        }
    }
}

impl Runner for Clock {
    fn spawn<T: Send + 'static>(&self, work: impl Future<Output = T> + Send + 'static) -> BoxFuture<'static, T> {
        let clock = self.clone();
        async move {
            let done = work.await;
            let spent = std::mem::take(&mut clock.0.lock().unwrap().spent);
            if !spent.is_zero() {
                clock.timer(spent).await;
            }
            done
        }
        .boxed()
    }

    fn timer(&self, after: Duration) -> BoxFuture<'static, ()> {
        let (send, wait) = oneshot::channel();
        let mut t = self.0.lock().unwrap();
        let at = t.now + after;
        t.waiting.push((at, Box::new(move || _ = send.send(()))));
        wait.map(drop).boxed()
    }
}

/// A source that takes no time and finds nothing, until told otherwise.
pub struct Fake {
    name: String,
    weight: Weight,
    clock: Clock,
    provisional: Option<Vec<Item>>,
    /// Of a slow one: how long it takes, and what it finds.
    first: Option<(u64, Option<Vec<Item>>)>,
    takes: u64,
    answer: Answer,
    /// What it finds are files, by their titles.
    browses: bool,
    /// What can be brought back by its id: only these, in place of all it finds.
    there: Option<Vec<String>>,
    /// Each time that was asked of it.
    looked_up: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    pub fn new(name: &str) -> Fake {
        Fake { name: name.into(), weight: Weight::Ordinary, clock: Clock::default(), provisional: None, first: None, takes: 0, answer: Ok(Vec::new()), browses: false, there: None, looked_up: Arc::default() }
    }

    pub fn on(self, clock: &Clock) -> Fake {
        Fake { clock: clock.clone(), ..self }
    }

    pub fn weight(self, weight: Weight) -> Fake {
        Fake { weight, ..self }
    }

    pub fn finds(self, titles: &[&str]) -> Fake {
        Fake { answer: Ok(items(&self.name, titles)), ..self }
    }

    /// These, as they are.
    pub fn has(self, items: Vec<Item>) -> Fake {
        Fake { answer: Ok(items), ..self }
    }

    pub fn fails(self, why: impl Into<Unanswered>) -> Fake {
        Fake { answer: Err(why.into()), ..self }
    }

    pub fn takes(self, ms: u64) -> Fake {
        Fake { takes: ms, ..self }
    }

    pub fn provisional(self, titles: &[&str]) -> Fake {
        Fake { provisional: Some(items(&self.name, titles)), ..self }
    }

    /// Makes it a slow one.
    pub fn first(self, ms: u64, titles: Option<&[&str]>) -> Fake {
        Fake { first: Some((ms, titles.map(|t| items(&self.name, t)))), ..self }
    }

    /// They're files, and it lists them. One without an extension is a folder.
    pub fn browses(self) -> Fake {
        Fake { browses: true, ..self }
    }

    /// Only these are still there.
    pub fn only(self, titles: &[&str]) -> Fake {
        Fake { there: Some(items(&self.name, titles).into_iter().map(|i| i.id).collect()), ..self }
    }

    /// The ids that are looked up, as they are.
    pub fn looked_up(&self) -> Arc<Mutex<Vec<String>>> {
        self.looked_up.clone()
    }

    pub fn source(self) -> Arc<dyn Source> {
        Arc::new(self)
    }

    /// Its best, no more than it's asked for.
    fn best(all: &[Item], query: &Query) -> Vec<Item> {
        all.iter().take(query.candidates).cloned().collect()
    }
}

impl Source for Fake {
    fn name(&self) -> &str {
        &self.name
    }

    fn search(&self, query: &Query, _: &AtomicBool) -> Answer {
        self.clock.work(format!("{} all", self.name), self.takes);
        self.answer.clone().map(|all| Fake::best(&all, query))
    }

    fn activate(&self, _: &Item, _: Activation) -> LaunchOutcome {
        LaunchOutcome::Opened
    }

    fn provisional(&self, _: &Query) -> Option<Vec<Item>> {
        self.provisional.clone()
    }

    fn first(&self, query: &Query, _: &AtomicBool) -> Option<Vec<Item>> {
        let (takes, found) = self.first.as_ref()?;
        self.clock.work(format!("{} first", self.name), *takes);
        found.as_ref().map(|all| Fake::best(all, query))
    }

    fn browse(&self, query: &Query, _: &Kinds, _: &AtomicBool) -> Option<Answer> {
        self.browses.then(|| {
            self.clock.work(format!("{} browse", self.name), self.takes);
            self.answer.clone().map(|all| Fake::best(&all, query))
        })
    }

    fn preview(&self, item: &Item) -> Option<Preview> {
        self.browses.then(|| Preview { path: item.title.clone().into(), is_dir: !item.title.contains('.'), modified: None, size: None })
    }

    fn quick(&self) -> bool {
        self.first.is_none()
    }

    fn weight(&self) -> Weight {
        self.weight
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        self.looked_up.lock().unwrap().push(id.into());
        if self.there.as_ref().is_some_and(|t| !t.iter().any(|t| t == id)) {
            return None;
        }
        self.answer.as_ref().ok()?.iter().find(|i| i.id == id).cloned()
    }
}
