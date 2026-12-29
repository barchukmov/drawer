//! What takes long: a model or a service at work on a text or a picture. Each
//! has a thread of its own, any number side by side, and holds up nothing. What
//! comes of it goes back to the tray's thread, which takes a turn
//! (`core::desk`) to hand it to the user.

use super::text::Stage;
use crate::base::messages::WM_WORK;
use crate::base::notices::{Kind, Problem};
use crate::base::{redact, show};
use crate::log;
use std::cell::RefCell;
use std::sync::mpsc::{channel, TryRecvError};
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// What to tell the user in the end.
pub type Told = Result<(Problem, Kind), Problem>;

/// What to do once it's done.
type Then = Box<dyn FnOnce()>;

struct Running {
    what: String,
    /// What the user reads meanwhile.
    says: &'static str,
    /// How far it is now, and once it's done, what then.
    look: Box<dyn FnMut() -> (Option<Stage>, Option<Then>)>,
}

thread_local! {
    /// Oldest first.
    static RUNNING: RefCell<Vec<Running>> = const { RefCell::new(Vec::new()) };
}

/// Runs `job` on a thread of its own, and then `then`, here. `what` names it,
/// in the log too, so it mustn't name anything of the user's.
pub fn start<T: Send + 'static>(
    hwnd: HWND,
    what: String,
    says: &'static str,
    job: impl FnOnce(&dyn Fn(Stage)) -> Result<T, Problem> + Send + 'static,
    then: impl FnOnce(Result<T, Problem>) + 'static,
) {
    let ((stage, stages), (tx, rx)) = (channel(), channel());
    let to = hwnd as usize;
    let news = move || unsafe { PostMessageW(to as HWND, WM_WORK, 0, 0) };
    let started = std::thread::Builder::new().name("work".into()).spawn(move || {
        // Also if it panics.
        struct Last<F: Fn() -> i32>(F);
        impl<F: Fn() -> i32> Drop for Last<F> {
            fn drop(&mut self) {
                (self.0)();
            }
        }
        let _last = Last(news);
        let tx = tx;
        let _ = tx.send(job(&|s| {
            let _ = stage.send(s);
            news();
        }));
        drop(tx);
    });
    if let Err(e) = started {
        return then(Err(format!("Could not start: {e}").into()));
    }
    let mut then = Some(then);
    let look = move || {
        let result = match rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("It stopped unexpectedly".into())),
        };
        let done = result.and_then(|r| then.take().map(|then| Box::new(move || then(r)) as Then));
        (stages.try_iter().last(), done)
    };
    RUNNING.with_borrow_mut(|all| all.push(Running { what, says, look: Box::new(look) }));
    show::progress(says);
}

/// Whether this is being worked on.
pub fn runs(what: &str) -> bool {
    RUNNING.with_borrow(|all| all.iter().any(|r| r.what == what))
}

pub fn busy() -> bool {
    RUNNING.with_borrow(|all| !all.is_empty())
}

pub fn count() -> usize {
    RUNNING.with_borrow(Vec::len)
}

/// What there is to say of it: of the one begun last.
pub fn says() -> Option<&'static str> {
    RUNNING.with_borrow(|all| all.last().map(|r| r.says))
}

/// WM_WORK: goes on with those that are done.
pub fn on_news() {
    let mut done = Vec::new();
    RUNNING.with_borrow_mut(|all| {
        all.retain_mut(|r| {
            let (stage, then) = (r.look)();
            r.says = stage.map_or(r.says, Stage::says);
            let goes_on = then.is_none();
            done.extend(then);
            goes_on
        })
    });
    // With nothing borrowed: they may start more, or take a turn.
    done.into_iter().for_each(|then| then());
}

/// Tells the user what came of it. An error may name a file or a link, so the
/// log gets only what failed and after how long.
pub fn tell(what: &str, since: Instant, told: Told) {
    match told {
        Ok((notice, kind)) => show::notify(notice, kind),
        Err(e) => show::notify(failed(what, since, e), Kind::Error),
    }
}

/// The error, fit to show.
pub fn failed(what: &str, since: Instant, e: Problem) -> Problem {
    log!("{what} failed after {} ms", since.elapsed().as_millis());
    Problem { text: redact::text(&e.text), ..e }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::rc::Rc;
    use std::time::Duration;

    /// Until all of it is done, and what was to be done then.
    pub fn finish() {
        let end = Instant::now() + Duration::from_secs(20);
        while busy() {
            assert!(Instant::now() < end, "it doesn't end");
            on_news();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn work_goes_on_side_by_side_and_ends_here() {
        let here = std::thread::current().id();
        // Each waits for the other: this only ends if neither is held up.
        let both = std::sync::Arc::new(std::sync::Barrier::new(2));
        let ended = Rc::new(RefCell::new(Vec::new()));
        for name in ["a", "b"] {
            let (both, ended) = (both.clone(), ended.clone());
            start(std::ptr::null_mut(), name.into(), "Reading text…", move |say| {
                say(Stage::CleaningLocal);
                both.wait();
                Ok(name)
            }, move |r| {
                assert_eq!(std::thread::current().id(), here);
                assert!(!runs(name)); // so it can be asked for again
                ended.borrow_mut().push(r.unwrap());
            });
            assert!(runs(name));
        }
        finish();
        ended.borrow_mut().sort();
        assert_eq!((ended.take(), says()), (vec!["a", "b"], None));
    }

    #[test]
    fn how_far_it_is_and_a_worker_that_dies() {
        let (go, wait) = channel::<()>();
        let result = Rc::new(RefCell::new(None));
        let to = result.clone();
        start(std::ptr::null_mut(), "dies".into(), "Reading text…", move |say| -> Result<(), Problem> {
            say(Stage::CleaningCloud);
            let _ = wait.recv();
            std::panic::resume_unwind(Box::new(()))
        }, move |r| *to.borrow_mut() = Some(r));
        assert_eq!(says(), Some("Reading text…"));
        while says() != Some(Stage::CleaningCloud.says()) {
            on_news();
        }
        assert!(result.borrow().is_none());
        go.send(()).unwrap();
        finish();
        assert!(result.take().unwrap().is_err());
    }

    /// Its error may name a program's path: the user sees it, the log doesn't.
    #[test]
    fn a_failure_s_text_is_not_logged() {
        log::init();
        let what = format!("test job {}", std::process::id());
        let error = format!(r"Cleanup model not found: C:\Hidden folder {}\a.gguf.", std::process::id());
        assert_eq!(failed(&what, Instant::now(), error.clone().into()).text, error);
        let log = std::env::current_exe().unwrap().with_file_name("drawer.log");
        let log = String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
        assert!(log.contains(&format!("{what} failed after ")));
        assert!(!log.contains("Hidden folder"));
    }
}
