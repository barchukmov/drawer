//! How the features tell the user something. The toast and the tray's icon are
//! `ui`'s, above them, which takes them on here as each process starts. As
//! there, only for the tray's thread.

use super::notices::{Kind, Problem};
use std::sync::OnceLock;
use std::time::Instant;

/// What shows it.
pub struct Screen {
    pub notify: fn(Problem, Kind),
    pub progress: fn(&str),
    pub listening: fn(&str, Instant),
    pub set_busy: fn(Option<&str>),
    pub hide: fn(),
}

static SCREEN: OnceLock<Screen> = OnceLock::new();

/// The first one stays.
pub fn on(screen: Screen) {
    let _ = SCREEN.set(screen);
}

/// A result or error. A line break ends the title.
pub fn notify(message: impl Into<Problem>, kind: Kind) {
    if let Some(s) = SCREEN.get() {
        (s.notify)(message.into(), kind);
    }
}

/// A step of a job in progress.
pub fn progress(text: &str) {
    if let Some(s) = SCREEN.get() {
        (s.progress)(text);
    }
}

/// The microphone is on: as `progress`, with what it hears.
pub fn listening(text: &str, since: Instant) {
    if let Some(s) = SCREEN.get() {
        (s.listening)(text, since);
    }
}

/// What the tray's icon says is going on. None = nothing.
pub fn set_busy(text: Option<&str>) {
    if let Some(s) = SCREEN.get() {
        (s.set_busy)(text);
    }
}

/// Takes a toast off the screen at once, for a capture of it.
pub fn hide() {
    if let Some(s) = SCREEN.get() {
        (s.hide)();
    }
}
