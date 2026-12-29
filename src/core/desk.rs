//! The clipboard, the keyboard and the screen are used by one at a time, in
//! turns. A turn is short: a copy, a paste, or the user picking an area. What
//! takes long is never one (see `core::work`), so nothing in Drawer waits for
//! that. A turn that has to wait is done later, not dropped.
//!
//! All on the tray's thread, whose messages keep coming while a turn waits for
//! another program.

use crate::base::messages::WM_TURN;
use crate::base::notices::Kind;
use crate::base::show;
use crate::{clip, log};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW};

/// A shortcut that comes this late isn't what the user expects any more: they
/// may be somewhere else.
const TOO_LATE: Duration = Duration::from_secs(3);

struct Turn {
    what: String,
    /// When it's too late for it. None: never.
    until: Option<Instant>,
    run: Box<dyn FnOnce()>,
}

thread_local! {
    /// What has the turn.
    static NOW: RefCell<Option<String>> = const { RefCell::new(None) };
    static QUEUE: RefCell<VecDeque<Turn>> = const { RefCell::new(VecDeque::new()) };
    /// While a turn waits on the user (the snip): the window it's for.
    static WAITING: Cell<Option<HWND>> = const { Cell::new(None) };
    static CANCEL_WAIT: Cell<bool> = const { Cell::new(false) };
}

/// Whether something has the turn. Messages keep coming meanwhile, so this is
/// asked from inside it, too.
pub fn busy() -> bool {
    NOW.with_borrow(Option::is_some)
}

/// Runs it now, or in its turn. `what` is for the log.
pub fn take(hwnd: HWND, what: &str, run: impl FnOnce() + 'static) {
    add(hwnd, Turn { what: what.into(), until: None, run: Box::new(run) });
}

/// The same for what the user just pressed. The same thing again while it's
/// being done, or waits, is one press too many: a swap would be undone by it.
pub fn take_soon(hwnd: HWND, what: &str, run: impl FnOnce() + 'static) {
    if NOW.with_borrow(|now| now.as_deref() == Some(what)) || QUEUE.with_borrow(|q| q.iter().any(|t| t.what == what)) {
        log!("{what}: pressed again before it was done");
        return;
    }
    add(hwnd, Turn { what: what.into(), until: Some(Instant::now() + TOO_LATE), run: Box::new(run) });
}

fn add(hwnd: HWND, turn: Turn) {
    let free = !busy() && QUEUE.with_borrow(VecDeque::is_empty);
    if free {
        return run(hwnd, turn);
    }
    QUEUE.with_borrow_mut(|q| q.push_back(turn));
    wake(hwnd);
}

fn run(hwnd: HWND, turn: Turn) {
    NOW.set(Some(turn.what));
    (turn.run)();
    clip::give_back();
    NOW.set(None);
    wake(hwnd);
}

fn wake(hwnd: HWND) {
    unsafe { PostMessageW(hwnd, WM_TURN, 0, 0) };
}

/// WM_TURN: the next one that waits, if it can. Each posts this as it ends.
pub fn next(hwnd: HWND) {
    if busy() {
        return;
    }
    let Some(turn) = QUEUE.with_borrow_mut(VecDeque::pop_front) else { return };
    if turn.until.is_some_and(|until| Instant::now() > until) {
        log!("{}: its turn came too late", turn.what);
        show::notify("Not done\nDrawer was busy for too long. Try again", Kind::Hint);
        return wake(hwnd);
    }
    run(hwnd, turn);
}

// A turn that waits on the user, who may press a shortcut meanwhile.

/// Waits on the user with `ask`, which stops once what it's given says so.
/// Whether it had to, with what `ask` returned.
pub fn wait_for_user<T>(ask: impl FnOnce(&dyn Fn() -> bool) -> T) -> (T, bool) {
    CANCEL_WAIT.set(false);
    WAITING.set(Some(unsafe { GetForegroundWindow() }));
    let answer = ask(&|| CANCEL_WAIT.get());
    WAITING.set(None);
    (answer, CANCEL_WAIT.get())
}

/// While a turn waits on the user: the window that was in front before.
pub fn waiting_for_user() -> Option<HWND> {
    WAITING.get()
}

/// The user wants something else.
pub fn cancel_wait() {
    CANCEL_WAIT.set(true);
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::rc::Rc;

    /// As something else has the turn.
    pub fn during_a_turn(f: impl FnOnce()) {
        NOW.set(Some("test".into()));
        f();
        NOW.set(None);
    }

    /// Without a window, what's posted goes to this thread.
    const HERE: HWND = std::ptr::null_mut();

    fn logbook() -> (Rc<RefCell<Vec<&'static str>>>, impl Fn(&'static str) -> Box<dyn FnOnce()>) {
        let done = Rc::new(RefCell::new(Vec::new()));
        let to = done.clone();
        (done, move |what| {
            let to = to.clone();
            Box::new(move || to.borrow_mut().push(what))
        })
    }

    #[test]
    fn what_comes_during_a_turn_is_done_after_it_in_order() {
        let (done, note) = logbook();
        let (first, second, third) = (note("first"), note("second"), note("third"));
        take(HERE, "one", move || {
            assert!(busy());
            take_soon(HERE, "two", second);
            take(HERE, "three", third);
            first();
        });
        assert_eq!((busy(), done.borrow().clone()), (false, vec!["first"]));
        // One that comes now doesn't get ahead of those that wait.
        take(HERE, "four", note("fourth"));
        for _ in 0..4 {
            next(HERE);
        }
        assert_eq!(*done.borrow(), ["first", "second", "third", "fourth"]);
    }

    #[test]
    fn a_second_press_does_not_undo_the_first() {
        let (done, note) = logbook();
        let (again, other, other_again) = (note("again"), note("other"), note("other again"));
        take_soon(HERE, "swap", move || {
            take_soon(HERE, "swap", again);
            take_soon(HERE, "other", other);
            take_soon(HERE, "other", other_again);
        });
        next(HERE);
        next(HERE);
        assert_eq!(*done.borrow(), ["other"]);
        // Once it's done, it can be asked for again.
        take_soon(HERE, "swap", note("later"));
        assert_eq!(*done.borrow(), ["other", "later"]);
    }

    #[test]
    fn a_shortcut_is_not_done_long_after_but_a_result_is() {
        let (done, note) = logbook();
        let (late, result) = (note("late"), note("result"));
        take(HERE, "one", move || {
            take_soon(HERE, "late", late);
            take(HERE, "result", result);
            QUEUE.with_borrow_mut(|q| q[0].until = Some(Instant::now() - Duration::from_millis(1)));
        });
        next(HERE);
        next(HERE);
        assert_eq!(*done.borrow(), ["result"]);
    }

    #[test]
    fn the_wait_for_the_user_can_be_cancelled_once() {
        let ((), cancelled) = wait_for_user(|cancelled| {
            assert!(waiting_for_user().is_some() && !cancelled());
            cancel_wait();
            assert!(cancelled());
        });
        assert!(cancelled && waiting_for_user().is_none());
        assert!(!wait_for_user(|cancelled| cancelled()).0);
    }
}
