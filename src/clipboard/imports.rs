//! What's brought over from another program, on a thread of its own: the other
//! program takes its time, and no job is held up as the clipboard isn't used.
//! One after another, in the order they were asked for.

use crate::base::messages::MAX_WAITING;
use crate::platform::wait::pump_until;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Mutex, MutexGuard};

/// It's given what tells whether to give up, as Drawer quits.
type Import = Box<dyn FnOnce(&dyn Fn() -> bool) + Send>;

/// For a `static`.
pub struct Imports(Mutex<State>);

struct State {
    waiting: VecDeque<Import>,
    /// Those that aren't done, the running one included. There's a thread for
    /// them as long as there are any.
    open: usize,
    stopped: bool,
}

impl Imports {
    pub const fn new() -> Self {
        Imports(Mutex::new(State { waiting: VecDeque::new(), open: 0, stopped: false }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// False if it won't be done: too many wait, or Drawer quits.
    pub fn add(&'static self, import: impl FnOnce(&dyn Fn() -> bool) + Send + 'static) -> bool {
        let mut s = self.state();
        if s.stopped || s.open >= MAX_WAITING {
            return false;
        }
        // It waits for the lock, and so finds the import.
        if s.open == 0 && std::thread::Builder::new().name("import".into()).spawn(|| self.work()).is_err() {
            return false;
        }
        s.waiting.push_back(Box::new(import));
        s.open += 1;
        true
    }

    fn work(&self) {
        let mut next = self.next(false);
        while let Some(import) = next {
            // Release builds end at a panic. Elsewhere the others still come.
            let _ = catch_unwind(AssertUnwindSafe(|| import(&|| self.state().stopped)));
            next = self.next(true);
        }
    }

    /// `done`: the one before. In one go, so this thread ends only when there's
    /// none left, and the next import gets another.
    fn next(&self, done: bool) -> Option<Import> {
        let mut s = self.state();
        s.open -= done as usize;
        s.waiting.pop_front()
    }

    pub fn busy(&self) -> bool {
        self.state().open > 0
    }

    /// Those that wait are dropped, and the running one is told to give up.
    /// None is taken any more.
    pub fn stop(&self) {
        let mut s = self.state();
        s.stopped = true;
        let dropped = std::mem::take(&mut s.waiting);
        s.open -= dropped.len();
    }

    /// Waits until none runs, servicing messages, but not longer than `ms`.
    /// Whether none does.
    pub fn finish(&self, ms: u64) -> bool {
        pump_until(ms, || !self.busy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    /// Only a failing test waits this long.
    const LIMIT: u64 = 40_000;

    fn imports() -> &'static Imports {
        Box::leak(Box::new(Imports::new()))
    }

    #[test]
    fn they_run_one_after_another_in_order_and_only_so_many_wait() {
        let imports = imports();
        let (tell, told) = channel();
        let gates: Vec<_> = (0..MAX_WAITING).map(|i| {
            let (open, gate) = channel::<()>();
            let tell = tell.clone();
            assert!(imports.add(move |_| {
                tell.send(format!("begins {i}")).unwrap();
                let _ = gate.recv();
                tell.send(format!("ends {i}")).unwrap();
            }));
            open
        }).collect();
        assert!(!imports.add(|_| panic!("one too many")));
        assert!(imports.busy() && !imports.finish(20));
        // The last ones could go on first.
        gates.into_iter().rev().for_each(drop);
        assert!(imports.finish(LIMIT));
        let expected: Vec<_> = (0..MAX_WAITING).flat_map(|i| [format!("begins {i}"), format!("ends {i}")]).collect();
        assert_eq!(told.try_iter().collect::<Vec<_>>(), expected);
        // Its thread has ended; the next gets another.
        assert!(imports.add(move |_| tell.send("again".into()).unwrap()));
        assert!(imports.finish(LIMIT));
        assert_eq!(told.try_recv().unwrap(), "again");
    }

    #[test]
    fn stopping_drops_what_waits_and_tells_the_one_that_runs() {
        let imports = imports();
        let (tell, told) = channel();
        assert!(imports.add(move |canceled| {
            tell.send(canceled()).unwrap();
            while !canceled() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            tell.send(true).unwrap();
        }));
        assert!(!told.recv().unwrap());
        for _ in 0..3 {
            assert!(imports.add(|_| panic!("it was dropped")));
        }
        imports.stop();
        assert!(imports.finish(LIMIT));
        assert!(told.recv().unwrap() && !imports.add(|_| panic!("too late")));
        assert!(!imports.busy());
    }
}
