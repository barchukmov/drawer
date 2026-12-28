//! User settings, stored as `drawer.ini` next to the exe.

use crate::base::messages::{SendResult, ToTray};
use crate::base::models;
use crate::base::refs::{ItemRef, Place};
use crate::base::storage;
use crate::bindings::{self, Binding, OLD_EVERYTHING};
use crate::programs;
use std::collections::HashMap;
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
    /// Local model, but Hebrew goes to the cloud when a cloud key is set.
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
    /// Saved keys, with those of renamed commands now for the new ones.
    fn upgrade(&self, list: Vec<Binding>) -> Vec<Binding>;
    /// The new id of a command that was renamed.
    fn renamed(&self, id: &str) -> Option<&'static str>;
    /// Commands whose default key changed: the key each had, and the one it has.
    fn rekeyed(&self) -> Vec<Rekeyed>;
}

/// The default key of a command changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rekeyed {
    pub id: &'static str,
    pub old: Hotkey,
    pub new: Hotkey,
}

impl Rekeyed {
    /// What `shortcuts_known` says of a file whose keys are from after the
    /// change: the old key is the user's choice there. An older Drawer keeps it,
    /// as it does the id of a command that it doesn't know.
    fn mark(&self) -> String {
        format!("rekeyed:{}", self.id)
    }

    /// Gives it the new key where it has the old one, which nobody chose. The
    /// user may have given the new one to something else, which then keeps it:
    /// this one stays on the old key, or has none if that is `wanted` for another.
    fn apply(&self, list: &mut Vec<Binding>, anywhere: &[Binding], wanted: bool) {
        let Some(at) = list.iter().position(|b| b.item.id == self.id && b.hotkey == self.old) else { return };
        if !anywhere.iter().chain(list.iter()).any(|b| b.hotkey == self.new) {
            list[at].hotkey = self.new;
        } else if wanted {
            list.remove(at);
        }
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

    fn upgrade(&self, list: Vec<Binding>) -> Vec<Binding> {
        list
    }

    fn renamed(&self, _: &str) -> Option<&'static str> {
        None
    }

    fn rekeyed(&self) -> Vec<Rekeyed> {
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
/// them, and those that have had their new one.
fn late_ids(commands: &dyn Commands) -> impl Iterator<Item = String> + use<'_> {
    let late = PLACES.into_iter().flat_map(|p| commands.late(p)).map(|b| bindings::known_as(&b.item.id).to_string());
    late.chain(commands.rekeyed().into_iter().map(|r| r.mark()))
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
        bindings: Vec<Binding> = bindings::migrate(&HashMap::new(), commands().defaults(Place::Anywhere), &programs::default_everything().to_string_lossy());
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
        shortcuts_off: Vec<OffRule> = OffRule::from_terminal_skip("AfterFX.exe");
        /// What this version doesn't know, for the one that does.
        unknown: Unknown = Unknown::default();
        /// The values whose lines couldn't be read.
        unread: Vec<Unread> = Vec::new();
    }

    values {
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
        vision_langs: String = "en,iw".into(), "vision_langs" as text(),
            above "; language hints, comma-separated (en, iw = Hebrew); empty = auto-detect\n";
        /// Local cap on Vision calls per calendar month (1,000 are free).
        vision_limit: u32 = 1000, "vision_limit" as number();
        engine: Engine = Engine::Auto, "cleanup_engine" as engine(), above "; auto | fluid | cloud\n";
        /// llama.cpp's llama-server.exe, downloaded separately.
        llama_server: String = String::new(), "llama_server" as text();
        /// GGUF model; defaults to FluidVoice's Fluid-1.1 Pico.
        fluid_model: String = String::new(), "fluid_model" as text_as(|v| Some(programs::saved_path(v, models::default_cleanup_model().as_ref())));
        fluid_port: u16 = 47611, "fluid_port" as number();
        /// Stop llama-server after this many idle minutes (0 = never).
        fluid_idle_min: u32 = 15, "fluid_idle_minutes" as number();
        gemini_key: Secret = Secret::default(), "gemini_key" as secret();
        // TODO: gemini-2.5-flash is retired. The owner will choose what replaces it.
        gemini_model: String = "gemini-2.5-flash".into(), "gemini_model" as some_text();
        anthropic_key: Secret = Secret::default(), "anthropic_key" as secret();
        anthropic_model: String = "claude-haiku-5-5".into(), "anthropic_model" as some_text();

        /// Paths of the programs in `programs`; empty = Drawer looks for them.
        everything_exe: String = String::new(), "everything_exe" as text_as(|v| Some(programs::saved_path(v, &programs::default_everything()))),
            above "\n; Programs. Empty paths: Drawer looks for them.\n";
        seven_zip: String = String::new(), "seven_zip" as text_as(|v| Some(programs::saved_path(v, &programs::default_seven_zip())));
        zed_exe: String = String::new(), "zed_exe" as text_as(|v| Some(programs::saved_path(v, &programs::default_zed())));
        ffmpeg_exe: String = String::new(), "ffmpeg_exe" as text();
        yt_dlp_exe: String = String::new(), "yt_dlp_exe" as text();
        node_exe: String = String::new(), "node_exe" as text();

        /// Keep what's copied, for the History.
        clip_history: bool = true, "clipboard_history" as flag(), above "\n; History: what's copied\n";
        /// Copies kept, besides the pinned.
        clip_keep: u32 = 500, "clipboard_keep" as number();

        /// Clean up what's dictated before pasting it.
        dictation_clean: bool = true, "dictation_cleanup" as flag(), above "\n; Dictation. Empty paths: where FluidVoice has them.\n";
        /// Dictations kept, with their recordings.
        dictation_keep: u32 = 200, "dictation_keep" as number();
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
        self.loaded_ok && !Settings::VALUES.iter().any(|v| v.key == key && self.unread_lines(v).is_some())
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

    pub fn unbind(&mut self, item: &ItemRef) {
        bindings::remove(self.list_of(item), &item.id);
    }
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

/// Without a drawer.ini, the settings are langswap's (drawer's old name).
fn read_at(path: &Path) -> Result<Settings, String> {
    let mut s = from_file(storage::read(path).map_err(|e| e.to_string())?.as_deref(), path)?;
    if !place_everything(&mut s, None) {
        place_everything(&mut s, Some(&programs::find_everything()));
    }
    Ok(s)
}

/// Opening Everything was an action once; now it's a program, known by its
/// path. `parse` leaves the action where it finds it, as looking for the
/// program can take long: this puts the program there. False if where that is
/// has to be `found` first.
fn place_everything(s: &mut Settings, found: Option<&Path>) -> bool {
    let old = |id: &str| id == OLD_EVERYTHING;
    if !s.bindings.iter().any(|b| old(&b.item.id)) && !s.shortcuts_off.iter().any(|r| old(&r.item)) {
        return true;
    }
    let Some(path) = programs::chosen_everything(s).or_else(|| found.map(Path::to_path_buf)) else { return false };
    let everything = bindings::everything(&path.to_string_lossy());
    for b in s.bindings.iter_mut().filter(|b| old(&b.item.id)) {
        b.item = everything.clone();
    }
    for r in s.shortcuts_off.iter_mut().filter(|r| old(&r.item)) {
        r.item = everything.id.clone();
    }
    true
}

/// `text` is what's in the file at `path`, None if there is none.
fn from_file(text: Option<&str>, path: &Path) -> Result<Settings, String> {
    let legacy = path.with_file_name("langswap.ini");
    let old = if text.is_none() { storage::read(&legacy).map_err(|e| e.to_string())? } else { None };
    let (text, path) = match (text, &old) {
        (Some(text), _) => (text, path),
        (None, Some(old)) => (old.as_str(), legacy.as_path()),
        (None, None) => return Ok(Settings { loaded_ok: true, ..Settings::default() }),
    };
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
    let mut s = parse(text, commands);
    if !place_everything(&mut s, None) {
        place_everything(&mut s, Some(&programs::find_everything()));
    }
    s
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
    let (s, result) = edit_at(path, change, programs::find_everything)?;
    let expect_capture = confirm(&s).then_some(s.clip_history);
    let answer = tell(&s, &ToTray::SettingsChanged { expect_capture });
    Ok((s, result, answer))
}

/// `look` finds Everything, for a file from when opening it was an action.
/// That can take long, and others may want the file meanwhile: it's let go,
/// and read again after.
fn edit_at<T>(path: &Path, change: impl FnOnce(&mut Settings) -> Result<T, String>, look: impl FnOnce() -> PathBuf) -> Result<(Settings, T), String> {
    let (mut change, mut look) = (Some(change), Some(look));
    let mut everything = None;
    loop {
        let (mut done, mut missing) = (None, false);
        let saved = storage::edit(path, |old| {
            let mut s = from_file(old, path)?;
            if !place_everything(&mut s, everything.as_deref()) {
                missing = true;
                return Err("Everything is still to be found.".into());
            }
            let result = change.take().expect("changed once")(&mut s)?;
            let text = to_text(&s);
            done = Some((s, result));
            Ok(text)
        });
        if missing && everything.is_none() {
            everything = look.take().map(|look| look());
            continue;
        }
        saved.map_err(|e| e.to_string())?;
        return Ok(done.expect("a saved edit has a result"));
    }
}

/// Adds what a line of a list says. False if it couldn't be read.
fn add<T>(list: &mut Vec<T>, read: Option<T>) -> bool {
    let was_read = read.is_some();
    list.extend(read);
    was_read
}

/// Settings from drawer.ini's text; defaults for what it doesn't say. Looks at
/// nothing but the text, so opening Everything may still be an action in them
/// (`place_everything`). A shortcut to a command that isn't there is kept.
fn parse(text: &str, commands: &dyn Commands) -> Settings {
    let mut s = Settings { loaded_ok: true, ..Settings::default() };
    let mut found = Vec::new();
    // Old per-job `*_hotkey` keys, for `bindings::migrate`.
    let mut legacy = HashMap::new();
    let mut migrated = false;
    let mut search = Vec::new();
    let (mut dictation, mut dictation_saved) = (Vec::new(), false);
    let mut known: Vec<String> = Vec::new();
    let mut search_saved = false;
    let mut clip = Vec::new();
    let mut clip_saved = false;
    let mut off = Vec::new();
    let mut off_saved = false;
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
            bindings::SAVED_KEY => mark(&mut migrated),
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
            // before rules for any shortcut, only the terminal one had them
            "terminal_skip" => {
                s.shortcuts_off = OffRule::from_terminal_skip(v);
                true
            }
            k if bindings::is_legacy_key(k) => {
                let is_key = bindings::parse_hotkey(v).is_some();
                if is_key {
                    legacy.insert(k.to_string(), v.to_string());
                }
                is_key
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
    for r in &mut s.shortcuts_off {
        if let Some(new) = commands.renamed(&r.item) {
            r.item = new.into();
        }
    }
    s.bindings = if migrated || !found.is_empty() { commands.upgrade(found) } else { bindings::migrate(&legacy, commands.defaults(Place::Anywhere), OLD_EVERYTHING) };
    // What's there was saved, also if the line that says so is gone.
    search_saved |= !search.is_empty();
    clip_saved |= !clip.is_empty();
    dictation_saved |= !dictation.is_empty();
    // One that was turned off isn't a new one.
    known.extend(bindings::turned_off(&legacy).map(|id| bindings::known_as(id).to_string()));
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
        *list = commands.upgrade(read);
        let rekeyed = commands.rekeyed();
        for r in rekeyed.iter().filter(|r| !known.contains(&r.mark())) {
            r.apply(list, &s.bindings, rekeyed.iter().any(|other| other.new == r.old));
        }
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
        match s.shortcut_of(&item.id) {
            None if !used => s.bindings.push(Binding { hotkey: h, item }),
            // `migrate` gave it keys that something else was changed to.
            Some(has) if used && has == h => s.unbind(&item),
            _ => {}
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
    if !s.unknown.0.is_empty() {
        text += "\n; Not read by the Drawer that saved this, and kept as it was\n";
        for line in &s.unknown.0 {
            text += &format!("{line}\n");
        }
    }
    text
}

/// "Pin", or "Pin, Keep and Play the recording". Each name once: Keep is one
/// thing to the user, and two commands.
pub fn titles(items: &[ItemRef]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for i in items {
        if !names.contains(&i.title.as_str()) {
            names.push(&i.title);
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
    use std::cell::{Cell, RefCell};
    use std::fs;

    /// As settings are read from a file, with no commands: what they add to
    /// it is in `command_tests`.
    fn parse(text: &str) -> Settings {
        read_with(text, &NoCommands)
    }

    fn edit_at<T>(path: &Path, change: impl FnOnce(&mut Settings) -> Result<T, String>) -> Result<(Settings, T), String> {
        super::edit_at(path, change, programs::find_everything)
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

    /// A setting that takes one declaration, and nothing else, to be read and written.
    #[test]
    fn one_declaration_makes_a_setting() {
        settings! {
            pub struct Probe;
            others {}
            values {
                /// Only here.
                only_here: u32 = 7, "only_here" as number(), above "; a note\n";
            }
        }
        let mut s = Probe::default();
        let [value] = Probe::VALUES else { panic!("one value") };
        assert_eq!((s.only_here, value.key, value.above), (7, "only_here", "; a note\n"));
        assert!((value.read)(&mut s, "8") && !(value.read)(&mut s, "x"));
        assert_eq!((s.only_here, (value.print)(&s)), (8, "8".into()));
    }

    #[test]
    fn values_read_as_they_always_did() {
        let mut keys: Vec<&str> = Settings::VALUES.iter().map(|v| v.key).collect();
        assert_eq!(keys.len(), 27);
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), 27);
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
        let known = "clean_hotkey=3,81\r\ngemini_model=\r\nvision_limit=x\r\n";
        fs::write(&path, format!("\u{feff}; drawer settings\r\n\r\n{}\r\n{known}{}\r\n", lines[..4].join("\r\n"), lines[4..].join("\r\n"))).unwrap();
        for _ in 0..2 {
            let (s, ()) = super::edit_at(&path, |s| Ok(s.clip_keep += 1), || "e.exe".into()).unwrap();
            assert_eq!(s.unknown.0, lines);
            let text = fs::read_to_string(&path).unwrap();
            // Each once, and in order; what was known isn't there again.
            assert!(text.ends_with(&format!("\n{}\n", lines.join("\n"))), "{text}");
            assert!(!text.contains("clean_hotkey") && text.matches("gemini_model=").count() == 1);
            assert_eq!(s.shortcut_of("action:clean-selection"), Some(Hotkey { mods: CTRL_ALT, vk: 'Q' as u32 }));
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
    fn reading_the_text_looks_for_no_program() {
        // Found or not, the text alone says the same.
        for text in ["", "everything_hotkey=3,71\n", "shortcut=3,71\tactions\taction:everything\tOpen Everything\nshortcut_off=game.exe\taction:everything\n", "everything_hotkey=3,71\neverything_exe=D:\\e.exe\n"] {
            let s = super::parse(text, &NoCommands);
            assert!(s.shortcut_of(OLD_EVERYTHING).is_some(), "{text}");
        }
        // With a path set, there's nothing to look for.
        let mut s = super::parse("everything_hotkey=3,71\neverything_exe=D:\\e.exe\n", &NoCommands);
        assert!(place_everything(&mut s, None) && s.shortcut_of(r"D:\e.exe").is_some());

        // In an edit, it's looked for once, while others may have the file.
        let path = temp("everything");
        fs::write(&path, "everything_hotkey=3,71\nshortcut_off=game.exe\taction:everything\n").unwrap();
        let (looked, changed) = (Cell::new(0), Cell::new(0));
        let edit = || {
            let change = |s: &mut Settings| {
                changed.set(changed.get() + 1);
                assert!(is_locked(&path));
                Ok(s.shortcut_of(r"E:\found.exe").map(|h| h.vk))
            };
            super::edit_at(&path, change, || {
                looked.set(looked.get() + 1);
                assert!(!is_locked(&path));
                r"E:\found.exe".into()
            })
        };
        for n in 1..3 {
            let (s, vk) = edit().unwrap();
            assert_eq!((vk, looked.get(), changed.get()), (Some('G' as u32), 1, n));
            assert!(is_off(&s.shortcuts_off, "game.exe", r"E:\found.exe"));
        }
        assert!(!fs::read_to_string(&path).unwrap().contains(OLD_EVERYTHING));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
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
        fs::write(dir.join("langswap.ini"), "clipboard_history=0").unwrap();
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
        // Nor is langswap's file nothing, when it's there but can't be read.
        fs::remove_file(&path).unwrap();
        fs::write(dir.join("langswap.ini"), [0xff]).unwrap();
        assert!(read_at(&path).is_err() && edit_at(&path, |_| Ok(())).is_err());
        assert!(!path.exists());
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

    const CTRL_ALT: u32 = MOD_CONTROL | MOD_ALT;

    #[test]
    fn default_paths_were_never_chosen() {
        let zed = programs::default_zed();
        let s = parse(&format!("zed_exe={}\nfluid_model={}\nseven_zip=D:\\7\\7zG.exe\nffmpeg_exe=D:\\f f\\ffmpeg.exe\n", zed.display(), models::default_cleanup_model()));
        assert!(s.zed_exe.is_empty() && s.fluid_model.is_empty() && s.everything_exe.is_empty());
        let again = parse(&to_text(&s));
        assert_eq!((again.seven_zip.as_str(), again.ffmpeg_exe.as_str(), again.zed_exe.as_str()), (r"D:\7\7zG.exe", r"D:\f f\ffmpeg.exe", ""));
    }

    #[test]
    fn the_everything_action_becomes_the_program() {
        let exe = r"D:\Apps\Everything\Everything.exe";
        let program = ItemRef { source: "everything".into(), id: exe.into(), title: "Everything".into() };
        // From a saved binding, wherever its path is in the file...
        let s = parse(&format!("shortcuts_saved=1\nshortcuts_known=clipboard,screenshot,dictate\nshortcut=3,70\tactions\taction:everything\tOpen Everything\nshortcut_off=game.exe\taction:everything\neverything_exe={exe}\n"));
        assert_eq!(s.bindings, vec![Binding { hotkey: Hotkey { mods: CTRL_ALT, vk: 'F' as u32 }, item: program.clone() }]);
        assert!(is_off(&s.shortcuts_off, "game.exe", exe));
        assert_eq!(parse(&to_text(&s)).bindings, s.bindings);
        // ...and from before bindings, changed or off.
        let s = parse(&format!("everything_hotkey=3,71\neverything_exe={exe}\n"));
        assert_eq!(bindings::of(&s.bindings, exe).map(|b| (b.hotkey.vk, b.item.clone())), Some(('G' as u32, program)));
        assert!(bindings::of(&parse(&format!("everything_hotkey=3,0\neverything_exe={exe}\n")).bindings, exe).is_none());
    }

    /// Not the settings' any more: an older build saved them here since they were
    /// moved, and the next start moves these too. Until then they stay to the
    /// byte, and in their order.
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

    #[test]
    fn no_settings_are_saved_while_the_saved_items_move() {
        let path = temp("moving");
        fs::write(&path, "clipboard_keep=5\n").unwrap();
        fs::write(path.with_file_name("drawer-migration.json"), r#"{"state":"moving"}"#).unwrap();
        let why = edit_at(&path, |_| Ok(())).map(drop).unwrap_err();
        assert!(why.contains("hasn't finished moving"), "{why}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "clipboard_keep=5\n");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
