//! Things to do with a text of a certain form: paste a link into the search
//! window, and what can be done with it is offered. Where an [action]
//! (crate::actions) is found by its name, one of these is found by what was
//! typed or pasted. They're commands like any other, registered as each process
//! starts, and more may come later.
//!
//! The search window's process recognises the text (its "patterns" source) and
//! hands it to the tray ([`ask_tray`]), which recognises it again before it
//! runs: any process can send one. It runs there as a task (`crate::tasks`),
//! off the UI thread, for as long as it takes.

use crate::base::messages::{to_tray, ToTray};
use crate::base::notices::Problem;
use crate::core::commands::{Command, Does, Meta};
use crate::core::refs::Place;
use crate::core::registry::Registry;
use crate::tasks::{self, Finished, Task};
use std::sync::Arc;
use windows_sys::Win32::Foundation::HWND;

/// The search window's source of these.
pub use crate::base::refs::PATTERNS as SOURCE;
/// The ids of these commands start so. An item's goes on with the text:
/// `pattern:<id>:<text>`.
const PREFIX: &str = "pattern:";
/// All the log says of one: what a command is called may name anything.
const KIND: &str = "text command";

struct Pattern {
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    /// A Lucide icon bundled in `icons.rs`.
    icon: &'static str,
    /// Whether the text, all of it, is of this form: gives it back tidied, in
    /// a form this recognises too. Called at each keystroke, so it must be
    /// quick and touch nothing.
    read: fn(&str) -> Option<String>,
    /// Does it, given what `read` gave. On its own thread, in the tray.
    run: fn(&str, &Task) -> Result<Finished, Problem>,
}

const BUILT_IN: &[Pattern] = &[Pattern {
    id: "youtube-video",
    title: "Download video",
    subtitle: "YouTube, best quality MP4, to Downloads",
    icon: "download",
    read: crate::youtube::link,
    run: crate::youtube::download,
}];

/// As each process starts.
pub fn register(to: &Registry) {
    for p in BUILT_IN {
        let meta = Meta {
            id: format!("{PREFIX}{}", p.id),
            title: p.title.into(),
            subtitle: p.subtitle.into(),
            keywords: String::new(),
            icon: p.icon.into(),
            default_key: None,
            place: Place::Anywhere,
        };
        let does = Does::Text { read: Arc::new(p.read), run: Arc::new(p.run) };
        to.register(Command { meta: Arc::new(meta), late: true, does }).unwrap_or_else(|e| crate::log!("{e}"));
    }
}

/// The text tidied, if it's of this command's form.
fn read(command: &Command, text: &str) -> Option<String> {
    match &command.does {
        Does::Text { read, .. } => read(text),
        _ => None,
    }
}

/// What can be done with `text`, and the text tidied for each.
pub fn matching(commands: &Registry, text: &str) -> Vec<(Command, String)> {
    commands.all().into_iter().filter_map(|c| read(&c, text.trim()).map(|text| (c, text))).collect()
}

pub fn item_id(command: &Meta, text: &str) -> String {
    format!("{}:{text}", command.id)
}

/// The command and the text an item id names.
pub fn by_item_id(commands: &Registry, id: &str) -> Option<(Command, String)> {
    let command = commands.find(id)?;
    let text = read(&command, id.strip_prefix(command.meta.id.as_str())?.strip_prefix(':')?)?;
    Some((command, text))
}

/// From the search window's process.
pub fn ask_tray(command: &Meta, text: &str) -> Result<(), String> {
    to_tray(&ToTray::Pattern { id: command.id.clone(), text: text.into() }).or_refused(format!("Drawer didn't take \"{}\".", command.title))
}

/// In the tray: starts what's asked for, if the text is of the command's form.
pub fn asked(commands: &Registry, tray: HWND, id: &str, text: &str) -> bool {
    let Some((meta, key, run)) = to_run(commands, id, text) else { return false };
    tasks::start(tray, key, KIND, meta.title.clone(), run);
    true
}

/// Derive both the task key and the worker's input from the tray's own
/// normalized text. Different links to one video restore the same task.
fn to_run(commands: &Registry, id: &str, text: &str) -> Option<(Arc<Meta>, String, impl FnOnce(&Task) -> Result<Finished, Problem> + Send + 'static)> {
    let command = commands.find(id).filter(|c| c.meta.id == id)?;
    let text = read(&command, text)?;
    let Does::Text { run, .. } = command.does else { return None };
    let key = item_id(&command.meta, &text);
    Some((command.meta, key, move |task: &Task| run(&text, task)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::AssetSource as _;

    #[test]
    fn each_has_an_id_and_an_icon_of_its_own() {
        for (i, p) in BUILT_IN.iter().enumerate() {
            assert!(!p.id.contains([':', '\t']) && BUILT_IN[..i].iter().all(|q| q.id != p.id), "{}", p.id);
            assert!(crate::icons::Assets.load(&format!("icons/{}.svg", p.icon)).unwrap().is_some(), "{}", p.icon);
        }
    }

    /// One registered while Drawer runs may be called anything.
    #[test]
    fn a_command_s_title_and_text_are_not_logged() {
        crate::log::init();
        let r = Registry::default();
        let title = format!("Hidden title {}", std::process::id());
        let meta = Meta { id: "pattern:late".into(), title: title.clone(), subtitle: String::new(), keywords: String::new(), icon: String::new(), default_key: None, place: Place::Anywhere };
        let run = |text: &str, _: &Task| if text == "hidden good" { Ok(Finished { text: text.into(), button: None }) } else { Err(text.into()) };
        let does = Does::Text { read: Arc::new(|t| Some(t.into())), run: Arc::new(run) };
        r.register(Command { meta: Arc::new(meta), late: true, does }).unwrap();
        for (text, good) in [("hidden good", true), ("hidden bad", false)] {
            let (meta, _, run) = to_run(&r, "pattern:late", text).unwrap();
            assert_eq!(meta.title, title);
            assert_eq!(tasks::work(&Task::alone(), KIND, run).is_ok(), good);
        }
        let log = std::env::current_exe().unwrap().with_file_name("drawer.log");
        let log = String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
        assert!(log.contains("text command: done in 0 s") && log.contains("text command: failed after 0 s"));
        assert!(!log.contains("Hidden title") && !log.contains("hidden good") && !log.contains("hidden bad"));
    }

    #[test]
    fn found_by_the_text_and_again_by_id() {
        let r = Registry::default();
        register(&r);
        crate::actions::register(&r);
        let (p, text) = matching(&r, "  youtu.be/jNQXAC9IVRw ").remove(0);
        let (again, same) = by_item_id(&r, &item_id(&p.meta, &text)).unwrap();
        assert_eq!((again.meta, &same), (p.meta, &text)); // tidied once, it stays so
        assert!(matching(&r, "youtube").is_empty());
        for bad in ["pattern:youtube-video:calc.exe", "pattern:youtube-video", "action:zed"] {
            assert!(by_item_id(&r, bad).is_none(), "{bad}");
        }
        let (id, whole) = ("pattern:youtube-video", format!("pattern:youtube-video:{text}"));
        for form in ["youtu.be/jNQXAC9IVRw", "youtube.com/watch?v=jNQXAC9IVRw&list=abc", &text] {
            let (_, key, _) = to_run(&r, id, form).unwrap();
            assert_eq!(key, whole);
        }
        for (id, text) in [(id, "--exec calc"), (id, ""), ("nope", text.as_str()), ("youtube-video", &text), (&whole, &text), ("action:zed", &text)] {
            assert!(!asked(&r, std::ptr::null_mut(), id, text), "{id}");
        }
    }
}
