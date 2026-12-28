//! Everything Drawer itself can do to the window in front, registered with the
//! commands (`core::registry`) as each process starts. Shortcuts, the search bar
//! and Settings go by the registry, never by this file.
//!
//! These run in the tray process, against the window in front, and so does any
//! other global command. The search bar is another process, so it hands the tray
//! the command's id ([`ask_tray`]); the tray looks it up before running it.

use crate::base::messages::{to_tray, Mode, ToTray};
use crate::core::commands::{self, Command, Does, Global, Meta};
pub use crate::core::commands::{Ctx, How};
use crate::core::refs::Place;
use crate::core::registry::Registry;
use crate::platform::shell::LaunchOutcome;
use crate::settings::Hotkey;
use std::sync::Arc;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// The search bar's source name for actions; bindings to actions carry it.
pub use crate::base::refs::ACTIONS as SOURCE;
/// The ids are `action:<id>`, so they never collide with paths or apps.
const PREFIX: &str = "action:";
/// The longest search the tray counts a pick for, in bytes.
const MAX_QUERY: usize = 1000;

/// Those that other code names.
pub const LAYOUT_SWAP: &str = "action:layout-swap";
pub const DICTATE: &str = "action:dictate";

/// What an action does.
#[derive(Clone, Copy)]
enum Run {
    Job(fn(&Ctx) -> Result<(), crate::base::notices::Problem>),
    /// For [`How::Launch`]: the user may also decline it, which is neither a
    /// success nor an error.
    Launch(fn(&Ctx) -> Result<LaunchOutcome, crate::base::notices::Problem>),
}

struct Action {
    /// Stable: saved in drawer.ini, after [`PREFIX`].
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    /// More words the search bar finds it by, space-separated.
    keywords: &'static str,
    /// A Lucide icon bundled in `icons.rs`.
    icon: &'static str,
    how: How,
    /// The shortcut it has until the user changes it.
    key: Option<Hotkey>,
    /// [`Command::late`]: true for a new one.
    late: bool,
    /// Offered in the search bar (toggling the bar from the bar isn't).
    in_bar: bool,
    run: Run,
}

const fn hk(mods: u32, vk: u32) -> Hotkey {
    Hotkey { mods, vk }
}

const CTRL_ALT: u32 = MOD_CONTROL | MOD_ALT;
const CTRL_SHIFT: u32 = MOD_CONTROL | MOD_SHIFT;

static BUILT_IN: [Action; 16] = [
    Action {
        id: "layout-swap",
        title: "Swap keyboard language",
        subtitle: "Retype the selection on the other layout (Hebrew \u{21c4} English)",
        keywords: "hebrew english layout retype language",
        icon: "languages",
        how: How::Selection,
        key: Some(hk(CTRL_SHIFT, VK_F10 as u32)),
        late: false,
        in_bar: true,
        run: Run::Job(|c| crate::features::layout::lang_swap(c).map_err(Into::into)),
    },
    Action {
        id: "caps-swap",
        title: "Flip Caps Lock on the selection",
        subtitle: "Retype the selection with Caps Lock flipped",
        keywords: "caps lock case upper lower retype",
        icon: "case-sensitive",
        how: How::Selection,
        key: Some(hk(CTRL_SHIFT, VK_F11 as u32)),
        late: false,
        in_bar: true,
        run: Run::Job(|c| crate::features::layout::caps_swap(c).map_err(Into::into)),
    },
    Action {
        id: "clean-selection",
        title: "Clean up the selected text",
        subtitle: "Fix typos, punctuation and filler words in place",
        keywords: "cleanup clean fix typos grammar",
        icon: "sparkles",
        how: How::Selection,
        key: Some(hk(CTRL_ALT, 'C' as u32)),
        late: false,
        in_bar: true,
        run: Run::Job(crate::jobs::clean),
    },
    Action {
        id: "ocr",
        title: "Copy text from the screen",
        subtitle: "Snip a region; its text goes to the clipboard (OCR)",
        keywords: "ocr snip screenshot read text",
        icon: "scan-text",
        how: How::Exclusive,
        key: Some(hk(CTRL_ALT, 'O' as u32)),
        late: false,
        in_bar: true,
        run: Run::Job(crate::jobs::snip_text),
    },
    Action {
        id: "ocr-clean",
        title: "Copy and clean up text from the screen",
        subtitle: "Snip, read and clean up the text (OCR + cleanup)",
        keywords: "ocr snip screenshot read text cleanup",
        icon: "wand-sparkles",
        how: How::Exclusive,
        key: Some(hk(CTRL_ALT, 'P' as u32)),
        late: false,
        in_bar: true,
        run: Run::Job(crate::jobs::snip_text_clean),
    },
    Action {
        id: "screenshot",
        title: "Capture the screen",
        subtitle: "Drag a rectangle, or Ctrl+click a window; the picture goes to the clipboard",
        keywords: "screenshot screen capture snip picture image window print",
        icon: "camera",
        how: How::Exclusive,
        key: Some(hk(CTRL_ALT, 'S' as u32)),
        late: true,
        in_bar: true,
        run: Run::Job(crate::jobs::screenshot),
    },
    Action {
        id: "dictate",
        title: "Dictate",
        subtitle: "Start talking; again to stop, and the text is pasted and copied",
        keywords: "dictation dictate voice speech microphone transcribe talk record",
        icon: "mic",
        how: How::Instant,
        key: Some(hk(CTRL_ALT, 'D' as u32)),
        late: true,
        in_bar: true,
        run: Run::Job(crate::dictation::toggle),
    },
    Action {
        id: "dictations",
        title: "Dictations in History",
        subtitle: "What was dictated: copy it, play it, or transcribe it again",
        keywords: "history dictation dictated voice speech recordings transcripts",
        icon: "mic",
        how: How::Instant,
        key: None,
        late: false,
        in_bar: true,
        run: Run::Job(|_| show(Mode::Dictations)),
    },
    Action {
        id: "terminal",
        title: "Open Terminal here",
        subtitle: "Windows Terminal in the active Explorer folder",
        keywords: "terminal shell console cmd powershell wt",
        icon: "square-terminal",
        how: How::Launch,
        key: Some(hk(CTRL_ALT, 'T' as u32)),
        late: false,
        in_bar: true,
        run: Run::Launch(crate::jobs::terminal),
    },
    Action {
        id: "7zip",
        title: "Zip or unzip",
        subtitle: "Extract the selected archives, or zip the selected folders",
        keywords: "7zip 7-zip zip unzip extract archive compress",
        icon: "file-archive",
        how: How::Launch,
        key: Some(hk(CTRL_ALT, 'X' as u32)),
        late: false,
        in_bar: true,
        run: Run::Launch(crate::jobs::seven_zip),
    },
    Action {
        id: "zed",
        title: "Open Zed here",
        subtitle: "Zed in the active Explorer folder, or with the selected files",
        keywords: "zed editor code",
        icon: "code",
        how: How::Launch,
        key: Some(hk(CTRL_ALT, 'Z' as u32)),
        late: false,
        in_bar: true,
        run: Run::Launch(crate::jobs::zed),
    },
    Action {
        id: "zoom-room",
        title: "Open my Zoom room",
        subtitle: "Start the Zoom app in my private room",
        keywords: "zoom meeting private personal room video call meet",
        icon: "video",
        how: How::Launch,
        key: None,
        late: false,
        in_bar: true,
        run: Run::Launch(crate::jobs::zoom_room),
    },
    Action {
        id: "convert",
        title: "Convert files",
        subtitle: "Videos, images and sound to other formats and sizes; combine and separate PDFs",
        keywords: "convert transcode compress resize crop trim video image audio sound mp4 mp3 webm webp gif prores wav png jpg pdf combine merge separate split",
        icon: "refresh-cw",
        how: How::Instant,
        key: None,
        late: false,
        in_bar: true,
        run: Run::Job(|_| show(Mode::Convert)),
    },
    Action {
        id: "search-bar",
        title: "Search bar",
        subtitle: "Show or hide the search bar",
        keywords: "spotlight search launcher",
        icon: "text-search",
        how: How::Instant,
        key: Some(hk(MOD_ALT, VK_SPACE as u32)),
        late: false,
        in_bar: false,
        run: Run::Job(crate::jobs::search_bar),
    },
    Action {
        id: "clipboard",
        title: "History",
        subtitle: "Find what was copied or dictated before, and copy it again",
        keywords: "history clipboard paste copied dictated images files text",
        icon: "clipboard-list",
        how: How::Instant,
        key: Some(hk(CTRL_ALT, 'V' as u32)),
        late: true,
        in_bar: true,
        run: Run::Job(|_| show(Mode::History)),
    },
    Action {
        id: "settings",
        title: "Open Drawer settings",
        subtitle: "Shortcuts, OCR, cleanup and search settings",
        keywords: "drawer settings preferences options config",
        icon: "settings",
        how: How::Instant,
        key: None,
        late: false,
        in_bar: true,
        run: Run::Job(crate::jobs::open_settings),
    },
];

/// Shows the search window in this mode, or hides it if it shows that already.
fn show(mode: Mode) -> Result<(), crate::base::notices::Problem> {
    Ok(crate::spotlight::toggle_mode(mode)?)
}

fn command(a: &Action) -> Command {
    let meta = Meta {
        id: format!("{PREFIX}{}", a.id),
        title: a.title.into(),
        subtitle: a.subtitle.into(),
        keywords: a.keywords.into(),
        icon: a.icon.into(),
        default_key: a.key,
        place: Place::Anywhere,
    };
    let run = match a.run {
        Run::Job(f) => commands::Run::Job(Arc::new(f)),
        Run::Launch(f) => commands::Run::Launch(Arc::new(f)),
    };
    Command { meta: Arc::new(meta), late: a.late, does: Does::Global { how: a.how, in_bar: a.in_bar, run } }
}

/// As each process starts.
pub fn register(to: &Registry) {
    for a in &BUILT_IN {
        to.register(command(a)).unwrap_or_else(|e| crate::log!("{e}"));
    }
}

/// What describes one of these, by its whole id. Of any command, the registry
/// says.
pub fn meta(id: &str) -> Option<Arc<Meta>> {
    let id = id.strip_prefix(PREFIX)?;
    BUILT_IN.iter().find(|a| a.id == id).map(|a| command(a).meta)
}

/// From the search bar's process: asks the tray to run a global command on the
/// window that was in front before the bar opened. The bar hides right
/// after; the tray waits for that and gives the focus back before running.
///
/// Ok means the tray took it, not that it's done. Only the tray hears how a
/// launch ends, so it counts the pick, once something opened: `picked` is the
/// search the command was found with.
pub fn ask_tray(command: &Meta, picked: Option<&str>) -> Result<(), String> {
    to_tray(&ToTray::Run { command: command.id.clone(), picked: picked.map(String::from) }).or_refused(format!("Drawer didn't take \"{}\".", command.title))
}

/// A command the bar asks the tray for.
pub struct Asked {
    pub command: Global,
    /// Of a launch: the search it was picked from, to count once it opened.
    pub picked: Option<String>,
}

/// In the tray: what the bar asks for, checked against the list (any process
/// can send one). A search that isn't one line of text isn't counted.
pub fn asked(commands: &Registry, id: &str, picked: Option<String>) -> Option<Asked> {
    let command = commands.find(id)?.global()?;
    let picked = picked.filter(|q| command.how == How::Launch && q.len() <= MAX_QUERY && !q.contains(char::is_control));
    Some(Asked { command, picked })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::AssetSource as _;

    #[test]
    fn each_has_an_id_of_its_own() {
        for a in &BUILT_IN {
            assert!(a.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "{}", a.id);
        }
        let r = Registry::default();
        register(&r); // refuses one that's there already
        assert_eq!(r.all().len(), BUILT_IN.len());
        for id in [LAYOUT_SWAP, DICTATE] {
            assert_eq!(meta(id), r.find(id).map(|c| c.meta));
            assert!(meta(id).is_some());
        }
        assert!(meta("zed").is_none() && meta("action:nope").is_none());
    }

    #[test]
    fn every_action_has_a_bundled_icon() {
        for a in &BUILT_IN {
            let path = format!("icons/{}.svg", a.icon);
            assert!(matches!(crate::icons::Assets.load(&path), Ok(Some(_))), "{} uses {}, not bundled", a.id, a.icon);
        }
    }

    #[test]
    fn only_launches_run_on_their_own_thread() {
        let launches: Vec<&str> = BUILT_IN.iter().filter(|a| a.how == How::Launch).map(|a| a.id).collect();
        assert_eq!(launches, ["terminal", "7zip", "zed", "zoom-room"]);
        for a in &BUILT_IN {
            assert_eq!(matches!(a.run, Run::Launch(_)), a.how == How::Launch, "{}", a.id);
        }
        // These show a window of ours; a cleanup must not hold them up.
        for id in ["search-bar", "clipboard", "settings"] {
            assert_eq!(BUILT_IN.iter().find(|a| a.id == id).unwrap().how, How::Instant);
        }
    }

    #[test]
    fn the_tray_checks_what_it_is_asked() {
        let r = Registry::default();
        register(&r);
        let ask = |command: &str, picked: Option<&str>| asked(&r, command, picked.map(String::from)).map(|x| (x.command.meta.id.clone(), x.picked));
        let runs = |id: &str, picked: Option<&str>| Some((id.to_string(), picked.map(String::from)));
        assert_eq!(ask("action:zed", None), runs("action:zed", None));
        assert_eq!(ask("action:zed", Some("open שלום")), runs("action:zed", Some("open שלום")));
        // The bar counts the others itself.
        assert_eq!(ask("action:ocr", Some("ocr")), runs("action:ocr", None));
        // These run, but aren't counted.
        for bad in ["a\nb".to_string(), "a\0".into(), "x".repeat(MAX_QUERY + 1)] {
            assert_eq!(ask("action:zed", Some(&bad)), runs("action:zed", None));
        }
        for bad in ["", "nope", "action:zed\nx", "action:zed ", "zed"] {
            assert_eq!(ask(bad, Some("zed")), None);
        }
    }
}
