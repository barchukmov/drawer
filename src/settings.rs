//! User settings, stored as `drawer.ini` next to the exe.

use crate::base::storage;
use crate::bindings::{self, Binding, Where};
use crate::programs;
use crate::saved_texts::{self, SavedText};
use crate::spotlight::bias::Saved;
use crate::spotlight::keys;
use std::collections::HashMap;
use std::sync::Mutex;
use std::path::Path;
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

/// Actions added after shortcuts were first saved.
const NEW_ACTIONS: [&str; 3] = ["clipboard", "screenshot", "dictate"];
/// The same for the windows' own keys (`spotlight::keys`).
const NEW_KEYS: [&str; 2] = ["search:copy-url", "clipboard:save"];

#[derive(Clone, Debug)]
pub struct Settings {
    /// They're the user's: read from the file, or there's no file yet. If not,
    /// they stand in for ones that couldn't be read, and nothing may be
    /// deleted because of them.
    pub loaded_ok: bool,
    /// Keyboard shortcuts: actions, apps, files and folders (`bindings`).
    pub bindings: Vec<Binding>,
    /// The search bar's own (`spotlight::keys`), only while it's open.
    pub search_bindings: Vec<Binding>,
    /// The clipboard history's own, only in its window.
    pub clip_bindings: Vec<Binding>,
    /// The dictations' own.
    pub dictation_bindings: Vec<Binding>,
    /// Keep what's copied, for the clipboard history.
    pub clip_history: bool,
    /// Copies kept, besides the pinned.
    pub clip_keep: u32,
    /// Texts to copy by name, in the user's order.
    pub saved_texts: Vec<SavedText>,
    /// Clean up what's dictated before pasting it.
    pub dictation_clean: bool,
    /// Dictations kept, with their recordings.
    pub dictation_keep: u32,
    /// parakeet.dll and the model for it; empty = where FluidVoice has them
    /// (`dictation::engine::paths`).
    pub speech_dll: String,
    pub speech_model: String,
    /// How long to wait for the app to put the selection on the clipboard.
    pub copy_ms: u64,
    /// Max wait for the app to pick up our text before pasting.
    pub ready_ms: u64,
    /// Wait after Ctrl+V before the user's clipboard is restored, for apps
    /// that fetched our text before the paste. Other apps signal their read.
    pub post_ms: u64,

    pub vision_key: Secret,
    /// Comma-separated Vision language hints, e.g. "en,iw". Empty = auto-detect.
    pub vision_langs: String,
    /// Local cap on Vision calls per calendar month (1,000 are free).
    pub vision_limit: u32,

    pub engine: Engine,
    /// llama.cpp's llama-server.exe, downloaded separately.
    pub llama_server: String,
    /// GGUF model; defaults to FluidVoice's Fluid-1.1 Pico.
    pub fluid_model: String,
    pub fluid_port: u16,
    /// Stop llama-server after this many idle minutes (0 = never).
    pub fluid_idle_min: u32,
    pub gemini_key: Secret,
    pub gemini_model: String,
    pub anthropic_key: Secret,
    pub anthropic_model: String,

    /// Paths of the programs in `programs`; empty = Drawer looks for them.
    pub everything_exe: String,
    pub seven_zip: String,
    pub zed_exe: String,
    pub ffmpeg_exe: String,
    pub yt_dlp_exe: String,
    pub node_exe: String,
    /// Shortcuts that are off while a program is focused.
    pub shortcuts_off: Vec<OffRule>,
}

impl Settings {
    fn list_of(&mut self, item: &Saved) -> &mut Vec<Binding> {
        match keys::place(&item.source) {
            Where::Anywhere => &mut self.bindings,
            Where::Search => &mut self.search_bindings,
            Where::Clipboard => &mut self.clip_bindings,
            Where::Dictation => &mut self.dictation_bindings,
        }
    }

    /// How many dictations to keep; None if that isn't known.
    pub fn dictation_limit(&self) -> Option<usize> {
        self.loaded_ok.then_some(self.dictation_keep as usize)
    }

    /// The shortcut of an item, by id.
    pub fn shortcut_of(&self, id: &str) -> Option<Hotkey> {
        [&self.bindings, &self.search_bindings, &self.clip_bindings, &self.dictation_bindings].into_iter().find_map(|l| bindings::of(l, id)).map(|b| b.hotkey)
    }

    /// The shortcuts of Drawer's own windows.
    pub fn window_bindings(&self) -> Vec<Binding> {
        self.search_bindings.iter().chain(&self.clip_bindings).chain(&self.dictation_bindings).cloned().collect()
    }

    /// Gives `item` a shortcut. Returns the item that had it and lost it. A
    /// key of one of our windows can't take one that works anywhere: that
    /// one would go off in the window too.
    pub fn bind(&mut self, hotkey: Hotkey, item: Saved) -> Result<Option<Saved>, String> {
        if keys::place(&item.source) != Where::Anywhere {
            if let Some(b) = self.bindings.iter().find(|b| b.hotkey == hotkey) {
                return Err(format!("{} is the shortcut for {} everywhere.", describe(hotkey), b.item.title));
            }
            return Ok(bindings::assign(self.list_of(&item), hotkey, item));
        }
        let mut lost = None;
        for list in [&mut self.search_bindings, &mut self.clip_bindings, &mut self.dictation_bindings] {
            lost = list.iter().position(|b| b.hotkey == hotkey).map(|i| list.remove(i).item).or(lost);
        }
        Ok(bindings::assign(&mut self.bindings, hotkey, item).or(lost))
    }

    pub fn unbind(&mut self, item: &Saved) {
        bindings::remove(self.list_of(item), &item.id);
    }
}

pub fn default_model_path() -> String {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_default();
    format!("{base}\\FluidVoice\\FluidIntelligence\\Models\\fluid-1.1-pico-q4_k_m.gguf")
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            loaded_ok: false,
            bindings: bindings::migrate(&HashMap::new(), &programs::default_everything().to_string_lossy()),
            search_bindings: keys::defaults(keys::SEARCH),
            clip_bindings: keys::defaults(keys::CLIPBOARD),
            dictation_bindings: keys::defaults(keys::DICTATION),
            clip_history: true,
            clip_keep: 500,
            saved_texts: Vec::new(),
            dictation_clean: true,
            dictation_keep: 200,
            speech_dll: String::new(),
            speech_model: String::new(),
            copy_ms: 400,
            ready_ms: 400,
            post_ms: 300,
            vision_key: Secret::default(),
            vision_langs: "en,iw".into(),
            vision_limit: 1000,
            engine: Engine::Auto,
            llama_server: String::new(),
            fluid_model: String::new(),
            fluid_port: 47611,
            fluid_idle_min: 15,
            gemini_key: Secret::default(),
            gemini_model: "gemini-2.5-flash".into(),
            anthropic_key: Secret::default(),
            anthropic_model: "claude-haiku-5-5".into(),
            everything_exe: String::new(),
            seven_zip: String::new(),
            zed_exe: String::new(),
            ffmpeg_exe: String::new(),
            yt_dlp_exe: String::new(),
            node_exe: String::new(),
            shortcuts_off: OffRule::from_terminal_skip("AfterFX.exe"),
        }
    }
}

static CURRENT: Mutex<Option<Settings>> = Mutex::new(None);

pub fn get() -> Settings {
    CURRENT.lock().unwrap().clone().unwrap_or_default()
}

pub fn set(s: Settings) {
    crate::base::redact::set([&s.vision_key.0, &s.gemini_key.0, &s.anthropic_key.0]);
    *CURRENT.lock().unwrap() = Some(s);
}

/// Without a drawer.ini, the settings are langswap's (drawer's old name).
fn read_at(path: &Path) -> Result<Settings, String> {
    from_file(storage::read(path).map_err(|e| e.to_string())?.as_deref(), path)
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
        Ok(parse(text))
    } else {
        Err(format!("No settings could be read from {}.", path.display()))
    }
}

fn path() -> Result<std::path::PathBuf, String> {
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

fn or_defaults(read: Result<Settings, String>) -> Settings {
    read.unwrap_or_else(|_| {
        crate::log!("could not load settings");
        Settings { clip_history: false, ..Settings::default() }
    })
}

/// Changes the settings as they are on disk now, and saves them. Returns them
/// with what `change` did.
pub fn edit<T>(change: impl FnOnce(&mut Settings) -> Result<T, String>) -> Result<(Settings, T), String> {
    edit_at(&path()?, change)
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

/// Settings from drawer.ini's text; defaults for what it doesn't say.
fn parse(text: &str) -> Settings {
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
    for line in text.lines().filter(|l| !l.trim_start().starts_with(';')) {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            bindings::KEY => found.extend(bindings::parse(v)),
            bindings::SAVED_KEY => migrated = true,
            "search_shortcut" => search.extend(bindings::parse(v).filter(|b| keys::exists(&b.item))),
            "search_shortcuts_saved" => search_saved = true,
            "dictation_shortcut" => dictation.extend(bindings::parse(v).filter(|b| keys::exists(&b.item))),
            "dictation_shortcuts_saved" => dictation_saved = true,
            "shortcuts_known" => known = v.split(',').map(|a| a.trim().to_string()).collect(),
            // Not checked yet: `upgrade` knows the ones from before.
            "clipboard_shortcut" => clip.extend(bindings::parse(v)),
            "clipboard_shortcuts_saved" => clip_saved = true,
            "clipboard_history" => s.clip_history = v == "1",
            "clipboard_keep" => s.clip_keep = v.parse().unwrap_or(s.clip_keep),
            saved_texts::KEY => s.saved_texts.extend(saved_texts::parse(v)),
            saved_texts::ITEM_KEY => s.saved_texts.extend(saved_texts::parse_item(v)),
            "dictation_cleanup" => s.dictation_clean = v == "1",
            "dictation_keep" => match v.parse() {
                Ok(n) => s.dictation_keep = n,
                Err(_) => s.loaded_ok = false, // there is a limit, but which?
            },
            "speech_engine" => s.speech_dll = v.into(),
            "speech_model" => s.speech_model = v.into(),
            k if k.ends_with("_hotkey") => {
                legacy.insert(k.to_string(), v.to_string());
            }
            "copy_ms" => s.copy_ms = v.parse().unwrap_or(s.copy_ms),
            "ready_ms" => s.ready_ms = v.parse().unwrap_or(s.ready_ms),
            "post_ms" => s.post_ms = v.parse().unwrap_or(s.post_ms),
            "vision_key" => s.vision_key = Secret(v.into()),
            "vision_langs" => s.vision_langs = v.into(),
            "vision_limit" => s.vision_limit = v.parse().unwrap_or(s.vision_limit),
            "cleanup_engine" => s.engine = Engine::parse(v).unwrap_or(s.engine),
            "llama_server" => s.llama_server = v.into(),
            "fluid_model" => s.fluid_model = programs::saved_path(v, default_model_path().as_ref()),
            "fluid_port" => s.fluid_port = v.parse().unwrap_or(s.fluid_port),
            "fluid_idle_minutes" => s.fluid_idle_min = v.parse().unwrap_or(s.fluid_idle_min),
            "gemini_key" => s.gemini_key = Secret(v.into()),
            "gemini_model" if !v.is_empty() => s.gemini_model = v.into(),
            "anthropic_key" => s.anthropic_key = Secret(v.into()),
            "anthropic_model" if !v.is_empty() => s.anthropic_model = v.into(),
            "zed_exe" => s.zed_exe = programs::saved_path(v, &programs::default_zed()),
            "everything_exe" => s.everything_exe = programs::saved_path(v, &programs::default_everything()),
            "seven_zip" => s.seven_zip = programs::saved_path(v, &programs::default_seven_zip()),
            "ffmpeg_exe" => s.ffmpeg_exe = v.into(),
            "yt_dlp_exe" => s.yt_dlp_exe = v.into(),
            "node_exe" => s.node_exe = v.into(),
            "shortcut_off" => off.extend(OffRule::parse(v)),
            "shortcuts_off_saved" => off_saved = true,
            // before rules for any shortcut, only the terminal one had them
            "terminal_skip" => s.shortcuts_off = OffRule::from_terminal_skip(v),
            _ => {}
        }
    }
    if off_saved || !off.is_empty() {
        s.shortcuts_off = off;
    }
    if search_saved {
        s.search_bindings = search;
    }
    s.bindings = if migrated || !found.is_empty() { found } else { bindings::migrate(&legacy, &programs::everything_path(&s).to_string_lossy()) };
    if clip_saved {
        s.clip_bindings = keys::upgrade(clip).into_iter().filter(|b| keys::exists(&b.item)).collect();
        // The first of the new ones, from before they were noted.
        known.push("clipboard".into());
    }
    if dictation_saved {
        s.dictation_bindings = dictation;
    }
    // Keys newer than the file too, as for the actions below.
    for (source, list, saved) in [(keys::SEARCH, &mut s.search_bindings, search_saved), (keys::CLIPBOARD, &mut s.clip_bindings, clip_saved)] {
        for b in keys::defaults(source) {
            let new = saved && NEW_KEYS.contains(&b.item.id.as_str()) && !known.contains(&b.item.id);
            if new && !s.bindings.iter().chain(list.iter()).any(|x| x.hotkey == b.hotkey || x.item.id == b.item.id) {
                list.push(b);
            }
        }
    }
    // Actions newer than the file get their shortcut, unless the keys are
    // taken or it was removed since.
    for a in NEW_ACTIONS.iter().filter(|id| !known.iter().any(|k| k == *id)).filter_map(|id| crate::actions::find(id)) {
        let (Some((_, h)), item) = (a.legacy, crate::actions::saved(a)) else { continue };
        let used = s.bindings.iter().chain(&s.window_bindings()).any(|b| b.hotkey == h && b.item.id != item.id);
        match s.shortcut_of(&item.id) {
            None if !used => s.bindings.push(Binding { hotkey: h, item }),
            // `migrate` gave it keys that something else was changed to.
            Some(has) if used && has == h => s.unbind(&item),
            _ => {}
        }
    }
    let everything = bindings::everything(&programs::everything_path(&s).to_string_lossy());
    for b in s.bindings.iter_mut().filter(|b| b.item.id == bindings::OLD_EVERYTHING) {
        b.item = everything.clone();
    }
    for r in s.shortcuts_off.iter_mut().filter(|r| r.item == bindings::OLD_EVERYTHING) {
        r.item = everything.id.clone();
    }
    s
}

fn to_text(s: &Settings) -> String {
    let text = format!(
        "; drawer settings\n\
         copy_ms={}\n\
         ready_ms={}\n\
         post_ms={}\n",
        s.copy_ms, s.ready_ms, s.post_ms
    );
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
    shortcuts += "\n; The clipboard history's own shortcuts\nclipboard_shortcuts_saved=1\n";
    for b in &s.clip_bindings {
        shortcuts += &format!("; {}\nclipboard_shortcut={}\n", describe(b.hotkey), bindings::format(b));
    }
    shortcuts += "\n; The dictations' own shortcuts\ndictation_shortcuts_saved=1\n";
    for b in &s.dictation_bindings {
        shortcuts += &format!("; {}\ndictation_shortcut={}\n", describe(b.hotkey), bindings::format(b));
    }
    shortcuts += &format!("\n; Actions that got their first shortcut already\nshortcuts_known={}\n", [&NEW_ACTIONS[..], &NEW_KEYS].concat().join(","));
    shortcuts += "\n; Shortcuts off while a program is focused: shortcut_off=<exe><TAB><item id>\nshortcuts_off_saved=1\n";
    // A removed shortcut takes its programs with it, wherever it was removed.
    for r in s.shortcuts_off.iter().filter(|r| bindings::of(&s.bindings, &r.item).is_some()) {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        shortcuts += &format!("shortcut_off={}\t{}\n", clean(&r.exe), clean(&r.item));
    }
    text
        + "\n; OCR + text cleanup. API keys are stored here in plain text: keep this file private.\n"
        + &format!(
            "vision_key={}\n\
             ; language hints, comma-separated (en, iw = Hebrew); empty = auto-detect\n\
             vision_langs={}\n\
             vision_limit={}\n\
             ; auto | fluid | cloud\n\
             cleanup_engine={}\n\
             llama_server={}\n\
             fluid_model={}\n\
             fluid_port={}\n\
             fluid_idle_minutes={}\n\
             gemini_key={}\n\
             gemini_model={}\n\
             anthropic_key={}\n\
             anthropic_model={}\n",
            s.vision_key.0, s.vision_langs, s.vision_limit, s.engine.name(), s.llama_server, s.fluid_model,
            s.fluid_port, s.fluid_idle_min, s.gemini_key.0, s.gemini_model, s.anthropic_key.0, s.anthropic_model
        )
        + "\n; Programs. Empty paths: Drawer looks for them.\n"
        + &format!(
            "everything_exe={}\nseven_zip={}\nzed_exe={}\nffmpeg_exe={}\nyt_dlp_exe={}\nnode_exe={}\nclipboard_history={}\nclipboard_keep={}\n",
            s.everything_exe, s.seven_zip, s.zed_exe, s.ffmpeg_exe, s.yt_dlp_exe, s.node_exe, s.clip_history as u8, s.clip_keep
        )
        + "\n; To copy by name: saved_text=<name><TAB><text>, or saved_item=<JSON> if it's more than a line\n"
        + &s.saved_texts.iter().map(|t| saved_texts::line(t) + "\n").collect::<String>()
        + "\n; Dictation. Empty paths: where FluidVoice has them.\n"
        + &format!("dictation_cleanup={}\ndictation_keep={}\nspeech_engine={}\nspeech_model={}\n", s.dictation_clean as u8, s.dictation_keep, s.speech_dll, s.speech_model)
        + &shortcuts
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
    use crate::actions;
    use std::fs;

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

    fn hotkey_of(s: &Settings, action: &str) -> Option<Hotkey> {
        bindings::of(&s.bindings, &actions::item_id(actions::find(action).unwrap())).map(|b| b.hotkey)
    }

    const CTRL_ALT: u32 = MOD_CONTROL | MOD_ALT;

    #[test]
    fn new_install_gets_the_default_shortcuts() {
        let s = parse("");
        assert_eq!(hotkey_of(&s, "layout-swap"), Some(Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_F10 as u32 }));
        assert_eq!(hotkey_of(&s, "caps-swap"), Some(Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_F11 as u32 }));
        for (id, key) in [("clean-selection", 'C'), ("ocr", 'O'), ("ocr-clean", 'P'), ("terminal", 'T'), ("7zip", 'X'), ("zed", 'Z')] {
            assert_eq!(hotkey_of(&s, id), Some(Hotkey { mods: CTRL_ALT, vk: key as u32 }), "{id}");
        }
        assert_eq!(hotkey_of(&s, "search-bar"), Some(Hotkey { mods: MOD_ALT, vk: VK_SPACE as u32 }));
        assert_eq!(hotkey_of(&s, "settings"), None);
        let everything = bindings::everything(&programs::everything_path(&s).to_string_lossy());
        assert_eq!(s.bindings.iter().find(|b| b.item == everything).map(|b| b.hotkey), Some(Hotkey { mods: CTRL_ALT, vk: 'F' as u32 }));
        assert_eq!(hotkey_of(&s, "clipboard"), Some(Hotkey { mods: CTRL_ALT, vk: 'V' as u32 }));
        assert_eq!(hotkey_of(&s, "screenshot"), Some(Hotkey { mods: CTRL_ALT, vk: 'S' as u32 }));
        assert_eq!(hotkey_of(&s, "dictate"), Some(Hotkey { mods: CTRL_ALT, vk: 'D' as u32 }));
        assert_eq!(s.dictation_bindings, keys::defaults(keys::DICTATION));
        assert_eq!(s.bindings.len(), 13);
    }

    #[test]
    fn default_paths_were_never_chosen() {
        let zed = programs::default_zed();
        let s = parse(&format!("zed_exe={}\nfluid_model={}\nseven_zip=D:\\7\\7zG.exe\nffmpeg_exe=D:\\f f\\ffmpeg.exe\n", zed.display(), default_model_path()));
        assert!(s.zed_exe.is_empty() && s.fluid_model.is_empty() && s.everything_exe.is_empty());
        let again = parse(&to_text(&s));
        assert_eq!((again.seven_zip.as_str(), again.ffmpeg_exe.as_str(), again.zed_exe.as_str()), (r"D:\7\7zG.exe", r"D:\f f\ffmpeg.exe", ""));
    }

    #[test]
    fn old_ini_migrates() {
        // An ini from before bindings: a changed shortcut, a turned-off one,
        // and the rest missing (so their defaults).
        let old = "; drawer settings\nlang_hotkey=6,121\ncaps_hotkey=6,0\ncopy_ms=500\nterminal_hotkey=3,89\nterminal_skip=AfterFX.exe\n";
        let s = parse(old);
        assert_eq!(s.copy_ms, 500);
        assert_eq!(hotkey_of(&s, "layout-swap"), Some(Hotkey { mods: 6, vk: 121 }));
        assert_eq!(hotkey_of(&s, "caps-swap"), None); // was off, stays off
        assert_eq!(hotkey_of(&s, "terminal"), Some(Hotkey { mods: 3, vk: 'Y' as u32 }));
        assert_eq!(hotkey_of(&s, "zed"), Some(Hotkey { mods: CTRL_ALT, vk: 'Z' as u32 }));
        // saved in the new format, it reads back the same, and stays off
        let again = parse(&to_text(&s));
        assert_eq!(again.bindings, s.bindings);
        assert_eq!(hotkey_of(&again, "caps-swap"), None);
        assert!(!to_text(&s).contains("_hotkey="));
    }

    #[test]
    fn the_everything_action_becomes_the_program() {
        let exe = r"D:\Apps\Everything\Everything.exe";
        let program = bias_item("everything", exe, "Everything");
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

    #[test]
    fn bindings_round_trip() {
        let mut s = parse("");
        let app = bias_item("apps", r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", "Calculator");
        let file = bias_item("everything", r"C:\Users\me\Documents\Q3 = report.xlsx", "Q3 = report.xlsx");
        bindings::assign(&mut s.bindings, Hotkey { mods: CTRL_ALT, vk: 'K' as u32 }, app);
        bindings::assign(&mut s.bindings, Hotkey { mods: MOD_WIN | MOD_SHIFT, vk: VK_F5 as u32 }, file);
        bindings::remove(&mut s.bindings, &actions::item_id(actions::find("7zip").unwrap()));
        let again = parse(&to_text(&s));
        assert_eq!(again.bindings, s.bindings);
        // all removed stays removed (no defaults coming back)
        s.bindings.clear();
        assert!(parse(&to_text(&s)).bindings.is_empty());
    }

    #[test]
    fn search_keys_are_shortcuts_too() {
        let key = |i: usize| keys::ALL[i].saved();
        let ctrl = |c: char| Hotkey { mods: MOD_CONTROL, vk: c as u32 };
        let mut s = parse("shortcuts_saved=1\nshortcuts_known=clipboard,screenshot,dictate\n"); // from before they could change
        assert_eq!(s.search_bindings, keys::defaults(keys::SEARCH));
        assert_eq!(s.shortcut_of(&key(3).id), Some(ctrl('P')));
        // one key takes another's, as anywhere
        assert_eq!(s.bind(ctrl('N'), key(3)), Ok(Some(key(4))));
        s.unbind(&key(8));
        let again = parse(&to_text(&s));
        assert_eq!(again.search_bindings, s.search_bindings);
        assert_eq!((again.shortcut_of(&key(3).id), again.shortcut_of(&key(4).id), again.shortcut_of(&key(8).id)), (Some(ctrl('N')), None, None));
        assert!(again.bindings.is_empty()); // the tray doesn't get them
        // one that works anywhere takes a search key's, but not the reverse
        let app = bias_item("apps", "x", "X");
        assert_eq!(s.bind(ctrl('F'), app.clone()), Ok(Some(key(7))));
        assert!(s.bind(ctrl('F'), key(7)).is_err());
        assert_eq!(s.shortcut_of("x"), Some(ctrl('F')));
    }

    #[test]
    fn the_clipboard_history_gets_its_shortcut_once() {
        let h = Hotkey { mods: CTRL_ALT, vk: 'V' as u32 };
        // saved before there was one
        let mut s = parse("shortcuts_saved=1\n");
        assert_eq!(hotkey_of(&s, "clipboard"), Some(h));
        assert_eq!(s.clip_bindings, keys::defaults(keys::CLIPBOARD));
        s.unbind(&actions::saved(actions::find("clipboard").unwrap()));
        s.unbind(&keys::of(keys::CLIPBOARD).next().unwrap().saved());
        (s.clip_history, s.clip_keep) = (false, 20);
        let s = parse(&to_text(&s));
        assert_eq!((hotkey_of(&s, "clipboard"), s.clip_bindings.len(), s.clip_history, s.clip_keep), (None, keys::defaults(keys::CLIPBOARD).len() - 1, false, 20));
        // not from something the user gave these keys
        let s = parse(&format!("shortcut={},{}\tapps\tx\tX\n", h.mods, h.vk));
        assert_eq!((hotkey_of(&s, "clipboard"), s.shortcut_of("x")), (None, Some(h)));
    }

    #[test]
    fn new_keys_of_a_window_come_once() {
        let save = Hotkey { mods: MOD_CONTROL, vk: 'S' as u32 };
        let old = "shortcuts_saved=1\nclipboard_shortcuts_saved=1\nclipboard_shortcut=2,80\tclipboard\tclipboard:pin\tPin\n";
        let mut s = parse(old);
        assert_eq!((s.clip_bindings.len(), s.shortcut_of("clipboard:save")), (2, Some(save)));
        s.unbind(&s.clip_bindings[1].item.clone());
        assert_eq!(parse(&to_text(&s)).clip_bindings, s.clip_bindings); // removed for good
        // not from something else the user gave these keys
        let s = parse(&format!("{old}clipboard_shortcut=2,83\tclipboard\tclipboard:remove\tRemove\n"));
        assert_eq!(s.shortcut_of("clipboard:save"), None);
    }

    #[test]
    fn new_actions_get_their_shortcut_once() {
        let action = |id: &str| actions::saved(actions::find(id).unwrap());
        let (d, shot) = (Hotkey { mods: CTRL_ALT, vk: 'D' as u32 }, Hotkey { mods: CTRL_ALT, vk: 'S' as u32 });
        // saved before there were these
        let old = "shortcuts_saved=1\nclipboard_shortcuts_saved=1\n";
        let mut s = parse(old);
        assert_eq!((hotkey_of(&s, "dictate"), hotkey_of(&s, "screenshot"), hotkey_of(&s, "clipboard")), (Some(d), Some(shot), None));
        // removed or changed stays so
        s.unbind(&action("dictate"));
        s.bind(Hotkey { mods: CTRL_ALT, vk: 'M' as u32 }, action("screenshot")).unwrap();
        let s = parse(&to_text(&s));
        assert_eq!((hotkey_of(&s, "dictate"), hotkey_of(&s, "screenshot").map(|h| h.vk)), (None, Some('M' as u32)));
        // not from what has the keys: anywhere, in any of the windows...
        for (key, source, item) in [("shortcut", "apps", "x"), ("search_shortcut", "search", "search:pin"), ("clipboard_shortcut", "clipboard", "clipboard:pin"), ("dictation_shortcut", "dictation", "dictation:play")] {
            let s = parse(&format!("{old}search_shortcuts_saved=1\ndictation_shortcuts_saved=1\n{key}={},{}\t{source}\t{item}\tX\n", d.mods, d.vk));
            assert_eq!((hotkey_of(&s, "dictate"), s.shortcut_of(item)), (None, Some(d)), "{key}");
            assert_eq!(hotkey_of(&s, "screenshot"), Some(shot));
        }
        // ...or before bindings
        let s = parse(&format!("terminal_hotkey={},{}\n", d.mods, d.vk));
        assert_eq!((hotkey_of(&s, "terminal"), hotkey_of(&s, "dictate"), hotkey_of(&s, "screenshot")), (Some(d), None, Some(shot)));
    }

    #[test]
    fn enter_copies_where_it_pasted() {
        let old = "shortcuts_saved=1\nclipboard_shortcuts_saved=1\nclipboard_shortcut=0,13\tclipboard\tclipboard:paste\tPaste\nclipboard_shortcut=2,80\tclipboard\tclipboard:pin\tPin\nclipboard_shortcut=2,81\tclipboard\tclipboard:gone\tGone\n";
        let s = parse(old);
        assert_eq!(s.shortcut_of("clipboard:copy"), Some(Hotkey { mods: 0, vk: VK_RETURN as u32 }));
        assert_eq!((s.shortcut_of("clipboard:paste"), s.shortcut_of("clipboard:gone")), (None, None));
        assert_eq!(s.shortcut_of("clipboard:pin"), Some(Hotkey { mods: MOD_CONTROL, vk: 'P' as u32 }));
        assert_eq!(parse(&to_text(&s)).clip_bindings, s.clip_bindings);
        // one we don't know goes, also with nothing to rename
        let s = parse("shortcuts_known=clipboard:save\nclipboard_shortcuts_saved=1\nclipboard_shortcut=2,81\tclipboard\tclipboard:gone\tGone\n");
        assert!(s.clip_bindings.is_empty());
    }

    #[test]
    fn saved_texts_round_trip() {
        let mut s = parse("");
        assert!(s.saved_texts.is_empty());
        for (name, text) in [("notes", "https://example.com/?key=a#+$7=;"), ("two lines", "a = 1\n; b\n"), ("Work mail", "me@example.com")] {
            s.saved_texts.push(SavedText::plain(name, text));
        }
        assert_eq!(parse(&to_text(&s)).saved_texts, s.saved_texts);
    }

    #[test]
    fn dictation_settings_round_trip() {
        let s = parse("");
        assert!(s.dictation_clean && s.dictation_keep == 200 && s.speech_dll.is_empty() && s.speech_model.is_empty());
        let mut s = parse(&to_text(&s));
        assert!(s.dictation_clean && s.speech_dll.is_empty());
        (s.dictation_clean, s.dictation_keep) = (false, 5);
        (s.speech_dll, s.speech_model) = (r"D:\a b\parakeet.dll".into(), r"D:\m.gguf".into());
        s.unbind(&keys::of(keys::DICTATION).next().unwrap().saved());
        let again = parse(&to_text(&s));
        assert_eq!((again.dictation_clean, again.dictation_keep, &again.speech_dll, &again.speech_model), (false, 5, &s.speech_dll, &s.speech_model));
        assert_eq!(again.dictation_bindings, s.dictation_bindings);
    }

    #[test]
    fn off_rules_migrate_and_round_trip() {
        let rule = |exe: &str, item: &str| OffRule { exe: exe.into(), item: item.into() };
        // new install, and the old terminal-only list
        assert_eq!(parse("").shortcuts_off, vec![rule("AfterFX.exe", "action:terminal")]);
        let mut s = parse("terminal_skip=AfterFX.exe, Blender.exe\n");
        assert_eq!(s.shortcuts_off, vec![rule("AfterFX.exe", "action:terminal"), rule("Blender.exe", "action:terminal")]);
        s.shortcuts_off.push(rule("game.exe", "action:ocr"));
        assert_eq!(parse(&to_text(&s)).shortcuts_off, s.shortcuts_off);
        assert!(is_off(&s.shortcuts_off, "GAME.EXE", "action:ocr"));
        assert!(is_off(&s.shortcuts_off, "afterfx.exe", "action:terminal"));
        assert!(!is_off(&s.shortcuts_off, "afterfx.exe", "action:ocr"));
        // a shortcut that's gone takes its rules with it, and only its own
        bindings::remove(&mut s.bindings, "action:terminal");
        assert_eq!(parse(&to_text(&s)).shortcuts_off, vec![rule("game.exe", "action:ocr")]);
        // emptied stays empty
        s.shortcuts_off.clear();
        assert!(parse(&to_text(&s)).shortcuts_off.is_empty());
    }

    fn bias_item(source: &str, id: &str, title: &str) -> crate::spotlight::bias::Saved {
        crate::spotlight::bias::Saved { source: source.into(), id: id.into(), title: title.into() }
    }
}
