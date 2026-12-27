//! Everything drawer can do to the window in front: one list, shared by the
//! shortcuts (`bindings`), the search bar (its "actions" source) and the
//! Settings window. Adding an action is adding an entry to [`ALL`].
//!
//! Actions run in the tray process, against the window in front. The
//! search bar is another process, so it hands the tray the action's id
//! ([`ask_tray`]); the tray checks the id against this list before running.

use crate::platform::shell::LaunchOutcome;
use crate::settings::Hotkey;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// The search bar's source name for actions; bindings to actions carry it.
pub const SOURCE: &str = "actions";
/// Item ids are `action:<id>`, so they never collide with paths or apps.
const PREFIX: &str = "action:";
/// WM_COPYDATA tag of "run this action" from the search bar.
pub const COPYDATA_RUN: usize = 0x4452_4143;
/// The longest search the tray counts a pick for, in bytes.
const MAX_QUERY: usize = 1000;

/// What an action runs with.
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

/// How an action shares the tray with the others.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum How {
    /// Uses the clipboard, the keyboard or the screen, on the UI thread: one
    /// at a time, and refused while another runs.
    Exclusive,
    /// Exclusive, and acts on the selection in a specific window.
    Selection,
    /// Opens a program on its own thread (`jobs::launch`): never refused,
    /// and never in the way of anything else. Must not touch `ui`.
    Launch,
    /// Done at once on the UI thread, also while an exclusive one runs.
    Instant,
}

/// What an action does.
#[derive(Clone, Copy)]
pub enum Run {
    Job(fn(&Ctx) -> Result<(), String>),
    /// For [`How::Launch`]: the user may also decline it, which is neither a
    /// success nor an error.
    Launch(fn(&Ctx) -> LaunchOutcome),
}

pub struct Action {
    /// Stable: saved in drawer.ini.
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    /// More words the search bar finds it by, space-separated.
    pub keywords: &'static str,
    /// A Lucide icon bundled in `icons.rs`.
    pub icon: &'static str,
    pub how: How,
    /// Its drawer.ini key from before bindings, and the default it had then
    /// (also the default for a new install).
    pub legacy: Option<(&'static str, Hotkey)>,
    /// Offered in the search bar (toggling the bar from the bar isn't).
    pub in_bar: bool,
    pub run: Run,
}

const fn hk(mods: u32, vk: u32) -> Hotkey {
    Hotkey { mods, vk }
}

const CTRL_ALT: u32 = MOD_CONTROL | MOD_ALT;
const CTRL_SHIFT: u32 = MOD_CONTROL | MOD_SHIFT;

pub static ALL: [Action; 16] = [
    Action {
        id: "layout-swap",
        title: "Swap keyboard language",
        subtitle: "Retype the selection on the other layout (Hebrew \u{21c4} English)",
        keywords: "hebrew english layout retype language",
        icon: "languages",
        how: How::Selection,
        legacy: Some(("lang_hotkey", hk(CTRL_SHIFT, VK_F10 as u32))),
        in_bar: true,
        run: Run::Job(crate::lang_swap),
    },
    Action {
        id: "caps-swap",
        title: "Flip Caps Lock on the selection",
        subtitle: "Retype the selection with Caps Lock flipped",
        keywords: "caps lock case upper lower retype",
        icon: "case-sensitive",
        how: How::Selection,
        legacy: Some(("caps_hotkey", hk(CTRL_SHIFT, VK_F11 as u32))),
        in_bar: true,
        run: Run::Job(crate::caps_swap),
    },
    Action {
        id: "clean-selection",
        title: "Clean up the selected text",
        subtitle: "Fix typos, punctuation and filler words in place",
        keywords: "cleanup clean fix typos grammar",
        icon: "sparkles",
        how: How::Selection,
        legacy: Some(("clean_hotkey", hk(CTRL_ALT, 'C' as u32))),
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
        legacy: Some(("ocr_hotkey", hk(CTRL_ALT, 'O' as u32))),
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
        legacy: Some(("ocr_clean_hotkey", hk(CTRL_ALT, 'P' as u32))),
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
        legacy: Some(("screenshot_hotkey", hk(CTRL_ALT, 'S' as u32))),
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
        legacy: Some(("dictate_hotkey", hk(CTRL_ALT, 'D' as u32))),
        in_bar: true,
        run: Run::Job(crate::dictation::toggle),
    },
    Action {
        id: "dictations",
        title: "Dictation history",
        subtitle: "What was dictated: copy it, or transcribe it again",
        keywords: "dictation history voice speech recordings transcripts",
        icon: "mic",
        how: How::Instant,
        legacy: None,
        in_bar: true,
        run: Run::Job(crate::dictation::toggle_window),
    },
    Action {
        id: "terminal",
        title: "Open Terminal here",
        subtitle: "Windows Terminal in the active Explorer folder",
        keywords: "terminal shell console cmd powershell wt",
        icon: "square-terminal",
        how: How::Launch,
        legacy: Some(("terminal_hotkey", hk(CTRL_ALT, 'T' as u32))),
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
        legacy: Some(("zip_hotkey", hk(CTRL_ALT, 'X' as u32))),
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
        legacy: Some(("zed_hotkey", hk(CTRL_ALT, 'Z' as u32))),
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
        legacy: None,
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
        legacy: None,
        in_bar: true,
        run: Run::Job(|_| crate::spotlight::toggle_mode(crate::spotlight::control::Mode::Convert)),
    },
    Action {
        id: "search-bar",
        title: "Search bar",
        subtitle: "Show or hide the search bar",
        keywords: "spotlight search launcher",
        icon: "text-search",
        how: How::Instant,
        legacy: Some(("spotlight_hotkey", hk(MOD_ALT, VK_SPACE as u32))),
        in_bar: false,
        run: Run::Job(crate::jobs::search_bar),
    },
    Action {
        id: "clipboard",
        title: "Clipboard history",
        subtitle: "Find what was copied before and copy it again",
        keywords: "clipboard history paste copied images files text",
        icon: "clipboard-list",
        how: How::Instant,
        legacy: Some(("clipboard_hotkey", hk(CTRL_ALT, 'V' as u32))),
        in_bar: true,
        run: Run::Job(crate::clipboard::toggle),
    },
    Action {
        id: "settings",
        title: "Open Drawer settings",
        subtitle: "Shortcuts, OCR, cleanup and search settings",
        keywords: "drawer settings preferences options config",
        icon: "settings",
        how: How::Instant,
        legacy: None,
        in_bar: true,
        run: Run::Job(crate::jobs::open_settings),
    },
];

pub fn find(id: &str) -> Option<&'static Action> {
    ALL.iter().find(|a| a.id == id)
}

/// The search item id for an action.
pub fn item_id(a: &Action) -> String {
    format!("{PREFIX}{}", a.id)
}

/// The action an item id names.
pub fn by_item_id(item_id: &str) -> Option<&'static Action> {
    find(item_id.strip_prefix(PREFIX)?)
}

/// The action as a bindable item.
pub fn saved(a: &Action) -> crate::spotlight::bias::Saved {
    crate::spotlight::bias::Saved { source: SOURCE.into(), id: item_id(a), title: a.title.into() }
}

/// From the search bar's process: asks the tray to run an action on the
/// window that was in front before the bar opened. The bar hides right
/// after; the tray waits for that and gives the focus back before running.
///
/// Ok means the tray took it, not that it's done. Only the tray hears how a
/// launch ends, so it counts the pick, once something opened: `picked` is the
/// search the action was found with.
pub fn ask_tray(a: &Action, picked: Option<&str>) -> Result<(), String> {
    if send_tray(COPYDATA_RUN, message(a, picked).as_bytes())? { Ok(()) } else { Err(format!("Drawer didn't take \"{}\".", a.title)) }
}

/// The action's id and, on a second line, the search.
fn message(a: &Action, picked: Option<&str>) -> String {
    picked.map_or(a.id.into(), |query| format!("{}\n{query}", a.id))
}

/// Sends the tray a tagged message, and lets it choose the window in front
/// next. Returns whether the tray took it.
pub fn send_tray(tag: usize, bytes: &[u8]) -> Result<bool, String> {
    use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let tray = crate::find_running();
    if tray.is_null() {
        return Err("Drawer isn't running, so it can't do that.".into());
    }
    unsafe {
        // We're in front now; let the tray hand the focus back.
        let mut pid = 0;
        GetWindowThreadProcessId(tray, &mut pid);
        AllowSetForegroundWindow(pid);
        let cds = COPYDATASTRUCT { dwData: tag, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut _ };
        let mut r = 0usize;
        let sent = SendMessageTimeoutW(tray, WM_COPYDATA, 0, &cds as *const _ as isize, SMTO_ABORTIFHUNG, 2000, &mut r);
        Ok(sent != 0 && r != 0)
    }
}

/// In the tray: a WM_COPYDATA's tag and content. The longest are lists of files.
///
/// # Safety
/// `lp` must be the LPARAM of a WM_COPYDATA message being handled.
pub unsafe fn copydata<'a>(lp: isize) -> Option<(usize, &'a [u8])> {
    let cds = &*(lp as *const windows_sys::Win32::System::DataExchange::COPYDATASTRUCT);
    if cds.lpData.is_null() || cds.cbData > 1 << 20 {
        return None;
    }
    Some((cds.dwData, std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)))
}

/// An action the bar asks the tray for.
pub struct Asked {
    pub action: &'static Action,
    /// Of a launch: the search it was picked from, to count once it opened.
    pub picked: Option<String>,
}

/// In the tray: what the bar asks for, checked against the list (any process
/// can send one). A search that isn't one line of text isn't counted.
pub fn asked(bytes: &[u8]) -> Option<Asked> {
    let text = std::str::from_utf8(bytes).ok()?;
    let (id, query) = text.split_once('\n').map_or((text, None), |(id, q)| (id, Some(q)));
    let action = find(id)?;
    let picked = query.filter(|q| action.how == How::Launch && q.len() <= MAX_QUERY && !q.contains(char::is_control));
    Some(Asked { action, picked: picked.map(String::from) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::AssetSource as _;

    #[test]
    fn ids_are_unique_and_stable() {
        let mut ids: Vec<&str> = ALL.iter().map(|a| a.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), ALL.len());
        for a in &ALL {
            assert!(a.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "{}", a.id);
            assert_eq!(by_item_id(&item_id(a)).map(|x| x.id), Some(a.id));
        }
        assert!(find("settings").is_some());
        assert!(by_item_id("C:\\action:zed").is_none());
    }

    #[test]
    fn every_action_has_a_bundled_icon() {
        for a in &ALL {
            let path = format!("icons/{}.svg", a.icon);
            assert!(matches!(crate::icons::Assets.load(&path), Ok(Some(_))), "{} uses {}, not bundled", a.id, a.icon);
        }
    }

    #[test]
    fn only_launches_run_on_their_own_thread() {
        let launches: Vec<&str> = ALL.iter().filter(|a| a.how == How::Launch).map(|a| a.id).collect();
        assert_eq!(launches, ["terminal", "7zip", "zed", "zoom-room"]);
        for a in &ALL {
            assert_eq!(matches!(a.run, Run::Launch(_)), a.how == How::Launch, "{}", a.id);
        }
        // These show a window of ours; a cleanup must not hold them up.
        for id in ["search-bar", "clipboard", "settings"] {
            assert_eq!(find(id).unwrap().how, How::Instant);
        }
    }

    #[test]
    fn the_tray_checks_what_it_is_asked() {
        let zed = find("zed").unwrap();
        fn ask(a: &Action, picked: Option<&str>) -> Option<(&'static str, Option<String>)> {
            asked(message(a, picked).as_bytes()).map(|x| (x.action.id, x.picked))
        }
        assert_eq!(ask(zed, None), Some(("zed", None)));
        assert_eq!(ask(zed, Some("open שלום")), Some(("zed", Some("open שלום".into()))));
        // The bar counts the others itself.
        assert_eq!(ask(find("ocr").unwrap(), Some("ocr")), Some(("ocr", None)));
        // These run, but aren't counted.
        for bad in ["a\nb".to_string(), "a\0".into(), "x".repeat(MAX_QUERY + 1)] {
            assert_eq!(ask(zed, Some(&bad)), Some(("zed", None)));
        }
        for bad in [&b""[..], b"nope", b"nope\nzed", b"zed ", b"\xff"] {
            assert!(asked(bad).is_none());
        }
    }

    #[test]
    fn legacy_keys_are_unique() {
        let mut keys: Vec<&str> = ALL.iter().filter_map(|a| a.legacy.map(|l| l.0)).collect();
        let n = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), n);
    }
}
