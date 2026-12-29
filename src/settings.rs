//! User settings, stored as `drawer.ini` next to the exe.

use crate::base::messages::{SendResult, ToTray};
use crate::base::refs::{ItemRef, Place};
use crate::base::storage;
use crate::bindings::{self, Binding};
use crate::openers::{self, Older, Opener};
use crate::optional::{self, Feature};
use crate::programs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// A global shortcut: RegisterHotKey MOD_* flags + virtual key. vk 0 = off.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Hotkey {
    pub mods: u32,
    pub vk: u32,
}

/// An API key. Debug output never shows it, so settings can be logged.
#[derive(Clone, Default, PartialEq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(if self.0.is_empty() { "<none>" } else { "<set>" })
    }
}

impl Secret {
    pub fn is_set(&self) -> bool {
        !self.0.is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Engine {
    /// Local model, but what isn't in Latin letters goes to the cloud when a cloud key is set.
    Auto,
    /// Always the local model.
    Fluid,
    /// Always Gemini / Claude.
    Cloud,
}

impl Engine {
    pub const ALL: [Engine; 3] = [Engine::Auto, Engine::Fluid, Engine::Cloud];
    pub fn name(self) -> &'static str {
        match self {
            Engine::Auto => "auto",
            Engine::Fluid => "fluid",
            Engine::Cloud => "cloud",
        }
    }
    fn parse(v: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.name().eq_ignore_ascii_case(v))
    }
}

/// A setting that's one of a few, each with its name in the file.
pub trait Choice: Copy + PartialEq + Send + 'static {
    const NAMES: &'static [(Self, &'static str)];

    fn name(self) -> &'static str {
        Self::NAMES.iter().find(|(c, _)| *c == self).map_or("", |(_, name)| name)
    }

    fn named(name: &str) -> Option<Self> {
        Self::NAMES.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)).map(|(c, _)| *c)
    }
}

/// The cloud service that's used when there's a key for both.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cloud {
    Gemini,
    Claude,
}

impl Choice for Cloud {
    const NAMES: &'static [(Self, &'static str)] = &[(Cloud::Gemini, "gemini"), (Cloud::Claude, "claude")];
}

/// How long a message stays up.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MessageTime {
    Short,
    Normal,
    Long,
}

impl Choice for MessageTime {
    const NAMES: &'static [(Self, &'static str)] = &[(MessageTime::Short, "short"), (MessageTime::Normal, "normal"), (MessageTime::Long, "long")];
}

/// Where on the screen messages show.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Corner {
    BottomRight,
    BottomLeft,
    TopRight,
    TopLeft,
}

impl Choice for Corner {
    const NAMES: &'static [(Self, &'static str)] =
        &[(Corner::BottomRight, "bottom-right"), (Corner::BottomLeft, "bottom-left"), (Corner::TopRight, "top-right"), (Corner::TopLeft, "top-left")];
}

/// One shortcut is off while this program is focused, so the program gets
/// the keys itself.
#[derive(Clone, Debug, PartialEq)]
pub struct OffRule {
    /// Exe name, e.g. `AfterFX.exe` (compared ignoring case).
    pub exe: String,
    /// The item (`Binding::item.id`) whose shortcut is off.
    pub item: String,
}

impl OffRule {
    /// A `shortcut_off=` value: `<exe>\t<item id>`.
    fn parse(v: &str) -> Option<OffRule> {
        let (exe, item) = v.split_once('\t')?;
        let (exe, item) = (exe.trim(), item.trim());
        (!exe.is_empty() && !item.is_empty()).then(|| OffRule { exe: exe.into(), item: item.into() })
    }

    /// The rules `terminal_skip=` meant: comma-separated exe names that
    /// kept the terminal shortcut.
    fn from_terminal_skip(v: &str) -> Vec<OffRule> {
        v.split(',').map(str::trim).filter(|exe| !exe.is_empty()).map(|exe| OffRule { exe: exe.into(), item: "action:terminal".into() }).collect()
    }
}

/// Whether `item`'s shortcut is off while `exe` is focused.
pub fn is_off(rules: &[OffRule], exe: &str, item: &str) -> bool {
    rules.iter().any(|r| r.exe.eq_ignore_ascii_case(exe) && r.item == item)
}

/// What reading the shortcuts takes to know of the commands, which stand above
/// the settings: `core::registry` is one. What's not among them is kept as it is.
pub trait Commands: Sync {
    /// The keys a place has until the user changes them.
    fn defaults(&self, place: Place) -> Vec<Binding>;
    /// Of those, the ones an older file gets, once (`Settings::shortcuts_known`).
    fn late(&self, place: Place) -> Vec<Binding>;
    /// What a command is called now: the file has its name from when its key was set.
    fn title(&self, _id: &str) -> Option<String> {
        None
    }
}

/// Until there are any, and in tests.
struct NoCommands;

impl Commands for NoCommands {
    fn defaults(&self, _: Place) -> Vec<Binding> {
        Vec::new()
    }

    fn late(&self, _: Place) -> Vec<Binding> {
        Vec::new()
    }
}

/// The commands, given once as each process starts, before it reads settings.
static COMMANDS: OnceLock<&'static dyn Commands> = OnceLock::new();

pub fn commands_from(list: &'static dyn Commands) {
    let _ = COMMANDS.set(list);
}

fn commands() -> &'static dyn Commands {
    COMMANDS.get().copied().unwrap_or(&NoCommands)
}

const PLACES: [Place; 4] = [Place::Anywhere, Place::Search, Place::Clipboard, Place::Dictation];

/// The commands that have had their default key now, as `shortcuts_known` has
/// them.
fn late_ids(commands: &dyn Commands) -> impl Iterator<Item = String> + use<'_> {
    PLACES.into_iter().flat_map(|p| commands.late(p)).map(|b| bindings::known_as(&b.item.id).to_string())
}

/// How a setting's value is read from the file, and written to it.
struct Codec<T> {
    /// None if it's not a value the setting can have: the setting then stays
    /// as it was, and the line stays in the file (`Unread`).
    read: fn(&str) -> Option<T>,
    print: fn(&T) -> String,
}

impl<T> Codec<T> {
    fn new(read: fn(&str) -> Option<T>, print: fn(&T) -> String) -> Self {
        Codec { read, print }
    }
}

fn flag() -> Codec<bool> {
    Codec::new(|v| Some(v == "1"), |on| (*on as u8).to_string())
}

fn number<T: std::str::FromStr + ToString>() -> Codec<T> {
    Codec::new(|v| v.parse().ok(), T::to_string)
}

/// A whole number, brought into this range.
fn between<const MIN: u32, const MAX: u32>() -> Codec<u32> {
    Codec::new(|v| v.parse::<u32>().ok().map(|n| n.clamp(MIN, MAX)), u32::to_string)
}

fn port() -> Codec<u16> {
    Codec::new(|v| v.parse::<u16>().ok().map(|n| n.max(LOWEST_PORT)), u16::to_string)
}

/// Below are the system's own.
pub const LOWEST_PORT: u16 = 1024;

fn choice<T: Choice>() -> Codec<T> {
    Codec::new(T::named, |c| c.name().into())
}

/// A text of several lines on one: `\n` is a line's end, `\\` a backslash.
fn lines() -> Codec<String> {
    Codec::new(|v| Some(unescape(v)), |s| s.replace("\r\n", "\n").replace('\r', "\n").trim().replace('\\', "\\\\").replace('\n', "\\n"))
}

fn unescape(v: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(v.len()), v.chars());
    while let Some(c) = rest.next() {
        match (c, rest.clone().next()) {
            ('\\', Some(next @ ('n' | '\\'))) => {
                out.push(if next == 'n' { '\n' } else { next });
                rest.next();
            }
            _ => out.push(c),
        }
    }
    out
}

fn text() -> Codec<String> {
    text_as(|v| Some(v.into()))
}

/// For what can't be nothing.
fn some_text() -> Codec<String> {
    text_as(|v| (!v.is_empty()).then(|| v.into()))
}

fn text_as(read: fn(&str) -> Option<String>) -> Codec<String> {
    Codec::new(read, String::clone)
}

fn features() -> Codec<Vec<Feature>> {
    Codec::new(|v| Some(optional::read(v)), |off| optional::print(off))
}

fn secret() -> Codec<Secret> {
    Codec::new(|v| Some(Secret(v.into())), |s| s.0.clone())
}

fn engine() -> Codec<Engine> {
    Codec::new(Engine::parse, |e| e.name().into())
}

/// A setting with one line in the file, as `parse` and `to_text` see it.
struct Value<S> {
    key: &'static str,
    /// The lines above it in the file.
    above: &'static str,
    /// False if the line's value couldn't be read.
    read: fn(&mut S, &str) -> bool,
    print: fn(&S) -> String,
}

/// Declares the settings. Each of the `values` is declared here and nowhere
/// else: its field, its default, its key in the file, how it's read and
/// written, and what to say above it. They're saved in this order. `others`
/// have more than a line each; `parse` and `to_text` know them by name.
macro_rules! settings {
    (
        $(#[$meta:meta])*
        pub struct $name:ident;
        others { $($(#[$other_doc:meta])* $other:ident: $other_type:ty = $other_default:expr;)* }
        values { $($(#[$doc:meta])* $field:ident: $type:ty = $default:expr, $key:literal as $codec:expr $(, above $above:literal)?;)* }
    ) => {
        $(#[$meta])*
        pub struct $name {
            $($(#[$other_doc])* pub $other: $other_type,)*
            $($(#[$doc])* pub $field: $type,)*
        }

        impl Default for $name {
            fn default() -> Self {
                $name { $($other: $other_default,)* $($field: $default,)* }
            }
        }

        impl $name {
            const VALUES: &'static [Value<$name>] = &[$(Value {
                key: $key,
                above: concat!($($above)?),
                read: |s, v| {
                    let codec: Codec<$type> = $codec;
                    (codec.read)(v).map(|value| s.$field = value).is_some()
                },
                print: |s| {
                    let codec: Codec<$type> = $codec;
                    (codec.print)(&s.$field)
                },
            }),*];
        }
    };
}

settings! {
    #[derive(Clone, Debug)]
    pub struct Settings;

    others {
        /// They're the user's: read from the file, or there's no file yet. If not,
        /// they stand in for ones that couldn't be read, and nothing may be
        /// deleted because of them.
        loaded_ok: bool = false;
        /// Keyboard shortcuts: actions, apps, files and folders (`bindings`).
        bindings: Vec<Binding> = bindings::first(commands().defaults(Place::Anywhere), &openers::first(), &programs::default_everything());
        /// What "Open with" has, as the user ordered it (`openers`).
        openers: Vec<Opener> = openers::first();
        /// The search bar's own, only while it's open.
        search_bindings: Vec<Binding> = commands().defaults(Place::Search);
        /// The History's, on a copy. Apart from those on a dictation, as the
        /// file always had them: the same keys may be for another thing there.
        clip_bindings: Vec<Binding> = commands().defaults(Place::Clipboard);
        /// The History's, on a dictation.
        dictation_bindings: Vec<Binding> = commands().defaults(Place::Dictation);
        /// The commands (by `bindings::known_as`) whose default key the user got
        /// already, and may have removed. Also of commands that aren't here now.
        shortcuts_known: Vec<String> = late_ids(commands()).collect();
        /// Shortcuts that are off while a program is focused.
        shortcuts_off: Vec<OffRule> = Vec::new();
        /// Exe names of programs whose copies the History never keeps.
        clip_skip: Vec<String> = Vec::new();
        /// What this version doesn't know, for the one that does.
        unknown: Unknown = Unknown::default();
        /// The values whose lines couldn't be read.
        unread: Vec<Unread> = Vec::new();
    }

    values {
        /// The user can turn each of these off; those that a later version adds are on.
        features_off: Vec<Feature> = Vec::new(), "features_off" as features(), above "\n; Features that are off, comma-separated\n";
        /// How long to wait for the app to put the selection on the clipboard.
        copy_ms: u64 = 400, "copy_ms" as number();
        /// Max wait for the app to pick up our text before pasting.
        ready_ms: u64 = 400, "ready_ms" as number();
        /// Wait after Ctrl+V before the user's clipboard is restored, for apps
        /// that fetched our text before the paste. Other apps signal their read.
        post_ms: u64 = 300, "post_ms" as number();

        vision_key: Secret = Secret::default(), "vision_key" as secret(),
            above "\n; OCR + text cleanup. API keys are stored here in plain text: keep this file private.\n";
        /// Comma-separated Vision language hints, e.g. "en,iw". Empty = auto-detect.
        vision_langs: String = String::new(), "vision_langs" as text(),
            above "; language hints, comma-separated (en, fr); empty = auto-detect\n";
        /// Local cap on Vision calls per calendar month (1,000 are free).
        vision_limit: u32 = 1000, "vision_limit" as number();
        engine: Engine = Engine::Auto, "cleanup_engine" as engine(), above "; auto | fluid | cloud\n";
        /// llama.cpp's llama-server.exe, downloaded separately.
        llama_server: String = String::new(), "llama_server" as text();
        /// GGUF model; defaults to FluidVoice's Fluid-1.1 Pico.
        fluid_model: String = String::new(), "fluid_model" as text();
        fluid_port: u16 = 47611, "fluid_port" as port();
        /// Stop llama-server after this many idle minutes (0 = never).
        fluid_idle_min: u32 = 15, "fluid_idle_minutes" as number();
        gemini_key: Secret = Secret::default(), "gemini_key" as secret();
        // TODO: gemini-2.5-flash is retired. The owner will choose what replaces it.
        gemini_model: String = "gemini-2.5-flash".into(), "gemini_model" as some_text();
        anthropic_key: Secret = Secret::default(), "anthropic_key" as secret();
        anthropic_model: String = "claude-haiku-5-5".into(), "anthropic_model" as some_text();
        cloud_first: Cloud = Cloud::Gemini, "cleanup_cloud" as choice(), above "; with a key for both: gemini | claude\n";
        /// With `Engine::Auto`, a text in another alphabet than Latin goes to the cloud, if there's a key.
        non_latin_cloud: bool = true, "cleanup_non_latin_to_cloud" as flag();
        /// What the models are told; empty = Drawer's own (`cleanup`).
        cloud_prompt: String = String::new(), "cleanup_prompt" as lines(),
            above "; the clean-up prompts, on one line: \\n is a new line, \\\\ a backslash; empty = Drawer's own\n";
        local_prompt: String = String::new(), "cleanup_prompt_local" as lines();

        /// Paths of the programs in `programs`; empty = Drawer looks for them.
        everything_exe: String = String::new(), "everything_exe" as text(),
            above "\n; Programs. Empty paths: Drawer looks for them.\n";
        seven_zip: String = String::new(), "seven_zip" as text();
        ffmpeg_exe: String = String::new(), "ffmpeg_exe" as text();
        yt_dlp_exe: String = String::new(), "yt_dlp_exe" as text();
        node_exe: String = String::new(), "node_exe" as text();
        /// Empty = Windows' Downloads. See `download_folder()`.
        download_dir: String = String::new(), "download_folder" as text(), above "\n; Folders. Empty: the usual one.\n";
        /// Save what's captured of the screen as a file too.
        screenshot_save: bool = false, "screenshot_save" as flag();
        /// Empty = Windows' Screenshots.
        screenshot_folder: String = String::new(), "screenshot_folder" as text();

        message_time: MessageTime = MessageTime::Normal, "message_time" as choice(), above "\n; Messages: short | normal | long, and the corner they show in\n";
        message_corner: Corner = Corner::BottomRight, "message_corner" as choice();

        search_results: u32 = 50, "search_results" as between::<10, 200>(), above "\n; Search\n";
        recent_searches: u32 = 100, "recent_searches" as between::<0, 1000>();

        /// Keep what's copied, for the History.
        clip_history: bool = true, "clipboard_history" as flag(), above "\n; History: what's copied\n";
        /// Copies kept, besides the pinned.
        clip_keep: u32 = 500, "clipboard_keep" as number();
        /// What the copied images may take of the disk, in MB.
        clip_image_mb: u32 = 1024, "clipboard_image_mb" as between::<50, 1_000_000>();

        /// Clean up what's dictated before pasting it.
        dictation_clean: bool = true, "dictation_cleanup" as flag(), above "\n; Dictation. Empty paths: where FluidVoice has them.\n";
        /// The microphone, by Windows' id for it (`dictation::mic`); empty = Windows' default.
        microphone: String = String::new(), "microphone" as text();
        /// Dictations kept, with their recordings.
        dictation_keep: u32 = 200, "dictation_keep" as number();
        /// A recording stops after this long.
        dictation_minutes: u32 = 10, "dictation_minutes" as between::<1, 60>();
        /// Held longer than this, the shortcut stops the recording when let go.
        dictation_hold_ms: u32 = 500, "dictation_hold_ms" as between::<200, 3000>();
        /// Paste the text, rather than only copy it.
        dictation_paste: bool = true, "dictation_paste" as flag();
        /// parakeet.dll and the model for it; empty = where FluidVoice has them
        /// (`dictation::engine::paths`).
        speech_dll: String = String::new(), "speech_engine" as text();
        speech_model: String = String::new(), "speech_model" as text();
    }
}

/// Lines this version can't read, whole and in order: a newer one's settings,
/// say, or a shortcut that isn't one. Debug output only counts them, as there's no knowing what they hold.
#[derive(Clone, Default)]
pub struct Unknown(Vec<String>);

impl std::fmt::Debug for Unknown {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "<{} lines>", self.0.len())
    }
}

/// The lines of a value that couldn't all be read. They're saved as they are
/// until the value is changed: writing what stands in for it over them would
/// lose what the user meant, and make a limit look chosen.
#[derive(Clone)]
pub struct Unread {
    key: &'static str,
    lines: Vec<String>,
    /// What's used instead, as it'd be written.
    stand_in: String,
}

impl std::fmt::Debug for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "<{}>", self.key)
    }
}

impl Settings {
    /// The file's lines for `value`, while they're what's to be saved.
    fn unread_lines(&self, value: &Value<Settings>) -> Option<&[String]> {
        let unread = self.unread.iter().find(|u| u.key == value.key)?;
        ((value.print)(self) == unread.stand_in).then_some(unread.lines.as_slice())
    }

    /// Whether the value under `key` is the user's, or a new install's.
    fn known(&self, key: &str) -> bool {
        self.loaded_ok && !self.is_unread(key)
    }

    fn is_unread(&self, key: &str) -> bool {
        Settings::VALUES.iter().any(|v| v.key == key && self.unread_lines(v).is_some())
    }

    fn list_of(&mut self, item: &ItemRef) -> &mut Vec<Binding> {
        match Place::of(&item.source) {
            Place::Anywhere => &mut self.bindings,
            Place::Search => &mut self.search_bindings,
            Place::Clipboard => &mut self.clip_bindings,
            Place::Dictation => &mut self.dictation_bindings,
        }
    }

    /// How many dictations to keep; None if that isn't known.
    pub fn dictation_limit(&self) -> Option<usize> {
        self.known("dictation_keep").then_some(self.dictation_keep as usize)
    }

    /// How many copies the History keeps, besides the kept; None
    /// if that isn't known.
    pub fn clipboard_limit(&self) -> Option<usize> {
        self.known("clipboard_keep").then_some(self.clip_keep as usize)
    }

    /// The most bytes the copied images may take; no limit if that isn't known.
    pub fn image_limit(&self) -> u64 {
        if self.is_unread("clipboard_image_mb") { u64::MAX } else { (self.clip_image_mb as u64) << 20 }
    }

    /// How many recent searches to keep; all if that isn't known.
    pub fn recent_limit(&self) -> usize {
        if self.is_unread("recent_searches") { usize::MAX } else { self.recent_searches as usize }
    }

    /// Whether the copies of a program aren't to be kept. `exe`: its path or name.
    pub fn skips_copies_of(&self, exe: &str) -> bool {
        let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
        !name.is_empty() && self.clip_skip.iter().any(|s| s.eq_ignore_ascii_case(name))
    }

    /// Where downloads go; None = Windows' Downloads. It may not exist (any more).
    pub fn download_folder(&self) -> Option<PathBuf> {
        folder(&self.download_dir)
    }

    /// Whether a shortcut's line couldn't be read, so there's no telling whose it is.
    fn has_unread_shortcut(&self) -> bool {
        self.unknown.0.iter().any(|line| line.split_once('=').is_some_and(|(k, _)| k.trim() == bindings::KEY))
    }

    /// The shortcut of an item, by id.
    pub fn shortcut_of(&self, id: &str) -> Option<Hotkey> {
        [&self.bindings, &self.search_bindings, &self.clip_bindings, &self.dictation_bindings].into_iter().find_map(|l| bindings::of(l, id)).map(|b| b.hotkey)
    }

    /// The shortcuts of Drawer's own windows.
    pub fn window_bindings(&self) -> Vec<Binding> {
        self.search_bindings.iter().chain(&self.clip_bindings).chain(&self.dictation_bindings).cloned().collect()
    }

    /// Gives `item` a shortcut. Returns the items that had it and lost it: more
    /// than one if it was used in several of our windows, and works anywhere
    /// now. A key of one of our windows can't take one that works anywhere:
    /// that one would go off in the window too. It leaves the other windows
    /// theirs, also the History's on its other kind of row.
    pub fn bind(&mut self, hotkey: Hotkey, item: ItemRef) -> Result<Vec<ItemRef>, String> {
        if Place::of(&item.source) != Place::Anywhere {
            if let Some(b) = self.bindings.iter().find(|b| b.hotkey == hotkey) {
                return Err(format!("{} is the shortcut for {} everywhere.", describe(hotkey), b.item.title));
            }
            return Ok(bindings::assign(self.list_of(&item), hotkey, item).into_iter().collect());
        }
        let mut lost: Vec<ItemRef> = bindings::assign(&mut self.bindings, hotkey, item).into_iter().collect();
        for list in [&mut self.search_bindings, &mut self.clip_bindings, &mut self.dictation_bindings] {
            lost.extend(list.extract_if(.., |b| b.hotkey == hotkey).map(|b| b.item));
        }
        Ok(lost)
    }

    pub fn is_on(&self, feature: Feature) -> bool {
        !self.features_off.contains(&feature)
    }

    pub fn turn(&mut self, feature: Feature, on: bool) {
        self.features_off.retain(|f| *f != feature);
        if !on {
            self.features_off.push(feature);
        }
    }

    /// Whether what's copied is kept.
    pub fn keeps_copies(&self) -> bool {
        self.clip_history && self.is_on(Feature::History)
    }

    /// The idle minutes after which this one's model goes. 0: it stays.
    pub fn unload_after(&self, feature: Feature) -> u32 {
        if self.is_on(feature) { self.fluid_idle_min } else { 1 }
    }

    pub fn cleans_dictations(&self) -> bool {
        self.dictation_clean && self.is_on(Feature::Cleanup)
    }

    /// Takes one out of "Open with", and its shortcut.
    pub fn remove_opener(&mut self, id: &str) {
        self.openers.retain(|o| o.id != id);
        bindings::remove(&mut self.bindings, id);
    }

    pub fn unbind(&mut self, item: &ItemRef) {
        bindings::remove(self.list_of(item), &item.id);
    }
}

/// A folder the user chose, if they did. A path that depends on where Drawer was
/// started from is none.
pub fn folder(set: &str) -> Option<PathBuf> {
    Some(PathBuf::from(set.trim())).filter(|p| p.is_absolute())
}

/// What this process goes by. Each change and each reading of the file has a
/// number of its own, in the order they began.
#[derive(Default)]
struct Current {
    settings: Option<Settings>,
    /// Whose the settings are.
    of: u64,
    last: u64,
}

impl Current {
    fn set(&mut self, s: Settings) {
        crate::base::redact::set([&s.vision_key.0, &s.gemini_key.0, &s.anthropic_key.0]);
        // In turn, so that what's told last is what's set.
        if let Some(tell) = ON_SET.get() {
            tell(&s);
        }
        (self.settings, self.of) = (Some(s), self.turn());
    }

    fn turn(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn set_read(&mut self, s: Settings, since: u64) {
        if self.of < since {
            self.set(s);
            self.of = since;
        }
    }
}

/// Hears of all settings that are set, given once as each process starts. It may
/// not ask for them itself.
static ON_SET: OnceLock<fn(&Settings)> = OnceLock::new();

pub fn when_set(tell: fn(&Settings)) {
    let _ = ON_SET.set(tell);
}

static CURRENT: Mutex<Current> = Mutex::new(Current { settings: None, of: 0, last: 0 });

pub fn get() -> Settings {
    CURRENT.lock().unwrap().settings.clone().unwrap_or_default()
}

pub fn set(s: Settings) {
    CURRENT.lock().unwrap().set(s);
}

/// To take before the file is read on another thread: see [`set_read`].
pub fn turn() -> u64 {
    CURRENT.lock().unwrap().turn()
}

/// Sets what was read from the file, unless they were changed `since` that began,
/// or read by one that began later: `s` may not have what the user changed.
pub fn set_read(s: Settings, since: u64) {
    CURRENT.lock().unwrap().set_read(s, since);
}

fn read_at(path: &Path) -> Result<Settings, String> {
    from_file(storage::read(path).map_err(|e| e.to_string())?.as_deref(), path)
}

/// `text` is what's in the file at `path`, None if there is none.
fn from_file(text: Option<&str>, path: &Path) -> Result<Settings, String> {
    let Some(text) = text else { return Ok(Settings { loaded_ok: true, ..Settings::default() }) };
    if text.lines().any(|line| !line.trim_start().starts_with(';') && line.contains('=')) {
        Ok(parse(text, commands()))
    } else {
        Err(format!("No settings could be read from {}.", path.display()))
    }
}

fn path() -> Result<PathBuf, String> {
    std::env::current_exe().map(|p| p.with_file_name("drawer.ini")).map_err(|e| e.to_string())
}

pub fn try_load() -> Result<Settings, String> {
    read_at(&path()?)
}

/// Startup and read-only lookups. Reload uses try_load to keep the last good snapshot.
pub fn load() -> Settings {
    or_defaults(try_load())
}

#[cfg(test)]
pub fn load_at(path: &Path) -> Settings {
    or_defaults(read_at(path))
}

/// As settings are read from a file, with these commands.
#[cfg(test)]
pub fn read_with(text: &str, commands: &dyn Commands) -> Settings {
    parse(text, commands)
}

fn or_defaults(read: Result<Settings, String>) -> Settings {
    read.unwrap_or_else(|_| {
        crate::log!("could not load settings");
        Settings { clip_history: false, ..Settings::default() }
    })
}

/// How the tray is told, given once as each process starts.
static TELL: OnceLock<fn(&ToTray) -> SendResult> = OnceLock::new();

pub fn tell_with(tell: fn(&ToTray) -> SendResult) {
    let _ = TELL.set(tell);
}

/// The only place that tells the tray.
fn tell(message: &ToTray) -> SendResult {
    TELL.get().map_or(SendResult::NotRunning, |tell| tell(message))
}

/// Changes the settings as they are on disk now, saves them, and has the tray
/// apply them. Returns them with what `change` did.
pub fn edit<T>(change: impl FnOnce(&mut Settings) -> Result<T, String>) -> Result<(Settings, T), String> {
    edit_confirmed(|_| false, change).map(|(s, result, _)| (s, result))
}

/// As `edit`, with the tray's answer last. If `confirm` says so of the saved
/// settings, it's whether the tray now records copies, or not, as they say.
/// They're saved whatever it is.
pub fn edit_confirmed<T>(confirm: impl FnOnce(&Settings) -> bool, change: impl FnOnce(&mut Settings) -> Result<T, String>) -> Result<(Settings, T, SendResult), String> {
    edit_and_tell(&path()?, confirm, change, |s, message| {
        // In this process at once, even if the tray can't read them just now.
        set(s.clone());
        tell(message)
    })
}

fn edit_and_tell<T>(
    path: &Path,
    confirm: impl FnOnce(&Settings) -> bool,
    change: impl FnOnce(&mut Settings) -> Result<T, String>,
    tell: impl FnOnce(&Settings, &ToTray) -> SendResult,
) -> Result<(Settings, T, SendResult), String> {
    let (s, result) = edit_at(path, change)?;
    let expect_capture = confirm(&s).then(|| s.keeps_copies());
    let answer = tell(&s, &ToTray::SettingsChanged { expect_capture });
    Ok((s, result, answer))
}

fn edit_at<T>(path: &Path, change: impl FnOnce(&mut Settings) -> Result<T, String>) -> Result<(Settings, T), String> {
    let mut done = None;
    storage::edit(path, |old| {
        let mut s = from_file(old, path)?;
        let result = change(&mut s)?;
        let text = to_text(&s);
        done = Some((s, result));
        Ok(text)
    })
    .map_err(|e| e.to_string())?;
    Ok(done.expect("a saved edit has a result"))
}

/// Adds what a line of a list says. False if it couldn't be read.
fn add<T>(list: &mut Vec<T>, read: Option<T>) -> bool {
    let was_read = read.is_some();
    list.extend(read);
    was_read
}

/// Settings from drawer.ini's text; defaults for what it doesn't say. Looks at
/// nothing but the text. A shortcut to a command that isn't there is kept.
fn parse(text: &str, commands: &dyn Commands) -> Settings {
    let mut s = Settings { loaded_ok: true, ..Settings::default() };
    let mut found = Vec::new();
    let mut found_saved = false;
    let mut search = Vec::new();
    let (mut dictation, mut dictation_saved) = (Vec::new(), false);
    let mut known: Vec<String> = Vec::new();
    let mut search_saved = false;
    let mut clip = Vec::new();
    let mut clip_saved = false;
    let mut off = Vec::new();
    let mut off_saved = false;
    let (mut open, mut open_saved, mut older, mut is_older) = (Vec::new(), false, Older::default(), false);
    // The lines of the values, and whose couldn't be read.
    let (mut value_lines, mut bad) = (Vec::new(), Vec::new());
    // An editor may have put a byte order mark first.
    for line in text.trim_start_matches('\u{feff}').lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with(';')) {
        let Some((k, v)) = line.split_once('=') else {
            s.unknown.0.push(line.into());
            continue;
        };
        let v = v.trim();
        let mark = |saved: &mut bool| {
            *saved = true;
            true
        };
        let was_read = match k.trim() {
            bindings::KEY => add(&mut found, bindings::parse(v)),
            bindings::SAVED_KEY => mark(&mut found_saved),
            "search_shortcut" => add(&mut search, bindings::parse(v)),
            "search_shortcuts_saved" => mark(&mut search_saved),
            "dictation_shortcut" => add(&mut dictation, bindings::parse(v)),
            "dictation_shortcuts_saved" => mark(&mut dictation_saved),
            "shortcuts_known" => {
                known.extend(v.split(',').map(str::trim).filter(|id| !id.is_empty()).map(String::from));
                true
            }
            "clipboard_shortcut" => add(&mut clip, bindings::parse(v)),
            "clipboard_shortcuts_saved" => mark(&mut clip_saved),
            "shortcut_off" => add(&mut off, OffRule::parse(v)),
            "shortcuts_off_saved" => mark(&mut off_saved),
            "clipboard_skip" => add(&mut s.clip_skip, (!v.is_empty()).then(|| v.into())),
            openers::KEY => add(&mut open, Opener::parse(v)),
            openers::SAVED_KEY => mark(&mut open_saved),
            // From before the list. They're in it once it's saved.
            k @ ("terminal_folder" | "zed_exe" | "zoom_room") => {
                *match k {
                    "zed_exe" => &mut older.zed_exe,
                    "zoom_room" => &mut older.zoom_room,
                    _ => &mut older.terminal_folder,
                } = v.into();
                mark(&mut is_older)
            }
            // Hebrew was the only one.
            "cleanup_hebrew_to_cloud" => {
                s.non_latin_cloud = v == "1";
                true
            }
            // before rules for any shortcut, only the terminal one had them
            "terminal_skip" => {
                s.shortcuts_off = OffRule::from_terminal_skip(v);
                true
            }
            k => match Settings::VALUES.iter().find(|x| x.key == k) {
                Some(value) => {
                    if !(value.read)(&mut s, v) {
                        bad.push(value.key);
                    }
                    value_lines.push((value.key, line));
                    true
                }
                None => false,
            },
        };
        if !was_read {
            s.unknown.0.push(line.into());
        }
    }
    for value in Settings::VALUES.iter().filter(|x| bad.contains(&x.key)) {
        let lines = value_lines.iter().filter(|(key, _)| *key == value.key).map(|(_, line)| line.to_string()).collect();
        let stand_in = (value.print)(&s);
        s.unread.push(Unread { key: value.key, lines, stand_in });
    }
    if off_saved || !off.is_empty() {
        s.shortcuts_off = off;
    }
    // An id is one command's.
    let mut ids = std::collections::HashSet::new();
    open.retain(|o| ids.insert(o.id.clone()));
    if open_saved || !open.is_empty() {
        s.openers = open;
    } else if is_older || found_saved || !found.is_empty() {
        s.openers = older.list();
    }
    s.bindings = if found_saved || !found.is_empty() {
        found
    } else {
        bindings::first(commands.defaults(Place::Anywhere), &s.openers, &programs::chosen_everything(&s).unwrap_or_else(programs::default_everything))
    };
    // What's there was saved, also if the line that says so is gone.
    search_saved |= !search.is_empty();
    clip_saved |= !clip.is_empty();
    dictation_saved |= !dictation.is_empty();
    if clip_saved {
        // The first of the late ones, from before they were noted.
        known.push("clipboard".into());
    }
    let is_new = |b: &Binding| !known.iter().any(|k| k == bindings::known_as(&b.item.id));
    for (place, list, saved, read) in [
        (Place::Search, &mut s.search_bindings, search_saved, search),
        (Place::Clipboard, &mut s.clip_bindings, clip_saved, clip),
        (Place::Dictation, &mut s.dictation_bindings, dictation_saved, dictation),
    ] {
        if !saved {
            *list = commands.defaults(place);
            continue;
        }
        *list = read;
        // Keys newer than the file too, as for the ones below.
        for b in commands.late(place).into_iter().filter(is_new) {
            if !s.bindings.iter().chain(list.iter()).any(|x| x.hotkey == b.hotkey || x.item.id == b.item.id) {
                list.push(b);
            }
        }
    }
    // Commands newer than the file get their shortcut, unless the keys are
    // taken or it was removed since.
    for Binding { hotkey: h, item } in commands.late(Place::Anywhere).into_iter().filter(is_new) {
        let used = s.bindings.iter().chain(&s.window_bindings()).any(|b| b.hotkey == h && b.item.id != item.id);
        if !used && s.shortcut_of(&item.id).is_none() {
            s.bindings.push(Binding { hotkey: h, item });
        }
    }
    // Those have had their turn now. The file's own stay, also of commands
    // that aren't here: what the user removed isn't to come back with them.
    known.extend(late_ids(commands));
    s.shortcuts_known.clear();
    for id in known {
        if !s.shortcuts_known.contains(&id) {
            s.shortcuts_known.push(id);
        }
    }
    for b in [&mut s.bindings, &mut s.search_bindings, &mut s.clip_bindings, &mut s.dictation_bindings].into_iter().flatten() {
        // The list's own come first: the registry has them as they were.
        if let Some(title) = s.openers.iter().find(|o| o.id == b.item.id).map(Opener::title).or_else(|| commands.title(&b.item.id)) {
            b.item.title = title;
        }
    }
    s
}

/// What `parse` reads. It takes no commands: what's in `s` is saved, whether
/// or not they're there.
pub(crate) fn to_text(s: &Settings) -> String {
    let mut text = String::from("; drawer settings\n");
    for value in Settings::VALUES {
        text += value.above;
        match s.unread_lines(value) {
            Some(lines) => lines.iter().for_each(|line| text += &format!("{line}\n")),
            None => text += &format!("{}={}\n", value.key, (value.print)(s)),
        }
    }
    text += &format!("\n; Open with, one per line: {}=<id><TAB><name><TAB>program | link | zoom<TAB><path or address><TAB>selection | folder<TAB><arguments><TAB><folder>\n{}=1\n", openers::KEY, openers::SAVED_KEY);
    for o in &s.openers {
        text += &format!("{}={}\n", openers::KEY, o.format());
    }
    let mut shortcuts = String::from(
        "\n; Shortcuts, one per line: shortcut=<modifiers>,<virtual key><TAB><source><TAB><item id><TAB><title>\n\
         ; modifiers: 1 Alt, 2 Ctrl, 4 Shift, 8 Win. The source is actions, apps or everything (files and folders).\n",
    );
    shortcuts += &format!("{}=1\n", bindings::SAVED_KEY);
    for b in &s.bindings {
        shortcuts += &format!("; {}\n{}={}\n", describe(b.hotkey), bindings::KEY, bindings::format(b));
    }
    shortcuts += "\n; The search bar's own shortcuts\nsearch_shortcuts_saved=1\n";
    for b in &s.search_bindings {
        shortcuts += &format!("; {}\nsearch_shortcut={}\n", describe(b.hotkey), bindings::format(b));
    }
    shortcuts += "\n; The History's shortcuts on a copy\nclipboard_shortcuts_saved=1\n";
    for b in &s.clip_bindings {
        shortcuts += &format!("; {}\nclipboard_shortcut={}\n", describe(b.hotkey), bindings::format(b));
    }
    shortcuts += "\n; The History's shortcuts on a dictation\ndictation_shortcuts_saved=1\n";
    for b in &s.dictation_bindings {
        shortcuts += &format!("; {}\ndictation_shortcut={}\n", describe(b.hotkey), bindings::format(b));
    }
    shortcuts += &format!("\n; Actions that got their first shortcut already\nshortcuts_known={}\n", s.shortcuts_known.join(","));
    shortcuts += "\n; Shortcuts off while a program is focused: shortcut_off=<exe><TAB><item id>\nshortcuts_off_saved=1\n";
    // A removed shortcut takes its programs with it, wherever it was removed.
    // One whose line couldn't be read wasn't removed.
    let unread = s.has_unread_shortcut();
    for r in s.shortcuts_off.iter().filter(|r| unread || bindings::of(&s.bindings, &r.item).is_some()) {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        shortcuts += &format!("shortcut_off={}\t{}\n", clean(&r.exe), clean(&r.item));
    }
    text += &shortcuts;
    text += "\n; Programs whose copies the History never keeps: clipboard_skip=<exe>\n";
    for exe in &s.clip_skip {
        text += &format!("clipboard_skip={}\n", exe.replace(['\n', '\r'], " "));
    }
    if !s.unknown.0.is_empty() {
        text += "\n; Not read by the Drawer that saved this, and kept as it was\n";
        for line in &s.unknown.0 {
            text += &format!("{line}\n");
        }
    }
    text
}

/// "Alias", or "Pin, Pin (History) and Play the recording". Each name once: Pin
/// in the History is one thing to the user, and two commands.
pub fn titles(items: &[ItemRef]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for i in items {
        // The search has a Pin too.
        let name = if matches!(i.id.as_str(), "clipboard:pin" | "dictation:keep") { "Pin (History)" } else { &i.title };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let last = names.pop().unwrap_or_default();
    if names.is_empty() { last.into() } else { format!("{} and {last}", names.join(", ")) }
}

/// "Ctrl+Shift+F10"
pub fn describe(h: Hotkey) -> String {
    if h.vk == 0 {
        return "(off)".into();
    }
    let mut s = String::new();
    for (flag, name) in [(MOD_CONTROL, "Ctrl+"), (MOD_SHIFT, "Shift+"), (MOD_ALT, "Alt+"), (MOD_WIN, "Win+")] {
        if h.mods & flag != 0 {
            s.push_str(name);
        }
    }
    let sc = unsafe { MapVirtualKeyW(h.vk, MAPVK_VK_TO_VSC) };
    let ext = matches!(h.vk as u16, VK_PRIOR | VK_NEXT | VK_END | VK_HOME | VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN | VK_INSERT | VK_DELETE);
    let lparam = ((sc << 16) | if ext { 1 << 24 } else { 0 }) as i32;
    let mut buf = [0u16; 64];
    let n = unsafe { GetKeyNameTextW(lparam, buf.as_mut_ptr(), buf.len() as i32) };
    if n > 0 {
        s.push_str(&String::from_utf16_lossy(&buf[..n as usize]));
    } else {
        s.push_str(&format!("VK{:#04X}", h.vk));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;

    /// As settings are read from a file, with no commands: what they add to
    /// it is in `command_tests`.
    fn parse(text: &str) -> Settings {
        read_with(text, &NoCommands)
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drawer-settings-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        dir.join("drawer.ini")
    }

    fn is_locked(path: &Path) -> bool {
        fs::File::options().write(true).create(true).truncate(false).open(path.with_extension("ini.lock")).unwrap().try_lock().is_err()
    }

    /// A window opens and reads the file on another thread, while the user
    /// changes a setting on its own.
    #[test]
    fn what_was_read_does_not_undo_a_change_made_meanwhile() {
        let with = |keep: u32| Settings { clip_keep: keep, ..Settings::default() };
        let mut now = Current::default();
        let has = |now: &Current| now.settings.as_ref().map(|s| s.clip_keep);
        let since = now.turn();
        now.set_read(with(100), since);
        assert_eq!(has(&now), Some(100));

        let (first, second) = (now.turn(), now.turn());
        now.set(with(200));
        now.set_read(with(100), first);
        assert_eq!(has(&now), Some(200));
        // Nor does one that began before another read did, whichever ends first.
        let (third, fourth, fifth) = (now.turn(), now.turn(), now.turn());
        now.set_read(with(100), second);
        now.set_read(with(300), fourth);
        now.set_read(with(100), third);
        assert_eq!(has(&now), Some(300));
        now.set_read(with(400), fifth);
        assert_eq!(has(&now), Some(400));
    }

    #[test]
    fn values_read_as_they_always_did() {
        let mut keys: Vec<&str> = Settings::VALUES.iter().map(|v| v.key).collect();
        assert_eq!(keys.len(), 43);
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), 43);
        // A number that isn't one leaves the last good one; only "1" is on; a
        // model is never nothing; an engine's name is in any case.
        let s = super::parse("copy_ms=500\ncopy_ms=soon\n vision_limit = 7 \nfluid_port=70000\nclipboard_history=true\ndictation_cleanup=1\ngemini_model=\nanthropic_model=m\ncleanup_engine=CLOUD\ncleanup_engine=x\nvision_key=a=b\nvision_langs=\n", &NoCommands);
        assert_eq!((s.copy_ms, s.vision_limit, s.fluid_port, s.clip_history, s.dictation_clean), (500, 7, 47611, false, true));
        assert_eq!((s.gemini_model.as_str(), s.anthropic_model.as_str(), s.engine), ("gemini-2.5-flash", "m", Engine::Cloud));
        assert_eq!((s.vision_key.0.as_str(), s.vision_langs.as_str()), ("a=b", ""));
        assert!(s.loaded_ok && s.unknown.0.is_empty());
        let again = super::parse(&to_text(&s), &NoCommands);
        for v in Settings::VALUES {
            assert_eq!((v.print)(&again), (v.print)(&s), "{}", v.key);
        }
    }

    #[test]
    fn what_a_newer_version_saved_stays() {
        let path = temp("unknown");
        // What's known but can't be read stays among them.
        let lines = [
            "theme=dark = very",
            "rule=1",
            "rule=1",
            "  rule = 2\t",
            "shortcut=junk",
            " shortcut = 3,8x\tactions\taction:ocr\tOCR ",
            "search_shortcut=2\tsearch\tsearch:pin\tPin",
            "clipboard_shortcut=2,80\tclipboard",
            "dictation_shortcut=",
            "shortcut_off=game.exe action:ocr",
            "saved_item={\"name\":",
            "zip_hotkey=off",
            "zoom_hotkey=3,90",
            "not a setting",
            "RULE=\u{5e9}",
        ];
        let known = "gemini_model=\r\nvision_limit=x\r\n";
        fs::write(&path, format!("\u{feff}; drawer settings\r\n\r\n{}\r\n{known}{}\r\n", lines[..4].join("\r\n"), lines[4..].join("\r\n"))).unwrap();
        for _ in 0..2 {
            let (s, ()) = edit_at(&path, |s| Ok(s.clip_keep += 1)).unwrap();
            assert_eq!(s.unknown.0, lines);
            let text = fs::read_to_string(&path).unwrap();
            // Each once, and in order; what was known isn't there again.
            assert!(text.ends_with(&format!("\n{}\n", lines.join("\n"))), "{text}");
            assert_eq!(text.matches("gemini_model=").count(), 1);
        }
        assert_eq!(read_at(&path).unwrap().clip_keep, 502);
        // In no log, whatever it is.
        let shown = format!("{:?}", read_at(&path).unwrap());
        assert!(shown.contains("<15 lines>") && !shown.contains("junk") && !shown.contains("dark") && !shown.contains("not a setting"));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_rule_outlives_a_shortcut_that_cannot_be_read() {
        let rule = "shortcut_off=game.exe\taction:ocr\n";
        let mut s = parse(&format!("shortcuts_saved=1\nshortcut=3,7x\tactions\taction:ocr\tOCR\n{rule}"));
        for _ in 0..2 {
            let text = to_text(&s);
            assert!(text.contains(rule) && text.contains("shortcut=3,7x\tactions\taction:ocr\tOCR\n"), "{text}");
            s = parse(&text);
        }
        // With every shortcut read, it goes with its own.
        assert!(!to_text(&parse(&format!("shortcuts_saved=1\n{rule}"))).contains(rule));
    }

    #[test]
    fn only_a_saved_edit_tells_the_tray() {
        let path = temp("tell");
        fs::write(&path, "shortcuts_saved=1\nclipboard_history=1\n").unwrap();
        let told = RefCell::new(Vec::new());
        let edit = |confirm: bool, answer: SendResult, change: fn(&mut Settings) -> Result<(), String>| {
            edit_and_tell(&path, |_| confirm, change, |s, message| {
                assert!(!is_locked(&path)); // it reads the file at once
                assert_eq!(read_at(&path).unwrap().clip_history, s.clip_history);
                told.borrow_mut().push(message.clone());
                answer
            })
            .map(|(s, (), answer)| (s.clip_history, answer))
        };
        let changed = |expect_capture| ToTray::SettingsChanged { expect_capture };
        assert_eq!(edit(false, SendResult::NotRunning, |s| Ok(s.clip_keep = 9)), Ok((true, SendResult::NotRunning)));
        assert_eq!(told.take(), [changed(None)]);
        // Saved, whether or not the tray went along.
        for (answer, on) in [(SendResult::Accepted, false), (SendResult::Refused, true), (SendResult::NotRunning, false)] {
            assert_eq!(edit(true, answer, |s| Ok(s.clip_history = !s.clip_history)), Ok((on, answer)));
            assert_eq!(read_at(&path).unwrap().clip_history, on);
            assert_eq!(told.take(), [changed(Some(on))]);
        }
        // Refused, not written, or not read: nothing to tell.
        assert!(edit(true, SendResult::Accepted, |_| Err("Taken.".into())).is_err());
        use std::os::windows::fs::OpenOptionsExt;
        let hold = fs::File::options().read(true).share_mode(1).open(&path).unwrap();
        assert!(edit(true, SendResult::Accepted, |_| Ok(())).is_err());
        drop(hold);
        fs::write(&path, [0xff]).unwrap();
        assert!(edit(true, SendResult::Accepted, |_| Ok(())).is_err());
        assert!(told.take().is_empty());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn settings_transactions_preserve_other_edits_and_reject_unreadable_files() {
        let dir = std::env::temp_dir().join(format!("drawer-settings-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("drawer.ini");
        assert!(read_at(&path).unwrap().clip_history);
        fs::write(&path, "clipboard_history=0").unwrap();
        assert!(!read_at(&path).unwrap().clip_history);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    edit_at(&path, |s| {
                        s.clip_keep += 1;
                        Ok(())
                    }).unwrap();
                });
            }
        });
        let saved = read_at(&path).unwrap();
        assert_eq!(saved.clip_keep, 504);
        assert!(!saved.clip_history);
        let before = fs::read(&path).unwrap();
        use std::os::windows::fs::OpenOptionsExt;
        let hold = fs::File::options().read(true).share_mode(1).open(&path).unwrap();
        let denied = edit_at(&path, |s| {
            s.clip_history = true;
            Ok(())
        });
        assert!(denied.is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        drop(hold);
        fs::write(&path, "truncated").unwrap();
        assert!(read_at(&path).is_err());
        fs::write(&path, [0xff]).unwrap();
        assert!(edit_at(&path, |_| Ok(())).is_err());
        assert_eq!(fs::read(&path).unwrap(), [0xff]);
        // An edit that says no is not saved, and says why.
        fs::write(&path, "copy_ms=500").unwrap();
        assert_eq!(edit_at(&path, |_| Err::<(), _>("Taken.".into())).err().as_deref(), Some("Taken."));
        assert_eq!(fs::read(&path).unwrap(), b"copy_ms=500");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stand_ins_for_unread_settings_limit_nothing() {
        let dir = std::env::temp_dir().join(format!("drawer-settings-unread-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("drawer.ini");
        assert_eq!(Settings::default().dictation_limit(), None);
        assert_eq!(load_at(&path).dictation_limit(), Some(200)); // a new install
        fs::write(&path, "dictation_keep=1000").unwrap();
        assert_eq!(load_at(&path).dictation_limit(), Some(1000));
        for bad in [&[0xff][..], b"", b"dictation_keep=1x"] {
            fs::write(&path, bad).unwrap();
            assert_eq!(load_at(&path).dictation_limit(), None);
        }
        fs::write(&path, "dictation_keep=1000").unwrap();
        assert_eq!(edit_at(&path, |_| Ok(())).unwrap().0.dictation_limit(), Some(1000));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unreadable_limit_stays_until_it_is_changed() {
        let path = temp("limits");
        type Limit = fn(&Settings) -> usize;
        type Change = fn(&mut Settings);
        let cases: [(&str, &str, Limit, Change); 2] = [
            ("dictation_keep", "  dictation_keep = 1,000\t", |s| s.dictation_limit().unwrap_or(usize::MAX), |s| s.dictation_keep = 700),
            ("clipboard_keep", "clipboard_keep=5000000000", |s| s.clipboard_limit().unwrap_or(usize::MAX), |s| s.clip_keep = 700),
        ];
        for (key, line, limit, change) in cases {
            fs::write(&path, format!("copy_ms=500\r\n{line}\r\n")).unwrap();
            let lines = || fs::read_to_string(&path).unwrap().split('\n').filter(|l| l.contains(key)).map(str::to_string).collect::<Vec<_>>();
            assert_eq!(limit(&read_at(&path).unwrap()), usize::MAX, "{key}");
            // Unrelated edits, and one of the other limit.
            for _ in 0..2 {
                let (s, ()) = edit_at(&path, |s| Ok(s.copy_ms += 1)).unwrap();
                assert_eq!((limit(&s), limit(&read_at(&path).unwrap())), (usize::MAX, usize::MAX), "{key}");
                assert_eq!(lines(), [line]);
            }
            let (s, ()) = edit_at(&path, |s| Ok(change(s))).unwrap();
            assert_eq!((limit(&s), limit(&read_at(&path).unwrap())), (700, 700), "{key}");
            assert_eq!(lines(), [format!("{key}=700")]);
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_prompt_comes_back_as_it_was() {
        let prompt = "Fix = it; keep C:\\new\\notes and \\\\n.\n\n  - שלום\n; not a comment\nshortcut=1\\";
        let s = Settings { cloud_prompt: prompt.into(), local_prompt: format!("\r\n{}\r\n", prompt.replace('\n', "\r\n")), ..Settings::default() };
        for _ in 0..2 {
            let s = parse(&to_text(&s));
            assert_eq!((s.cloud_prompt.as_str(), s.local_prompt.as_str()), (prompt, prompt));
            assert!(s.unknown.0.is_empty());
        }
    }

    /// Nothing may change for who never opens Settings, nor with a file from
    /// before there were these.
    #[test]
    fn new_settings_are_as_it_always_was() {
        for s in [parse(""), parse("copy_ms=400\n"), parse(&to_text(&Settings::default()))] {
            assert!(s.non_latin_cloud && s.dictation_paste && !s.screenshot_save && s.clip_skip.is_empty());
            assert_eq!((s.cloud_first, s.message_time, s.message_corner), (Cloud::Gemini, MessageTime::Normal, Corner::BottomRight));
            assert_eq!((s.image_limit(), s.search_results, s.recent_limit(), s.dictation_minutes, s.dictation_hold_ms), (1 << 30, 50, 100, 10, 500));
            assert!([&s.cloud_prompt, &s.local_prompt, &s.screenshot_folder, &s.microphone].iter().all(|v| v.is_empty()) && s.download_folder().is_none());
        }
        let s = parse("dictation_minutes=900\nsearch_results=0\nfluid_port=1\nrecent_searches=lots\nclipboard_image_mb=x\ndownload_folder=here\n");
        assert_eq!((s.dictation_minutes, s.search_results, s.fluid_port), (60, 10, LOWEST_PORT));
        // One that can't be read deletes nothing.
        assert_eq!((s.recent_limit(), s.image_limit(), s.download_folder()), (usize::MAX, u64::MAX, None));
    }

    /// They aren't the settings' any more, but they're the user's: they stay to
    /// the byte, and in their order.
    #[test]
    fn saved_items_of_an_older_build_stay() {
        let path = temp("older-items");
        let lines = "saved_text=notes\tkey=a#+$7=;\nsaved_item={\"name\":\"two\",\"text\":\"a\\nb\",\"copy\":null}\n saved_text = \thush\t\n";
        fs::write(&path, format!("clipboard_keep=5\n{lines}")).unwrap();
        for _ in 0..2 {
            let (s, ()) = edit_at(&path, |s| Ok(s.clip_keep += 1)).unwrap();
            assert!(!format!("{s:?}").contains("hush"));
            assert!(fs::read_to_string(&path).unwrap().ends_with(&format!("\n{lines}")));
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
