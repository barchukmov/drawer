//! The tray's process: the shortcuts, one job at a time, and what other
//! processes ask for, all on the thread of one hidden window.
//!
//! - `window` is that window: it starts the tray, and routes its messages;
//! - `actions` has what Drawer's own commands do;
//! - `hotkeys` keeps the shortcuts registered, and runs what's pressed;
//! - `exclusive` lets one job at a time have the clipboard, the keyboard and
//!   the screen, and knows what waits for that;
//! - `requests` checks what's asked for, and does it when its turn comes.

pub mod actions;
pub mod exclusive;
pub mod hotkeys;
pub mod requests;
pub mod window;

#[cfg(test)]
mod tests {
    /// Reads the code: no line logged here is given what holds a name, a path,
    /// a copied text or a key, or an error that may quote one.
    #[test]
    fn nothing_logged_here_names_anything() {
        let sources = [include_str!("../main.rs"), include_str!("exclusive.rs"), include_str!("hotkeys.rs"), include_str!("requests.rs"), include_str!("window.rs")];
        let logged: Vec<&str> = sources.iter().flat_map(|s| s.split(concat!("log", "!(")).skip(1)).map(|l| &l[..l.find(");").unwrap()]).collect();
        assert!(logged.len() > 15, "{}", logged.len());
        for line in logged {
            // Its errors are about our own files, and Settings sends the user
            // to the log for them.
            if line.starts_with("\"{flag}: ") {
                continue;
            }
            for private in ["title", "{name}", "describe", "hotkey", "item", "{e}", "&e", "taken", "errors", "text}", "text)", "message", "args"] {
                assert!(!line.contains(private), "{private} in log!({line})");
            }
        }
    }
}
