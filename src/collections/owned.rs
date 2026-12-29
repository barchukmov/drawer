//! A feature's collection in the process that writes it. There's one worker for
//! it, which everything that the feature does goes through.

use super::change::Refusal;
use super::collection::Policy;
use super::request::Handles;
use super::worker::{Reply, Worker};
use crate::base::messages::Request;
use std::path::PathBuf;
use std::sync::OnceLock;

/// For a `static`.
pub struct Owned<P: Policy>(OnceLock<Worker<P>>);

impl<P: Policy> Owned<P> {
    pub const fn new() -> Self {
        Owned(OnceLock::new())
    }

    /// Once ([`Worker::start`]). The reply needn't be waited for: if it can't be
    /// opened, everything asked of it later says why.
    pub fn open(&self, dir: PathBuf, policy: P, changed: impl Fn() + Send + 'static) -> Result<Reply<()>, Refusal> {
        let again = || Refusal::Rule(format!("Drawer has {} open already.", P::SHOWN.all));
        if self.0.get().is_some() {
            return Err(again());
        }
        let (worker, opened) = Worker::start(dir, policy, changed)?;
        self.0.set(worker).map_err(|_| again())?;
        Ok(opened)
    }

    pub fn worker(&self) -> Result<&Worker<P>, Refusal> {
        self.0.get().ok_or_else(|| Refusal::Unavailable(format!("Drawer can't use {} now.", P::SHOWN.all)))
    }
}

impl<P: Handles> Owned<P> {
    /// From a window's message: whether it was accepted ([`Worker::ask`]). If it
    /// isn't done then, or not all of it, `problem` hears it in words for the
    /// user, on the collection's thread.
    pub fn asked(&self, request: Request<P::Verb>, problem: impl FnOnce(String) + Send + 'static) -> bool {
        let what = request.what;
        let asked = self.worker().and_then(|w| {
            w.ask(request, move |outcome| {
                if let Some(why) = outcome.problem() {
                    crate::log!("{}: {what:?} failed: {why:?}", P::NAMES.all);
                    problem(P::says(why));
                }
            })
        });
        asked.is_ok()
    }
}
