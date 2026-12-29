//! What a command is, and what a window offers to do with a row.
//!
//! A command is described once, by its [`Meta`], and registered once, by its
//! owner (`core::registry`). Settings, menus, hints and keys all go by that.
//!
//! **Offers.** What can be done with a row comes from its owner, as [`Offer`]s:
//! only what makes sense for that row, so "Show in folder" and "Open as
//! administrator" aren't there where they mean nothing. Making them is instant
//! and never reads the disk: they go by what's loaded already, or by the name. A
//! menu shows them, and a key finds its own among them, so the two can't
//! disagree. When one is picked, the window makes the row's offers again and
//! asks [`offered`] first: the row may have changed since.
//!
//! **What an [`Act`] gives back.** The owner does the work and says only what
//! the window should do now ([`After`]). It can't be handed the window, as this
//! layer knows nothing of GPUI. So:
//!
//! - Work is a closure for a thread of its own (`jobs::launch_then`), as it may
//!   call the shell, ask the tray or write a file.
//! - What needs the window itself (a nickname typed in its box, recording a
//!   shortcut, the file for Convert, the recording that's playing) is offered by
//!   the window, as [`Act::Host`]. It does it at once, on its own thread: keys
//!   pressed right after are already for the box.
//! - Switching modes is an `Act` rather than an `After` for the same reason.

use crate::base::messages::Mode;
use crate::base::notices::Problem;
use crate::core::refs::{ItemRef, Place};
use crate::platform::shell::LaunchOutcome;
use crate::settings::Hotkey;
use crate::tasks::{Finished, Task};
use std::sync::Arc;
use windows_sys::Win32::Foundation::HWND;

/// It owns its strings: a command needn't be built in.
#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    /// All of it, as the files have it: `action:zed`, `clipboard:copy`. Never
    /// changes.
    pub id: String,
    pub title: String,
    pub subtitle: String,
    /// More words it's found by, space-separated.
    pub keywords: String,
    /// A Lucide icon bundled in `icons.rs`. Whoever draws it has another for
    /// one that isn't.
    pub icon: String,
    pub default_key: Option<Hotkey>,
    pub place: Place,
}

/// A command, as its owner registers it.
#[derive(Clone)]
pub struct Command {
    pub meta: Arc<Meta>,
    /// It came after shortcuts were first saved: a file that doesn't know it
    /// yet gets its default key, once. True for every new command.
    pub late: bool,
    pub does: Does,
}

#[derive(Clone)]
pub enum Does {
    /// For the window in front. The tray runs it.
    Global { how: How, in_bar: bool, run: Run },
    /// For a text of a certain form, which finds it. The tray runs it as a
    /// task. It can't have a default key: that has no text to give it.
    Text {
        /// The text tidied, if it's of that form. Called at each keystroke.
        read: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
        /// Gets what `read` gave.
        run: Arc<dyn Fn(&str, &Task) -> Result<Finished, Problem> + Send + Sync>,
    },
    /// For what's selected in one of our windows, or the window itself
    /// ([`Meta::place`]), which offers it.
    Offered,
}

/// A command of [`Does::Global`], to run.
#[derive(Clone)]
pub struct Global {
    pub meta: Arc<Meta>,
    pub how: How,
    pub run: Run,
}

impl Command {
    /// None if it isn't one that works on the window in front.
    pub fn global(&self) -> Option<Global> {
        match &self.does {
            Does::Global { how, run, .. } => Some(Global { meta: self.meta.clone(), how: *how, run: run.clone() }),
            _ => None,
        }
    }

    /// What a shortcut to it points at. (For [`Does::Text`] the id lacks the
    /// text.)
    pub fn item(&self) -> ItemRef {
        let source = match self.does {
            Does::Global { .. } => crate::base::refs::ACTIONS,
            Does::Text { .. } => crate::base::refs::PATTERNS,
            Does::Offered => self.meta.place.source().unwrap_or_default(),
        };
        ItemRef { source: source.into(), id: self.meta.id.clone(), title: self.meta.title.clone() }
    }
}

/// What a global command runs with.
#[derive(Clone, Copy)]
pub struct Ctx {
    /// The tray's window (clipboard owner, hotkey window).
    pub hwnd: HWND,
    /// The window it's for: the one in front when it was asked for, or the
    /// one the search bar was opened over. A launch must use this, since
    /// by the time it runs another window may be in front.
    pub target: HWND,
    /// The key that triggered it, to wait until it's released.
    pub vk: u32,
}

// Window handles are plain ids, good on any thread.
unsafe impl Send for Ctx {}

/// How a global command shares the tray with the others.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum How {
    /// Uses the clipboard, the keyboard or the screen, on the UI thread: in a
    /// turn of its own (`core::desk`). What takes long in it doesn't belong
    /// there, but in `core::work`.
    Exclusive,
    /// Exclusive, and acts on the selection in a specific window.
    Selection,
    /// Opens a program on its own thread (`jobs::launch`): never refused,
    /// and never in the way of anything else. Must not touch `ui`.
    Launch,
    /// Done at once on the UI thread, also while an exclusive one runs.
    Instant,
}

#[derive(Clone)]
pub enum Run {
    Job(Arc<dyn Fn(&Ctx) -> Result<(), Problem> + Send + Sync>),
    /// For [`How::Launch`], and only for it: the user may also decline it,
    /// which is neither a success nor an error.
    Launch(Arc<dyn Fn(&Ctx) -> Result<LaunchOutcome, Problem> + Send + Sync>),
}

/// Something that can be done with a certain row, now.
#[derive(Clone)]
pub struct Offer {
    pub meta: Arc<Meta>,
    /// In place of the title, where that depends on the row: "Unpin".
    pub label: Option<String>,
    pub act: Act,
}

impl Offer {
    pub fn label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.meta.title)
    }
}

/// What it takes to do it. It holds what it's for, and does what the label
/// said: after "Unpin" it unpins, also if the item isn't pinned any more.
#[derive(Clone)]
pub enum Act {
    /// The owner does it. For a thread with COM, never the window's own.
    Work(Arc<dyn Fn() -> Result<After, Problem> + Send + Sync>),
    /// Another mode of the search window, at once.
    Switch(Mode),
    /// The window that made this offer does it itself, by [`Meta::id`], at once.
    Host,
}

/// What the window does once the work is done. A [`Problem`] is shown instead,
/// and not logged: it may name the item.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum After {
    /// Nothing, and there's nothing to say: the user declined, say.
    Stay,
    /// It opened: hide, and in the search bar count the pick.
    Opened,
    /// Hide. If something opens in the end, the tray counts it.
    Hide,
    /// Stay, and show the list as it is now.
    Changed,
}

/// How a launch ends, for an [`Act::Work`].
pub fn after_launch(outcome: LaunchOutcome) -> Result<After, Problem> {
    match outcome {
        LaunchOutcome::Opened => Ok(After::Opened),
        LaunchOutcome::Declined => Ok(After::Stay),
        LaunchOutcome::Failed(why) => Err(why.into()),
    }
}

/// The check before anything is done, for a key and a menu alike. `now`: what
/// the row's owner and the window offer at this moment. A key runs what this
/// gives. A menu runs its own offer if this isn't an error, as its label said
/// what that does.
pub fn offered<'a>(now: &'a [Offer], what: &Meta) -> Result<&'a Offer, Problem> {
    now.iter().find(|o| o.meta.id == what.id).ok_or_else(|| format!("\"{}\" can't be done here.", what.title).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_offered_can_be_done() {
        let meta = |id: &str, title: &str| Arc::new(Meta { id: id.into(), title: title.into(), subtitle: String::new(), keywords: String::new(), icon: String::new(), default_key: None, place: Place::Search });
        let (pin, reveal) = (meta("search:pin", "Pin"), meta("search:reveal", "Show in folder"));
        let now = [Offer { meta: pin.clone(), label: Some("Unpin".into()), act: Act::Work(Arc::new(|| Ok(After::Changed))) }];
        let found = offered(&now, &pin).unwrap();
        let Act::Work(work) = &found.act else { panic!() };
        assert_eq!((found.label(), work()), ("Unpin", Ok(After::Changed)));
        assert_eq!(offered(&now, &reveal).err().unwrap().text, "\"Show in folder\" can't be done here.");
        assert_eq!(after_launch(LaunchOutcome::Declined), Ok(After::Stay));
        assert_eq!(after_launch(LaunchOutcome::Failed("no".into())), Err("no".into()));
    }
}
