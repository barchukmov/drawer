//! A thread that owns a collection. Everything about it is done there, in the
//! order it was asked for, so neither a window nor the tray waits for the disk,
//! and a change never waits for itself.

use super::change::{Change, Outcome, Refusal};
use super::collection::{Collection, Policy};
use super::request::{Handles, Request};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};

/// How many requests may wait for their turn. Only those that other processes
/// send: what the tray itself has, a copy say, isn't turned away.
pub(super) const MAX_WAITING: usize = 64;

/// It gets why, if the collection couldn't be opened.
type Work<P> = Box<dyn FnOnce(Result<&mut Collection<P>, String>, &dyn Fn()) + Send>;

/// The way to a collection's thread. It ends once all of these are gone, and
/// what was asked for is done.
pub struct Worker<P: Policy> {
    work: mpsc::Sender<Work<P>>,
    waiting: Arc<AtomicUsize>,
}

impl<P: Policy> Clone for Worker<P> {
    fn clone(&self) -> Self {
        Worker { work: self.work.clone(), waiting: self.waiting.clone() }
    }
}

/// How something went, once it has. Nobody has to wait for it.
pub struct Reply<T>(mpsc::Receiver<Outcome<T>>);

impl<T> Reply<T> {
    /// Not for a thread with windows, nor the collection's own.
    pub fn wait(self) -> Outcome<T> {
        self.0.recv().unwrap_or(Outcome::Refused(Refusal::Stopped))
    }

    /// For who has something else to do meanwhile. It's closed without an
    /// outcome if the thread ended.
    pub fn into_receiver(self) -> mpsc::Receiver<Outcome<T>> {
        self.0
    }
}

impl<P: Policy> Worker<P> {
    /// Opens the collection on its thread. If that fails, the reply says why,
    /// and so does everything asked for later: opening it again could begin a
    /// new list where a damaged one was just taken away.
    ///
    /// `changed` is called there after each change that a window should show,
    /// however it went, and whether anyone waits for it or not.
    pub fn start(dir: PathBuf, policy: P, changed: impl Fn() + Send + 'static) -> Result<(Worker<P>, Reply<()>), Refusal> {
        let (work, jobs) = mpsc::channel::<Work<P>>();
        let (opened, reply) = mpsc::channel();
        let run = move || {
            let mut collection = Collection::open(dir, policy).map_err(|why| {
                crate::log!("{}: could not open: {why:?}", P::NAMES.all);
                why.about(&P::NAMES)
            });
            let _ = opened.send(match &collection {
                Ok(_) => Outcome::Unchanged(()),
                Err(why) => Outcome::Refused(Refusal::Unavailable(why.clone())),
            });
            for job in jobs {
                job(collection.as_mut().map_err(|why| why.clone()), &changed);
            }
        };
        let name = format!("store: {}", P::NAMES.all);
        std::thread::Builder::new().name(name).spawn(run).map_err(Refusal::File)?;
        Ok((Worker { work, waiting: Default::default() }, Reply(reply)))
    }

    /// Looks something up.
    pub fn read<T: Send + 'static>(&self, f: impl FnOnce(&Collection<P>) -> Result<T, Refusal> + Send + 'static) -> Reply<T> {
        self.change(|c| match f(c) {
            Ok(value) => Change::none(value),
            Err(why) => Change::refused(why),
        })
    }

    pub fn change<T: Send + 'static>(&self, f: impl FnOnce(&mut Collection<P>) -> Change<T> + Send + 'static) -> Reply<T> {
        let (tx, rx) = mpsc::channel();
        self.submit(f, move |outcome| {
            let _ = tx.send(outcome); // nobody may be waiting for it
        });
        Reply(rx)
    }

    /// `done` is dropped uncalled if the thread ended.
    fn submit<T: 'static>(&self, f: impl FnOnce(&mut Collection<P>) -> Change<T> + Send + 'static, done: impl FnOnce(Outcome<T>) + Send + 'static) -> bool {
        let job: Work<P> = Box::new(move |collection, changed| {
            let Change { outcome, refresh } = match collection {
                Ok(c) => f(c),
                Err(why) => Change::refused(Refusal::Unavailable(why)),
            };
            done(outcome);
            if refresh {
                changed();
            }
        });
        self.work.send(job).is_ok()
    }
}

impl<P: Handles> Worker<P> {
    /// From a window's message, which waits: it only checks and queues.
    /// `done` hears on the collection's thread how it went, to show the user a
    /// [`problem`](Outcome::problem). An error here means it won't be done.
    pub fn ask(&self, request: Request<P::Verb>, done: impl FnOnce(Outcome<()>) + Send + 'static) -> Result<(), Refusal> {
        if !request.valid::<P>() {
            return Err(Refusal::Request);
        }
        let turn = Turn(self.waiting.clone());
        if self.waiting.fetch_add(1, Ordering::SeqCst) >= MAX_WAITING {
            return Err(Refusal::Request);
        }
        let Request { what, id } = request;
        let run = move |c: &mut Collection<P>| {
            drop(turn);
            P::run(c, what, &id)
        };
        if self.submit(run, done) { Ok(()) } else { Err(Refusal::Stopped) }
    }
}

/// A place among those that wait, given back also if the turn never comes.
struct Turn(Arc<AtomicUsize>);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
