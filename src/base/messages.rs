//! What the tray and the GPUI process (search window, Settings) ask of each
//! other, and how it gets there: a WM_COPYDATA with one tag, holding the
//! message as JSON. [`to_tray`] and [`to_window`] send, [`received`] reads.
//!
//! Any process can send one, so the receiver checks what's asked before it
//! accepts. It answers while the sender waits, so it only checks and queues:
//! accepted never means done.
//!
//! At the end of the way in, what the tray's own threads post to its window.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use windows_sys::core::{w, PCWSTR};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The tag: "DR" and the version of the messages. A build that gives one of
/// them another meaning takes the next number, and refuses the others'.
const TAG: usize = 0x4452_0001;
/// The longest message, in bytes. The longest are lists of files.
const MAX: usize = 1 << 20;
/// The class of the tray's window.
pub const TRAY_CLASS: PCWSTR = w!("DrawerMsgWindow");
/// The class of the GPUI process's message-only window.
pub const WINDOW_CLASS: PCWSTR = w!("DrawerSpotlightControl");

/// The search window's title; the tray finds the window by it.
pub const SEARCH_TITLE: &str = "Drawer Spotlight";

/// The search window, if its process is running.
pub fn search_window() -> HWND {
    find_titled(SEARCH_TITLE)
}

/// One of our windows, in whichever of our processes.
pub fn find_titled(title: &str) -> HWND {
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    unsafe { FindWindowW(null(), title.as_ptr()) }
}

/// How many requests of other processes may wait in one queue.
pub const MAX_WAITING: usize = 64;

/// Something to do with an entry of a list, by its id; the id is empty if it's
/// about all of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request<V> {
    pub what: V,
    pub id: String,
}

/// To the tray's process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ToTray {
    /// Run a global command, on the window the search bar was opened over.
    Run {
        /// Its whole id, as in the registry: `action:zed`.
        command: String,
        /// Of a launch: the search it was found with, to count once it opened.
        picked: Option<String>,
    },
    Clipboard(Request<ClipboardVerb>),
    Dictation(Request<DictationVerb>),
    Convert(Conversion),
    /// Run a command for texts (`patterns`) on a text of its form.
    Pattern { id: String, text: String },
    /// `interactive`: explains and asks first. Otherwise it saves the result.
    Calibrate { interactive: bool },
    /// The shortcuts are off while one of the windows records one. None: on.
    PauseHotkeys(Option<Recorder>),
    /// drawer.ini changed: load it.
    SettingsChanged {
        /// Whether copies should be recorded now. With it, the tray loads the
        /// settings before it answers, and accepts only if they say the same.
        expect_capture: Option<bool>,
    },
    Quit,
    /// The search window exists, and takes what it's asked from now on.
    WindowReady,
    /// As a click on the tray icon does.
    OpenSettings,
    /// Show this as an error: what the user asked for in a window failed after
    /// they closed it. A line break ends its title. No longer than [`MAX_TOLD`].
    Tell(String),
}

/// The most bytes of a [`ToTray::Tell`].
pub const MAX_TOLD: usize = 2000;

impl ToTray {
    /// [`ToTray::Tell`], cut off where it gets too long.
    pub fn tell(text: &str) -> ToTray {
        ToTray::Tell(text[..text.floor_char_boundary(MAX_TOLD)].into())
    }

    /// Whether the tray may choose the window in front next. The sender is in
    /// front, and what these start may need another window there.
    fn lends_foreground(&self) -> bool {
        match self {
            ToTray::Run { .. } | ToTray::Clipboard(_) | ToTray::Dictation(_) | ToTray::Convert(_) | ToTray::Pattern { .. } => true,
            ToTray::Calibrate { .. } | ToTray::PauseHotkeys(_) | ToTray::SettingsChanged { .. } | ToTray::Quit | ToTray::WindowReady | ToTray::OpenSettings | ToTray::Tell(_) => false,
        }
    }

    fn wait_ms(&self) -> u32 {
        match self {
            ToTray::SettingsChanged { .. } => 1000, // the switch in Settings waits for it
            _ => TO_TRAY_MS,
        }
    }
}

const TO_TRAY_MS: u32 = 2000;
/// Short: the tray's thread waits, and with it every shortcut and copy.
const TO_WINDOW_MS: u32 = 500;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardVerb {
    Copy,
    /// Text without its formatting, files as their paths, an image's text.
    CopyPlain,
    /// The text in an image goes to the clipboard.
    ReadImage,
    /// Each says what the user wants: what they saw may not be what is by now.
    Pin,
    Unpin,
    Remove,
    Clear,
    /// CopyQ's history comes in.
    ImportCopyq,
    /// One of the user's saved items (`crate::saved_texts`), by its id there.
    CopySaved,
    /// The same, if it's still the link it was when that was offered.
    CopySavedLink(LinkMark),
    /// A web address, which is the id.
    CopyUrl,
    /// What the text step with this id (`core::steps`) makes of its text goes
    /// to the clipboard. The entry stays as it is.
    Step(String),
    /// The same of a saved item.
    StepSaved(String),
}

/// Tells one link from another without saying it: it may hold a key. For the
/// processes of one build; another's never match, which only refuses.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkMark(u64);

impl LinkMark {
    pub fn of(link: &str) -> LinkMark {
        use std::hash::{DefaultHasher, Hash as _, Hasher as _};
        let mut h = DefaultHasher::new();
        link.hash(&mut h);
        LinkMark(h.finish())
    }
}

/// Requests are logged, and this is of what may be a key.
impl std::fmt::Debug for LinkMark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LinkMark")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DictationVerb {
    /// The cleaned-up text (the raw one if there's none) to the clipboard.
    Copy,
    CopyRaw,
    /// Transcribes the recording and cleans it up again.
    Again,
    /// It stays whatever the limit and Clear say, until it's Unkeep or Remove.
    /// Each says what the user wants, as the clipboard's Pin and Unpin do.
    Keep,
    Unkeep,
    /// The entry and its recording.
    Remove,
    /// All but the kept.
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Conversion {
    /// Each is a `convert::Job` as JSON, which checks it.
    Files(Vec<serde_json::Value>),
    /// PDFs into one, in this order.
    Combine(Vec<PathBuf>),
    /// A PDF into one for each of these ("1-3, 5"), or for each page.
    Separate(PathBuf, Option<String>),
}

/// The window that records a shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Recorder {
    Settings,
    Search,
}

/// To the GPUI process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToWindow {
    /// Show the search window in this mode, or hide it if it shows that.
    Toggle(Mode),
    /// On one of its pages, or as it is.
    Settings(Option<Page>),
    /// Read it again, if it shows. Hearing it once too often does no harm.
    /// Written as the list's name alone: see [`List`].
    #[serde(untagged)]
    Changed(List),
}

/// The lists that the tray writes and the windows show. Their names in a
/// message are whole messages of builds from before [`ToWindow::Changed`],
/// with the same [`TAG`]: a window of one still runs while drawer updates
/// itself, and would show an old list if it didn't know them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum List {
    #[serde(rename = "ClipboardChanged")]
    Clipboard,
    #[serde(rename = "DictationsChanged")]
    Dictations,
}

#[cfg(test)]
impl List {
    pub const ALL: [List; 2] = [List::Clipboard, List::Dictations];
}

impl ToWindow {
    /// We got the shortcut, so we may take the foreground: a window that is
    /// to show itself needs that. News of a change shows nothing.
    fn lends_foreground(&self) -> bool {
        match self {
            ToWindow::Toggle(_) | ToWindow::Settings(_) => true,
            ToWindow::Changed(_) => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendResult {
    /// It will be done (or tried); not that it is.
    Accepted,
    /// Or no answer in time. It may be done all the same, so don't send again.
    Refused,
    NotRunning,
}

impl SendResult {
    /// For the user, who hears `refused` if the tray refused it.
    pub fn or_refused(self, refused: impl Into<String>) -> Result<(), String> {
        match self {
            SendResult::Accepted => Ok(()),
            SendResult::Refused => Err(refused.into()),
            SendResult::NotRunning => Err("Drawer isn't running, so it can't do that.".into()),
        }
    }

    /// `warning`, for the user, unless the tray took it: what was asked for
    /// may not happen then, and nothing asks again.
    pub fn or_warn(self, warning: &str) -> Option<String> {
        (self != SendResult::Accepted).then(|| warning.into())
    }
}

/// When the tray didn't take a `SettingsChanged`.
pub const NOT_APPLIED: &str = "Saved, but Drawer hasn't applied it yet";
/// When the tray didn't take a `PauseHotkeys(None)`.
pub const STILL_PAUSED: &str = "Shortcuts are still paused";

const RECORDING: PCWSTR = w!("DrawerRecording");

/// Marks the window `h` while it records a shortcut. The tray looks for that
/// while its shortcuts are paused, so they come back even if it never hears
/// that the recording ended.
pub fn mark_recording(h: HWND, recording: bool) {
    unsafe {
        if recording {
            SetPropW(h, RECORDING, 1 as _);
        } else {
            RemovePropW(h, RECORDING);
        }
    }
}

/// Whether the window `h`, of any process, shows and records a shortcut.
pub fn is_recording(h: HWND) -> bool {
    unsafe { IsWindowVisible(h) != 0 && !GetPropW(h, RECORDING).is_null() }
}

const QUITTING: PCWSTR = w!("DrawerQuitting"); // on the tray's window

/// Marks the tray's window once it begins to quit. It's there until the last of
/// what it does is over, so that no other Drawer begins on the same files.
pub fn mark_quitting(tray: HWND) {
    unsafe { SetPropW(tray, QUITTING, 1 as _) };
}

/// Whether the tray, of any process, is about to be gone. It takes no request.
pub fn is_quitting(tray: HWND) -> bool {
    !tray.is_null() && unsafe { !GetPropW(tray, QUITTING).is_null() }
}

/// The tray's window, if it's running.
pub fn find_tray() -> HWND {
    unsafe { FindWindowW(TRAY_CLASS, null()) }
}

/// Asks the tray. Waits for its answer, not for the thing to be done.
#[cfg(not(test))]
pub fn to_tray(message: &ToTray) -> SendResult {
    send(find_tray(), message, message.lends_foreground(), message.wait_ms())
}

/// In tests, which must not reach the Drawer that runs on this PC. `asked` has
/// what this thread sent since it last looked.
#[cfg(test)]
pub fn to_tray(message: &ToTray) -> SendResult {
    ASKED.with_borrow_mut(|a| a.push(message.clone()));
    SendResult::Accepted
}

#[cfg(test)]
thread_local!(static ASKED: std::cell::RefCell<Vec<ToTray>> = const { std::cell::RefCell::new(Vec::new()) });

#[cfg(test)]
pub fn asked() -> Vec<ToTray> {
    ASKED.take()
}

/// Asks the GPUI process, from the tray's.
pub fn to_window(message: &ToWindow) -> SendResult {
    let window = unsafe { FindWindowExW(HWND_MESSAGE, null_mut(), WINDOW_CLASS, null()) };
    send(window, message, message.lends_foreground(), TO_WINDOW_MS)
}

/// From the thread of a list, after it's saved. If it isn't taken, no window
/// runs, which reads the list when it shows it; or the window is stuck, and may
/// show the old list until it's opened again or the next change.
pub fn changed(list: List) {
    to_window(&ToWindow::Changed(list));
}

fn send(to: HWND, message: &impl Serialize, lend_foreground: bool, wait_ms: u32) -> SendResult {
    if to.is_null() {
        return SendResult::NotRunning;
    }
    let Some(bytes) = encode(message) else { return SendResult::Refused };
    unsafe {
        if lend_foreground {
            let mut pid = 0;
            GetWindowThreadProcessId(to, &mut pid);
            AllowSetForegroundWindow(pid);
        }
        let data = COPYDATASTRUCT { dwData: TAG, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut _ };
        let mut accepted = 0usize;
        let sent = SendMessageTimeoutW(to, WM_COPYDATA, 0, &data as *const _ as LPARAM, SMTO_ABORTIFHUNG, wait_ms, &mut accepted);
        if sent != 0 && accepted != 0 { SendResult::Accepted } else { SendResult::Refused }
    }
}

/// On WM_COPYDATA: the message, if it's one of ours and whole. It's a copy,
/// good after the native message is gone. Answer 1 to accept it, else 0.
///
/// # Safety
/// `lp` must be the LPARAM of a WM_COPYDATA being handled.
pub unsafe fn received<T: DeserializeOwned>(lp: LPARAM) -> Option<T> {
    let data = unsafe { (lp as *const COPYDATASTRUCT).as_ref() }?;
    if data.dwData != TAG || data.lpData.is_null() || data.cbData as usize > MAX {
        return None;
    }
    decode(unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) })
}

fn encode(message: &impl Serialize) -> Option<Vec<u8>> {
    serde_json::to_vec(message).ok().filter(|b| b.len() <= MAX)
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    serde_json::from_slice(bytes).ok()
}

// What the tray's threads post to its window, without anything in it: each
// means that there's something in a queue. `main` has 6 and 12, `ui` 1.

/// A launch failed (`jobs::show_failures`).
pub const WM_LAUNCH_FAILED: u32 = WM_APP + 7;
/// A window asked for something of the copies (`clipboard::next_request`), or
/// something it asked for failed.
pub const WM_CLIPBOARD_ASKED: u32 = WM_APP + 8;
/// News from dictation's threads, or a text to paste (`dictation::session`).
pub const WM_DICTATION: u32 = WM_APP + 9;
/// A task has something to say (`tasks`).
pub const WM_TASK: u32 = WM_APP + 11;

/// The pages of Settings, in the order it lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Page {
    Shortcuts,
    Search,
    /// Written as an older build's tray has it.
    #[serde(rename = "Clipboard")]
    History,
    Dictation,
    Language,
    Refinement,
    Ocr,
    OpenHere,
    Zip,
    Programs,
    Drawer,
}

impl Page {
    #[cfg_attr(not(test), allow(dead_code))]
    pub const ALL: [Page; 11] =
        [Page::Shortcuts, Page::Search, Page::History, Page::Dictation, Page::Language, Page::Refinement, Page::Ocr, Page::OpenHere, Page::Zip, Page::Programs, Page::Drawer];
}

/// What the window shows. The two for the History are written as they were when
/// it was two windows: while Drawer updates itself, a window and a tray of
/// different builds may talk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Search,
    /// All of the History: copies and dictations.
    #[serde(rename = "Clipboard")]
    History,
    /// The History, on the dictations.
    #[serde(rename = "Dictation")]
    Dictations,
    Convert,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Search, Mode::History, Mode::Dictations, Mode::Convert];
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn every_to_tray() -> Vec<ToTray> {
        let mut all = vec![
            ToTray::Run { command: "action:zed".into(), picked: None },
            ToTray::Run { command: "action:zed".into(), picked: Some("open שלום\t\"x\"".into()) },
            ToTray::Convert(Conversion::Files(vec![serde_json::json!({ "file": r"C:\שלום\a 'b'.mov", "crop": [0.25, 0.0, 0.5, 1.0], "trim": null })])),
            ToTray::Convert(Conversion::Combine(vec![r"C:\b.pdf".into(), r"C:\a.pdf".into()])),
            ToTray::Convert(Conversion::Separate("a.pdf".into(), Some("1-3, 5".into()))),
            ToTray::Convert(Conversion::Separate("a.pdf".into(), None)),
            ToTray::Pattern { id: "pattern:youtube-video".into(), text: "https://youtu.be/x\ty\nz".into() },
            ToTray::Quit,
            ToTray::WindowReady,
            ToTray::OpenSettings,
            ToTray::Tell("Not saved\nשלום".into()),
        ];
        all.extend([true, false].map(|interactive| ToTray::Calibrate { interactive }));
        all.extend([None, Some(Recorder::Settings), Some(Recorder::Search)].map(ToTray::PauseHotkeys));
        all.extend([None, Some(true), Some(false)].map(|expect_capture| ToTray::SettingsChanged { expect_capture }));
        use ClipboardVerb as C;
        all.extend([C::Copy, C::CopyPlain, C::ReadImage, C::Pin, C::Unpin, C::Remove, C::Clear, C::ImportCopyq, C::CopySaved, C::CopySavedLink(LinkMark(u64::MAX)), C::CopyUrl, C::Step("x".into()), C::StepSaved("x".into())].map(|what| ToTray::Clipboard(Request { what, id: "1-1".into() })));
        use DictationVerb as D;
        all.extend([D::Copy, D::CopyRaw, D::Again, D::Keep, D::Unkeep, D::Remove, D::Clear].map(|what| ToTray::Dictation(Request { what, id: "1-1".into() })));
        all
    }

    fn every_to_window() -> Vec<ToWindow> {
        let mut all = vec![ToWindow::Settings(None)];
        all.extend(List::ALL.map(ToWindow::Changed));
        all.extend(Mode::ALL.map(ToWindow::Toggle));
        all.extend(Page::ALL.map(|p| ToWindow::Settings(Some(p))));
        all
    }

    #[test]
    fn every_message_arrives_as_it_was_sent() {
        for m in every_to_tray() {
            assert_eq!(decode(&encode(&m).unwrap()), Some(m));
        }
        for m in every_to_window() {
            assert_eq!(decode(&encode(&m).unwrap()), Some(m));
        }
    }

    /// A build that's being replaced writes `json` for `message`, and reads it.
    fn as_ever<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(message: T, json: &str) {
        assert_eq!(String::from_utf8(encode(&message).unwrap()).unwrap(), json);
        assert_eq!(decode(json.as_bytes()), Some(message));
    }

    #[test]
    fn a_request_is_written_as_ever() {
        use {ClipboardVerb as C, DictationVerb as D};
        for (what, json) in [
            (C::Copy, r#""Copy""#),
            (C::CopyPlain, r#""CopyPlain""#),
            (C::ReadImage, r#""ReadImage""#),
            (C::Pin, r#""Pin""#),
            (C::Unpin, r#""Unpin""#),
            (C::Remove, r#""Remove""#),
            (C::Clear, r#""Clear""#),
            (C::ImportCopyq, r#""ImportCopyq""#),
            (C::CopySaved, r#""CopySaved""#),
            (C::CopyUrl, r#""CopyUrl""#),
            (C::Step("x".into()), r#"{"Step":"x"}"#),
            (C::StepSaved("x".into()), r#"{"StepSaved":"x"}"#),
        ] {
            as_ever(ToTray::Clipboard(Request { what, id: "1-1".into() }), &format!(r#"{{"Clipboard":{{"what":{json},"id":"1-1"}}}}"#));
        }
        for (what, json) in [(D::Copy, "Copy"), (D::CopyRaw, "CopyRaw"), (D::Again, "Again"), (D::Keep, "Keep"), (D::Unkeep, "Unkeep"), (D::Remove, "Remove"), (D::Clear, "Clear")] {
            as_ever(ToTray::Dictation(Request { what, id: String::new() }), &format!(r#"{{"Dictation":{{"what":"{json}","id":""}}}}"#));
        }
    }

    #[test]
    fn news_for_a_window_is_written_as_ever() {
        as_ever(ToWindow::Changed(List::Clipboard), r#""ClipboardChanged""#);
        as_ever(ToWindow::Changed(List::Dictations), r#""DictationsChanged""#);
        as_ever(ToWindow::Toggle(Mode::History), r#"{"Toggle":"Clipboard"}"#);
        as_ever(ToWindow::Toggle(Mode::Dictations), r#"{"Toggle":"Dictation"}"#);
        as_ever(ToWindow::Settings(None), r#"{"Settings":null}"#);
        as_ever(ToWindow::Settings(Some(Page::History)), r#"{"Settings":"Clipboard"}"#);
        as_ever(ToWindow::Settings(Some(Page::Ocr)), r#"{"Settings":"Ocr"}"#);
    }

    #[test]
    fn what_is_told_is_cut_where_a_letter_ends() {
        let ToTray::Tell(short) = ToTray::tell("a\nb") else { panic!() };
        assert_eq!(short, "a\nb");
        let ToTray::Tell(long) = ToTray::tell(&format!("a{}", "ש".repeat(MAX_TOLD))) else { panic!() };
        assert_eq!((long.len(), long.chars().last()), (MAX_TOLD - 1, Some('ש')));
    }

    #[test]
    fn a_link_s_mark_says_nothing_of_it() {
        let mark = LinkMark::of("https://a.b/?key=1");
        assert!(mark == LinkMark::of("https://a.b/?key=1") && mark != LinkMark::of("https://a.b/?key=2"));
        assert_eq!(format!("{:?}", ClipboardVerb::CopySavedLink(mark)), "CopySavedLink(LinkMark)");
    }

    #[test]
    fn what_is_not_a_message_is_refused() {
        for bad in [&b""[..], b"zed", b"3", b"{}", b"\xff", br#""Nope""#, br#""Quit" "Quit""#, br#"{"Run":{}}"#, br#"{"Run":{"command":"zed","args":[]}}"#, br#"{"Clipboard":{"what":"Burn","id":""}}"#, br#"{"Clipboard":{"what":"Clear"}}"#, br#"{"Dictation":{"what":"Clear","id":"","x":1}}"#, br#"{"PauseHotkeys":1}"#] {
            assert_eq!(decode::<ToTray>(bad), None, "{}", String::from_utf8_lossy(bad));
        }
        for bad in [&b""[..], br#"{"Toggle":"Nope"}"#, br#"{"Settings":3}"#, br#"{"Changed":"ClipboardChanged"}"#, br#""Clipboard""#, br#""Quit""#] {
            assert_eq!(decode::<ToWindow>(bad), None, "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn only_what_needs_the_foreground_gets_it() {
        for m in every_to_tray() {
            let want = matches!(m, ToTray::Run { .. } | ToTray::Clipboard(_) | ToTray::Dictation(_) | ToTray::Convert(_) | ToTray::Pattern { .. });
            assert_eq!(m.lends_foreground(), want, "{m:?}");
        }
        for m in every_to_window() {
            assert_eq!(m.lends_foreground(), !matches!(m, ToWindow::Changed(_)), "{m:?}");
        }
    }

    #[test]
    fn each_answer_has_its_words() {
        assert_eq!(SendResult::Accepted.or_refused("no"), Ok(()));
        assert_eq!(SendResult::Refused.or_refused("no"), Err("no".into()));
        assert!(SendResult::NotRunning.or_refused("no").unwrap_err().contains("isn't running"));
    }

    #[test]
    fn only_what_the_tray_took_goes_without_a_warning() {
        for warning in [NOT_APPLIED, STILL_PAUSED] {
            assert_eq!(SendResult::Accepted.or_warn(warning), None);
            for answer in [SendResult::Refused, SendResult::NotRunning] {
                assert_eq!(answer.or_warn(warning).as_deref(), Some(warning));
            }
        }
    }

    #[test]
    fn the_tray_waits_shorter_than_the_windows_do() {
        assert_eq!((TO_WINDOW_MS, TO_TRAY_MS), (500, 2000));
        for m in every_to_tray() {
            assert_eq!(m.wait_ms(), if matches!(m, ToTray::SettingsChanged { .. }) { 1000 } else { TO_TRAY_MS }, "{m:?}");
        }
    }

    #[test]
    fn a_window_records_while_it_is_marked_and_shown() {
        // Shown as far as Windows says, but of no size and off the screen.
        let h = unsafe { CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), null(), WS_POPUP | WS_VISIBLE, -9000, -9000, 0, 0, null_mut(), null_mut(), null_mut(), null()) };
        assert!(!h.is_null() && !is_recording(h));
        mark_recording(h, true);
        assert!(is_recording(h));
        unsafe { ShowWindow(h, SW_HIDE) };
        assert!(!is_recording(h));
        unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        assert!(is_recording(h));
        mark_recording(h, false);
        assert!(!is_recording(h));
        unsafe { DestroyWindow(h) };
        assert!(!is_recording(h) && !is_recording(null_mut()));
    }

    fn read(tag: usize, bytes: &[u8]) -> Option<ToTray> {
        let data = COPYDATASTRUCT { dwData: tag, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut _ };
        unsafe { received(&data as *const _ as LPARAM) }
    }

    #[test]
    fn only_our_tag_and_no_more_than_the_limit() {
        assert_eq!(read(TAG, br#""Quit""#), Some(ToTray::Quit));
        for tag in [0, TAG + 1, 0x4452_4143, 0x4452_434C, 0x4452_4454, 0x4452_4356, 0x4452_5054] {
            assert_eq!(read(tag, br#""Quit""#), None, "{tag:x}");
        }
        // Spaces around it are fine in JSON, so only the length is wrong.
        let padded = |n: usize| [br#""Quit""#.to_vec(), vec![b' '; n - 6]].concat();
        assert_eq!(read(TAG, &padded(MAX)), Some(ToTray::Quit));
        assert_eq!(read(TAG, &padded(MAX + 1)), None);
        let nothing = COPYDATASTRUCT { dwData: TAG, cbData: 6, lpData: null_mut() };
        assert_eq!(unsafe { received::<ToTray>(&nothing as *const _ as LPARAM) }, None);
        assert_eq!(unsafe { received::<ToTray>(0) }, None);
        // Nor is one that long sent.
        assert!(encode(&ToTray::Pattern { id: String::new(), text: "x".repeat(MAX) }).is_none());
    }

    thread_local!(static GOT: RefCell<Vec<ToTray>> = const { RefCell::new(Vec::new()) });

    /// Takes everything but a Quit.
    unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: usize, lp: LPARAM) -> isize {
        if msg != WM_COPYDATA {
            return unsafe { DefWindowProcW(h, msg, wp, lp) };
        }
        let Some(m) = (unsafe { received::<ToTray>(lp) }).filter(|m| *m != ToTray::Quit) else { return 0 };
        GOT.with_borrow_mut(|g| g.push(m));
        1
    }

    #[test]
    fn a_window_takes_refuses_or_is_not_there() {
        const CLASS: PCWSTR = w!("DrawerMessagesTest");
        let make = || unsafe {
            let wc = WNDCLASSW { lpfnWndProc: Some(proc_), lpszClassName: CLASS, ..std::mem::zeroed() };
            RegisterClassW(&wc);
            CreateWindowExW(0, CLASS, null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), null_mut(), null())
        };
        let h = make();
        assert!(!h.is_null());
        let ask = |h, m: &ToTray| send(h, m, false, 200);
        let all: Vec<ToTray> = every_to_tray().into_iter().filter(|m| *m != ToTray::Quit).collect();
        for m in &all {
            assert_eq!(ask(h, m), SendResult::Accepted);
        }
        assert_eq!(GOT.take(), all);
        assert_eq!(ask(h, &ToTray::Quit), SendResult::Refused);
        assert_eq!(ask(h, &ToTray::Pattern { id: String::new(), text: "x".repeat(MAX) }), SendResult::Refused);
        assert_eq!(ask(null_mut(), &ToTray::Quit), SendResult::NotRunning);
        unsafe { DestroyWindow(h) };
        // Gone between finding it and sending.
        assert_eq!(ask(h, &all[0]), SendResult::Refused);

        // One that doesn't answer in time.
        let (tx, rx) = std::sync::mpsc::channel();
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let stuck = std::thread::spawn(move || {
            tx.send(make() as isize).unwrap();
            let _ = wait.recv(); // no messages meanwhile
        });
        let h = rx.recv().unwrap() as HWND;
        assert_eq!(ask(h, &all[0]), SendResult::Refused);
        // Nor does the tray wait longer than it should.
        let asked = std::time::Instant::now();
        assert_eq!(send(h, &ToWindow::Changed(List::Dictations), false, TO_WINDOW_MS), SendResult::Refused);
        assert!(asked.elapsed() < std::time::Duration::from_millis(TO_TRAY_MS.into()));
        drop(done);
        stuck.join().unwrap();
        assert_eq!(GOT.take(), []);
    }
}
