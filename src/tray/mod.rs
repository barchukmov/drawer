//! The tray's process: the shortcuts, and what other
//! processes ask for, all on the thread of one hidden window.
//!
//! - `window` is that window: it starts the tray, and routes its messages;
//! - `actions` has what Drawer's own commands do;
//! - `hotkeys` keeps the shortcuts registered, and runs what's pressed;
//! - `requests` checks what's asked for, and does it when its turn comes.

pub mod actions;
pub mod hotkeys;
pub mod requests;
pub mod window;

#[cfg(test)]
mod tests {
}
