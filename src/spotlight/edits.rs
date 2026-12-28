//! What the search bar and Settings read and write in the user's files,
//! and look up on the disk. All file work is on one thread, in the order it was
//! asked for, so no window waits for a disk and a second Ctrl+P comes after the
//! first. What was asked for is done also if its window closes, or Drawer quits
//! ([`quit`]).
//!
//! The windows do none of that. What they show is what these gave them.

use super::bias::{self, Bias};
use super::history::{self, Picked};
use super::keys::Asks;
use super::names::{self, NameBox, NameError};
use super::offers::{self, name_box, saved, Target};
use crate::base::messages::{SendResult, NOT_APPLIED};
use crate::base::notices::Problem;
use crate::bindings::{self, Binding};
use crate::core::commands::After;
use crate::core::refs::ItemRef;
use crate::features::saved::{name_in_file, still_there};
use crate::saved_texts::now as saved_now;
use crate::search::item::Item;
use crate::search::registry::Sources;
use crate::settings::{describe, Hotkey, Settings};
use futures::future::BoxFuture;
use futures::FutureExt as _;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static LINE: Asks = Asks::new();

pub fn log(message: &'static str) {
    later(move || crate::log!("{message}"));
}

/// The same for a line with more in it: `write` logs it.
pub fn later(write: impl FnOnce() + Send + 'static) {
    drop(LINE.run(write));
}

/// The queue runs even after the bar and the futures waiting for its edits
/// are gone. A reply to this last request accounts for all earlier ones.
async fn drain(line: &Asks, timeout: impl Future<Output = ()>) -> Result<(), &'static str> {
    use futures::future::{select, Either};
    match select(Box::pin(line.run(|| ())), Box::pin(timeout)).await {
        Either::Left((reply, _)) => reply.map_err(|_| "spotlight: edit worker unavailable at shutdown"),
        Either::Right(_) => Err("spotlight: timed out waiting for edits at shutdown"),
    }
}

/// GPUI would otherwise quit immediately after the last window's close
/// callback. Let both queues finish while the event loop is still running.
pub fn quit(cx: &mut gpui_kit::App) {
    cx.set_quit_mode(gpui_kit::QuitMode::Explicit);
    let bg = cx.background_executor().clone();
    let saved = bg.spawn(async { crate::features::saved::finish() });
    cx.spawn(async move |cx| {
        if let Err(message) = drain(&LINE, bg.timer(Duration::from_secs(3))).await {
            // The edit worker itself may be stuck.
            bg.spawn(async move { crate::log!("{message}") }).await;
        }
        saved.await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// For when the bar shows: the shortcuts, which Settings may have changed, and the
/// recent searches.
pub struct Opened {
    pub bindings: Vec<Binding>,
    pub recent: Vec<String>,
}

pub fn opened() -> impl Future<Output = Option<Opened>> {
    let read = LINE.run(|| Opened { bindings: super::read_shortcuts(), recent: super::recent::list() });
    async { read.await.ok() }
}

/// It was picked, for this search. It's saved also if the window closes now.
pub fn picked(query: String, id: String) {
    drop(LINE.run(move || crate::jobs::record_pick(&query, &id)));
}

/// The work of a result's command, unless the result was removed meanwhile. That's
/// done on the work's own thread, not here.
pub fn if_there(item: ItemRef, work: Arc<dyn Fn() -> Result<After, Problem> + Send + Sync>) -> Arc<dyn Fn() -> Result<After, Problem> + Send + Sync> {
    Arc::new(move || {
        still_there(&item, saved_now)?;
        work()
    })
}

/// What the bar goes on with, once what it needed was looked up.
pub enum Ready {
    /// It can have a shortcut: the next keys are that.
    Record(Item),
    /// The nickname is typed in this.
    Name(NameBox),
    /// It's done.
    Changed,
}

/// What the bar itself does with a result: all but [`offers::CONVERT`], which needs
/// nothing looked up.
pub fn host(id: String, target: Target, sources: Sources) -> impl Future<Output = Result<Ready, String>> {
    let done = LINE.run(move || begin(&id, &target, &sources));
    async { done.await.unwrap_or_else(|e| Err(e.text)) }
}

fn begin(id: &str, target: &Target, sources: &Sources) -> Result<Ready, String> {
    let item = saved(&target.item);
    let there = || still_there(&item, saved_now);
    there().inspect_err(|_| crate::log!("spotlight: a saved item isn't there any more"))?;
    let failed = |_: &String| crate::log!("spotlight: a change to a result's place failed");
    match id {
        offers::SHORTCUT => can_record(&target.item, sources).map(Ready::Record),
        // From the file: the box can't be empty just because the nicknames
        // couldn't be read.
        offers::NICKNAME => match bias::load() {
            Ok(b) => Ok(Ready::Name(name_box(&target.item, &b))),
            Err(e) => {
                crate::log!("spotlight: could not read the nicknames");
                Err(e)
            }
        },
        offers::RESET => history::reset(&item.id).inspect_err(failed).map(|()| Ready::Changed),
        // Asked again in the edit: nothing removed it before then either.
        _ => {
            let flipped = bias::try_update(|b| {
                there()?;
                offers::flip(b, id, target)
            });
            flipped.inspect_err(failed).map(|()| Ready::Changed)
        }
    }
}

/// Only items the tray can find again by id can be opened by a shortcut.
fn can_record(item: &Item, sources: &Sources) -> Result<Item, String> {
    if sources.is_lasting(item) {
        return Ok(item.clone());
    }
    crate::log!("spotlight: not an item a shortcut can open");
    Err(format!("{} can't have a shortcut.", item.title))
}

/// Saves the nickname that was typed.
pub fn name(mut name: NameBox, typed: String) -> impl Future<Output = Result<(), String>> {
    let done = LINE.run(move || {
        let item = name.item().clone();
        let save = |edit: names::Edit| {
            bias::try_update(|b| {
                still_there(&item, saved_now)?; // it may have been removed while typing
                edit(b)
            })
        };
        name.save(&typed, save).map_err(|e| {
            crate::log!("spotlight: could not save a nickname");
            e.to_string()
        })
    });
    async { done.await.unwrap_or_else(|e| Err(e.text)) }
}

/// A shortcut that was set or removed: what to say of that, what else went wrong,
/// and the shortcuts as they are now.
pub struct Bound {
    pub notice: String,
    pub warning: Option<String>,
    pub bindings: Vec<Binding>,
}

pub enum NotBound {
    /// Another app has it: the user may try another combination.
    Taken(String),
    Failed(String),
}

/// Gives the item this shortcut, or takes the one it has (None). A combination
/// another item had moves to this one. The tray's shortcuts are paused meanwhile.
pub fn bind(item: Item, hotkey: Option<Hotkey>) -> impl Future<Output = Result<Bound, NotBound>> {
    bind_checked(&LINE, hotkey, bindings::check_free, move || bind_now(&item, hotkey))
}

/// Probe RegisterHotKey at the key press, before returning to the event loop.
/// The tray resumes even without a message once it sees a hidden window.
/// Only the file change can wait in line.
fn bind_checked(
    line: &Asks,
    hotkey: Option<Hotkey>,
    check: impl FnOnce(Hotkey) -> Result<(), String>,
    save: impl FnOnce() -> Result<Bound, NotBound> + Send + 'static,
) -> impl Future<Output = Result<Bound, NotBound>> {
    let free = hotkey.map(check).transpose();
    let done = line.run(move || {
        if let Err(e) = free {
            crate::log!("spotlight: that shortcut is another app's");
            return Err(NotBound::Taken(e));
        }
        save()
    });
    async { done.await.unwrap_or_else(|e| Err(NotBound::Failed(e.text))) }
}

fn bind_now(item: &Item, hotkey: Option<Hotkey>) -> Result<Bound, NotBound> {
    let saved = saved(item);
    let change = |s: &mut crate::settings::Settings| {
        still_there(&saved, saved_now)?;
        match hotkey {
            Some(h) => s.bind(h, saved.clone()),
            None => {
                s.unbind(&saved);
                Ok(Vec::new())
            }
        }
    };
    let (_, taken, told): (_, Vec<ItemRef>, SendResult) = crate::settings::edit_confirmed(|_| false, change).map_err(NotBound::Failed)?;
    let notice = match hotkey {
        Some(h) if !taken.is_empty() => format!("{} now opens {} (it was for {}).", describe(h), item.title, crate::settings::titles(&taken)),
        Some(h) => format!("{} now opens {}.", describe(h), item.title),
        None => format!("{} has no shortcut now.", item.title),
    };
    Ok(Bound { notice, warning: told.or_warn(NOT_APPLIED), bindings: super::read_shortcuts() })
}

// ------------------------------------------------------------ Settings ----

/// The pins, nicknames and folders as Settings shows them.
#[derive(Clone)]
pub struct Lists {
    pub bias: Arc<Bias>,
    /// What's wrong with their file, if that's not all of it.
    pub problem: Option<String>,
    /// Of two, the one that was read later has the higher.
    pub turn: u64,
}

fn look() -> Lists {
    static TURN: AtomicU64 = AtomicU64::new(0);
    let (bias, problem) = bias::look();
    Lists { bias, problem, turn: TURN.fetch_add(1, Ordering::Relaxed) + 1 }
}

/// How a change went, with why not in words for the user only, and the lists as
/// they are after it, if it was to those.
pub struct Went<T> {
    pub result: Result<T, String>,
    pub lists: Option<Lists>,
}

/// Does this in line. `failure`: for the log, which mustn't have why.
fn ask<T: Send + 'static>(line: &Asks, failure: &'static str, what: impl FnOnce() -> Went<T> + Send + 'static) -> BoxFuture<'static, Went<T>> {
    let done = line.run(move || {
        let went = what();
        if went.result.is_err() {
            crate::log!("{failure}");
        }
        went
    });
    async { done.await.unwrap_or_else(|e| Went { result: Err(e.text), lists: None }) }.boxed()
}

fn ask_lists(change: impl FnOnce() -> Result<(), NameError> + Send + 'static) -> BoxFuture<'static, Went<()>> {
    ask(&LINE, "settings: a change to the pins and nicknames failed", || Went { result: change().map_err(|e| e.to_string()), lists: Some(look()) })
}

/// They're read again: another window, or another program, may have changed them.
pub fn lists() -> impl Future<Output = Option<Lists>> {
    let read = LINE.run(look);
    async { read.await.ok() }
}

/// Changes them, going by what the file has when it's this one's turn.
pub fn change(f: impl FnOnce(&mut Bias) + Send + 'static) -> BoxFuture<'static, Went<()>> {
    ask_lists(|| bias::update(f).map_err(NameError::File))
}

/// Saves what was typed in a nickname's box. The box is only for the thread that
/// does: what's typed next is saved in place of this, or not at all if it's the same.
pub fn save_name(name: Arc<Mutex<NameBox>>, typed: String) -> BoxFuture<'static, Went<()>> {
    ask_lists(move || {
        let mut name = name.lock().unwrap_or_else(|p| p.into_inner());
        // Only a new one needs the item to be there: of one that was removed, a
        // nickname can still be changed or taken away.
        let new = name.nick().is_empty().then(|| name.item().clone());
        name.save(&typed, |edit| match &new {
            Some(item) => name_in_file(item, edit),
            None => names::in_file(edit),
        })
    })
}

pub fn remove_name(item: ItemRef, name: String) -> BoxFuture<'static, Went<()>> {
    ask_lists(move || names::remove(&item, &name))
}

/// What was picked, and whether the file is damaged. After the picks and resets
/// that were asked for before.
pub fn ranks() -> impl Future<Output = (Vec<Picked>, bool)> {
    let read = LINE.run(history::all);
    async { read.await.unwrap_or_else(|_| (Vec::new(), true)) }
}

const NOT_RESET: &str = "settings: the ranks could not be reset";

pub fn reset_rank(id: String) -> BoxFuture<'static, Went<()>> {
    ask(&LINE, NOT_RESET, move || Went { result: history::reset(&id), lists: None })
}

/// Gives where the file is as it was, if it was damaged.
pub fn reset_ranks() -> BoxFuture<'static, Went<Option<PathBuf>>> {
    ask(&LINE, NOT_RESET, || Went { result: history::reset_all(), lists: None })
}

pub fn clear_recent() -> BoxFuture<'static, Went<()>> {
    ask(&LINE, "settings: the recent searches could not be cleared", || Went { result: super::recent::clear(), lists: None })
}

/// The settings as they are once what was asked for before is saved.
pub fn settings() -> impl Future<Output = Result<Settings, String>> {
    let read = LINE.run(|| {
        let since = crate::settings::turn();
        let s = crate::settings::try_load()?;
        crate::settings::set_read(s.clone(), since);
        Ok(s)
    });
    async { read.await.unwrap_or_else(|e| Err(e.text)) }
}

/// [`edit_confirmed`](crate::settings::edit_confirmed), in line.
pub fn change_settings<T: Send + 'static>(
    confirm: impl Fn(&Settings) -> bool + Send + 'static,
    change: impl FnOnce(&mut Settings) -> Result<T, String> + Send + 'static,
) -> impl Future<Output = Result<(Settings, T, SendResult), String>> {
    let done = LINE.run(move || {
        // What went wrong may name a saved item.
        crate::settings::edit_confirmed(confirm, change).inspect_err(|_| crate::log!("settings change failed"))
    });
    async { done.await.unwrap_or_else(|e| Err(e.text)) }
}

/// Why something wasn't done, by the tray, as the window it was asked in is gone.
pub fn tell(why: &str) {
    use crate::base::messages::{to_tray, ToTray};
    let toast = ToTray::tell(&crate::base::redact::text(why));
    drop(LINE.run(move || {
        if to_tray(&toast) != SendResult::Accepted {
            crate::log!("settings: the tray didn't take what to say");
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::{begin, can_record, host, offers, Ready};
    use crate::search::fake::{item, Fake};
    use crate::search::registry::Sources;
    use crate::spotlight::offers::Target;
    use std::sync::{Arc, Mutex};

    #[test]
    fn shutdown_waits_for_detached_edits_but_can_time_out() {
        use futures::future::{pending, ready};
        let line = super::Asks::new();
        let (release, blocked) = std::sync::mpsc::channel();
        drop(line.run(move || blocked.recv().unwrap()));
        let committed = Arc::new(Mutex::new(Vec::new()));
        for edit in ["pin", "nickname"] {
            let saved = committed.clone();
            drop(line.run(move || saved.lock().unwrap().push(edit)));
        }
        futures::executor::block_on(async {
            let mut waiting = Box::pin(super::drain(&line, pending()));
            assert!(futures::poll!(&mut waiting).is_pending());
            assert!(super::drain(&line, ready(())).await.unwrap_err().contains("timed out"));
            release.send(()).unwrap();
            waiting.await.unwrap();
        });
        assert_eq!(*committed.lock().unwrap(), ["pin", "nickname"]);
    }

    /// Two changes made while the disk is slow, in Settings and then in the bar,
    /// and nobody waits for the first: its window closed.
    #[test]
    fn what_settings_asks_is_done_in_turn_whoever_waits() {
        use super::{ask, NameError, Went};
        use crate::spotlight::bias::{tests::Fixture, Bias};
        use crate::spotlight::names::{add_in, tests::item};
        let (line, dir) = (super::Asks::new(), Arc::new(Fixture::new("in-turn")));
        let (release, blocked) = std::sync::mpsc::channel();
        drop(line.run(move || blocked.recv().unwrap()));
        let change = |f: fn(&mut Bias) -> Result<(), NameError>| {
            let dir = dir.clone();
            ask(&line, "a test's change was refused", move || {
                let result = dir.try_update(f).map_err(|e: NameError| e.to_string());
                Went { result: result.map(|()| dir.load()), lists: None }
            })
        };
        drop(change(|b| add_in(b, &item("a"), "one")));
        let moved = change(|b| {
            b.set_pinned(item("a"), true);
            b.set_pinned(item("b"), true);
            b.move_pin("b", 0);
            Ok(())
        });
        let refused = change(|b| add_in(b, &item("b"), "ONE"));
        release.send(()).unwrap();
        futures::executor::block_on(async {
            assert!(super::drain(&line, futures::future::pending()).await.is_ok()); // as Drawer quits
            let b = moved.await.result.unwrap();
            assert!(b.nicks_of("a").eq(["one"]) && b.pin_index("b") == Some(0) && b.pin_index("a") == Some(1));
            // Why is for the user, and the file is as it was.
            assert!(refused.await.result.unwrap_err().contains("nickname of A"));
            assert!(dir.load() == b);
        });
    }

    /// Enter, then the box loses the focus before that's saved: one change. What's
    /// typed in between is one of the same nickname.
    #[test]
    fn a_box_saved_twice_at_once_makes_one_nickname() {
        use crate::spotlight::bias::tests::Fixture;
        use crate::spotlight::names::{tests::item, NameBox};
        let (line, dir) = (super::Asks::new(), Arc::new(Fixture::new("one-box")));
        let name = Arc::new(Mutex::new(NameBox::new(item("a"), None)));
        let saved: Vec<_> = ["ae", "ae", "aft"]
            .map(|typed| {
                let (name, dir) = (name.clone(), dir.clone());
                line.run(move || name.lock().unwrap().save(typed, |edit| dir.try_update(edit)))
            })
            .into_iter()
            .map(|done| futures::executor::block_on(done).unwrap())
            .collect();
        assert_eq!(saved, [Ok(()), Ok(()), Ok(())]);
        assert!(dir.load().nicks_of("a").eq(["aft"]));
    }

    #[test]
    fn the_tray_can_resume_before_a_queued_reassignment_is_saved() {
        use super::{bind_checked, Asks, Bound, Hotkey, NotBound};
        let line = Asks::new();
        let (release, blocked) = std::sync::mpsc::channel();
        drop(line.run(move || blocked.recv().unwrap()));
        let key = Some(Hotkey { mods: 2, vk: 65 });
        let paused = std::cell::Cell::new(true);
        let check = |_| if paused.get() { Ok(()) } else { Err("taken".to_string()) };
        let save = || Ok(Bound { notice: String::new(), bindings: Vec::new(), warning: None });
        let reassigned = bind_checked(&line, key, check, save);
        paused.set(false);
        release.send(()).unwrap();
        assert!(futures::executor::block_on(reassigned).is_ok());
        let taken = bind_checked(&line, key, check, || panic!("must not save a conflict"));
        assert!(matches!(futures::executor::block_on(taken), Err(NotBound::Taken(_))));
    }

    /// Whether it's there may take long to tell: not on the thread that asks.
    #[test]
    fn whether_it_can_have_a_shortcut_is_looked_up_elsewhere() {
        type Threads = Arc<Mutex<Vec<std::thread::ThreadId>>>;
        struct Slow(Threads);
        impl crate::search::source::Source for Slow {
            fn name(&self) -> &str {
                "slow"
            }
            fn search(&self, _: &crate::search::item::Query, _: &std::sync::atomic::AtomicBool) -> crate::search::source::Answer {
                Ok(Vec::new())
            }
            fn activate(&self, _: &crate::search::item::Item, _: crate::search::source::Activation) -> crate::platform::shell::LaunchOutcome {
                crate::platform::shell::LaunchOutcome::Opened
            }
            fn resolve(&self, id: &str) -> Option<crate::search::item::Item> {
                self.0.lock().unwrap().push(std::thread::current().id());
                Some(item("slow", id.strip_prefix("slow:")?))
            }
        }
        let asked = Threads::default();
        let sources = Sources::new([Arc::new(Slow(asked.clone())) as Arc<dyn crate::search::source::Source>]);
        let target = Target::new(item("slow", "a"), Arc::default(), &sources);
        let ready = futures::executor::block_on(host(offers::SHORTCUT.into(), target, sources));
        assert!(matches!(ready, Ok(Ready::Record(i)) if i.id == "slow:a"));
        let asked = asked.lock().unwrap();
        assert!(asked.len() == 1 && asked[0] != std::thread::current().id());
    }

    #[test]
    fn only_what_can_be_found_again_gets_a_shortcut() {
        let sources = Sources::new([Fake::new("s").finds(&["a", "b"]).only(&["a"]).source()]);
        assert!(can_record(&item("s", "a"), &sources).is_ok());
        assert_eq!(can_record(&item("s", "b"), &sources).err().as_deref(), Some("b can't have a shortcut."));
        // And that's said before the keys are asked for.
        let target = Target::new(item("s", "b"), Arc::default(), &sources);
        assert!(begin(offers::SHORTCUT, &target, &sources).is_err());
    }
}
