//! What the search bar reads and writes in the user's files, and looks up on the
//! disk. All file work is on one thread, in the order it was asked for, so the window
//! never waits for a disk and a second Ctrl+P comes after the first.
//!
//! The bar itself does none of that. What it shows is what these gave it.

use super::bias;
use super::keys::Asks;
use super::names::NameBox;
use super::offers::{self, name_box, saved, Target};
use crate::base::messages::{SendResult, NOT_APPLIED};
use crate::base::notices::Problem;
use crate::bindings::{self, Binding};
use crate::core::commands::After;
use crate::core::refs::ItemRef;
use crate::features::saved::still_there;
use crate::saved_texts::now as saved_now;
use crate::search::item::Item;
use crate::search::registry::Sources;
use crate::settings::{describe, Hotkey};
use std::future::Future;
use std::sync::Arc;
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
        offers::RESET => super::history::reset(&item.id).inspect_err(failed).map(|()| Ready::Changed),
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
        let save = |edit: super::names::Edit| {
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
