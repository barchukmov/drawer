//! Requests shared by the tray and the GPUI process.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToTray {
    Run {
        id: String,
        /// Search text to count once a launch succeeds.
        picked: Option<String>,
    },
    Clipboard { what: ClipboardVerb, id: String },
    Dictation { what: DictationVerb, id: String },
    Convert(Conversion),
    Pattern { id: String, text: String },
    Calibrate { interactive: bool },
    PauseHotkeys(Option<Recorder>),
    SettingsChanged {
        /// When set, acceptance must confirm the tray's capture state.
        expect_capture: Option<bool>,
    },
    Quit,
    WindowReady,
    ShowTrayMenu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardVerb {
    Copy,
    CopyPlain,
    ReadImage,
    Pin,
    Remove,
    Clear,
    ImportCopyq,
    CopySaved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DictationVerb {
    Copy,
    CopyRaw,
    Again,
    Remove,
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Conversion {
    /// Each job uses the existing JSON shape and needs validation by the converter.
    Files(Vec<serde_json::Value>),
    Combine(Vec<PathBuf>),
    Separate(PathBuf, Option<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Recorder {
    Settings,
    Search,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToWindow {
    Toggle(Mode),
    Settings(Option<Page>),
    ClipboardChanged,
    DictationsChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SendResult {
    Accepted,
    Refused,
    NotRunning,
}

/// The pages of Settings, in the order it lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Page {
    Shortcuts,
    Search,
    Clipboard,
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
    pub const ALL: [Page; 11] =
        [Page::Shortcuts, Page::Search, Page::Clipboard, Page::Dictation, Page::Language, Page::Refinement, Page::Ocr, Page::OpenHere, Page::Zip, Page::Programs, Page::Drawer];
}

/// What the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Search,
    Clipboard,
    Dictation,
    Convert,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Search, Mode::Clipboard, Mode::Dictation, Mode::Convert];
}
