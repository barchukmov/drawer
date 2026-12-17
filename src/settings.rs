//! User settings, stored as `drawer.ini` next to the exe.

use std::sync::Mutex;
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

#[derive(Clone, Debug)]
pub struct Settings {
    pub lang: Hotkey,
    pub caps: Hotkey,
    /// Clean up the selected text in place.
    pub clean: Hotkey,
    /// Snip a region and OCR it to the clipboard.
    pub ocr: Hotkey,
    /// Snip, OCR, then clean up.
    pub ocr_clean: Hotkey,
    /// Windows Terminal in the active Explorer folder.
    pub terminal: Hotkey,
    /// Open / focus Everything.
    pub everything: Hotkey,
    /// 7-Zip: extract selected archives / zip selected folders in Explorer.
    pub zip: Hotkey,
    /// Show / hide the spotlight search bar.
    pub spotlight: Hotkey,
    /// Zed in the active Explorer folder, or with its selected files.
    pub zed: Hotkey,
    /// How long to wait for the app to put the selection on the clipboard.
    pub copy_ms: u64,
    /// Max wait for the app to pick up our text before pasting.
    pub ready_ms: u64,
    /// Wait after Ctrl+V before the user's clipboard is restored, for apps
    /// that fetched our text before the paste. Other apps signal their read.
    pub post_ms: u64,
    /// Re-check right before Ctrl+V that our text is still on the clipboard.
    pub clipboard_check: bool,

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

    pub everything_exe: String,
    pub seven_zip: String,
    pub zed_exe: String,
    /// Apps (exe names, comma-separated) that keep the terminal shortcut for themselves.
    pub terminal_skip: String,
}

pub fn default_model_path() -> String {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_default();
    format!("{base}\\FluidVoice\\FluidIntelligence\\Models\\fluid-1.1-pico-q4_k_m.gguf")
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            lang: Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_F10 as u32 },
            caps: Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_F11 as u32 },
            clean: Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: 'C' as u32 },
            ocr: Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: 'O' as u32 },
            ocr_clean: Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: 'P' as u32 },
            terminal: Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: 'T' as u32 },
            everything: Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: 'F' as u32 },
            zip: Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: 'X' as u32 },
            spotlight: Hotkey { mods: MOD_ALT, vk: VK_SPACE as u32 },
            zed: Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: 'Z' as u32 },
            copy_ms: 400,
            ready_ms: 400,
            post_ms: 300,
            clipboard_check: true,
            vision_key: Secret::default(),
            vision_langs: "en,iw".into(),
            vision_limit: 1000,
            engine: Engine::Auto,
            llama_server: String::new(),
            fluid_model: default_model_path(),
            fluid_port: 47611,
            fluid_idle_min: 15,
            gemini_key: Secret::default(),
            gemini_model: "gemini-2.5-flash".into(),
            anthropic_key: Secret::default(),
            anthropic_model: "claude-haiku-5-5".into(),
            everything_exe: crate::tools::default_everything(),
            seven_zip: crate::tools::default_seven_zip(),
            zed_exe: crate::tools::default_zed(),
            terminal_skip: "AfterFX.exe".into(),
        }
    }
}

static CURRENT: Mutex<Option<Settings>> = Mutex::new(None);

pub fn get() -> Settings {
    CURRENT.lock().unwrap().clone().unwrap_or_default()
}

pub fn set(s: Settings) {
    *CURRENT.lock().unwrap() = Some(s);
}

fn path() -> std::path::PathBuf {
    std::env::current_exe()
        .map(|p| p.with_file_name("drawer.ini"))
        .unwrap_or_else(|_| "drawer.ini".into())
}

fn parse_hotkey(v: &str) -> Option<Hotkey> {
    let (m, k) = v.split_once(',')?;
    Some(Hotkey { mods: m.trim().parse().ok()?, vk: k.trim().parse().ok()? })
}

/// Reads `name` next to the exe, falling back to the file langswap (drawer's
/// old name) used, so settings and counters survive the rename.
pub fn read_with_legacy(name: &str, legacy: &str) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    std::fs::read_to_string(exe.with_file_name(name)).or_else(|_| std::fs::read_to_string(exe.with_file_name(legacy))).ok()
}

pub fn load() -> Settings {
    let mut s = Settings::default();
    if let Some(text) = read_with_legacy("drawer.ini", "langswap.ini") {
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "lang_hotkey" => s.lang = parse_hotkey(v).unwrap_or(s.lang),
                "caps_hotkey" => s.caps = parse_hotkey(v).unwrap_or(s.caps),
                "copy_ms" => s.copy_ms = v.parse().unwrap_or(s.copy_ms),
                "ready_ms" => s.ready_ms = v.parse().unwrap_or(s.ready_ms),
                "post_ms" => s.post_ms = v.parse().unwrap_or(s.post_ms),
                "clipboard_check" => s.clipboard_check = v == "1" || v.eq_ignore_ascii_case("true"),
                "clean_hotkey" => s.clean = parse_hotkey(v).unwrap_or(s.clean),
                "ocr_hotkey" => s.ocr = parse_hotkey(v).unwrap_or(s.ocr),
                "ocr_clean_hotkey" => s.ocr_clean = parse_hotkey(v).unwrap_or(s.ocr_clean),
                "vision_key" => s.vision_key = Secret(v.into()),
                "vision_langs" => s.vision_langs = v.into(),
                "vision_limit" => s.vision_limit = v.parse().unwrap_or(s.vision_limit),
                "cleanup_engine" => s.engine = Engine::parse(v).unwrap_or(s.engine),
                "llama_server" => s.llama_server = v.into(),
                "fluid_model" if !v.is_empty() => s.fluid_model = v.into(),
                "fluid_port" => s.fluid_port = v.parse().unwrap_or(s.fluid_port),
                "fluid_idle_minutes" => s.fluid_idle_min = v.parse().unwrap_or(s.fluid_idle_min),
                "gemini_key" => s.gemini_key = Secret(v.into()),
                "gemini_model" if !v.is_empty() => s.gemini_model = v.into(),
                "anthropic_key" => s.anthropic_key = Secret(v.into()),
                "anthropic_model" if !v.is_empty() => s.anthropic_model = v.into(),
                "terminal_hotkey" => s.terminal = parse_hotkey(v).unwrap_or(s.terminal),
                "everything_hotkey" => s.everything = parse_hotkey(v).unwrap_or(s.everything),
                "zip_hotkey" => s.zip = parse_hotkey(v).unwrap_or(s.zip),
                "spotlight_hotkey" => s.spotlight = parse_hotkey(v).unwrap_or(s.spotlight),
                "zed_hotkey" => s.zed = parse_hotkey(v).unwrap_or(s.zed),
                "zed_exe" if !v.is_empty() => s.zed_exe = v.into(),
                "everything_exe" if !v.is_empty() => s.everything_exe = v.into(),
                "seven_zip" if !v.is_empty() => s.seven_zip = v.into(),
                "terminal_skip" => s.terminal_skip = v.into(),
                _ => {}
            }
        }
    }
    s
}

pub fn save(s: &Settings) -> std::io::Result<()> {
    let text = format!(
        "; drawer settings. Hotkeys are <modifiers>,<virtual key>; modifiers: 1 Alt, 2 Ctrl, 4 Shift, 8 Win. vk 0 = off.\n\
         ; lang_hotkey = {}\n\
         lang_hotkey={},{}\n\
         ; caps_hotkey = {}\n\
         caps_hotkey={},{}\n\
         copy_ms={}\n\
         ready_ms={}\n\
         post_ms={}\n\
         clipboard_check={}\n",
        describe(s.lang), s.lang.mods, s.lang.vk,
        describe(s.caps), s.caps.mods, s.caps.vk,
        s.copy_ms, s.ready_ms, s.post_ms, s.clipboard_check as u8
    );
    let hk = |name: &str, h: Hotkey| format!("; {name} = {}\n{name}={},{}\n", describe(h), h.mods, h.vk);
    let text = text
        + "\n; OCR + text cleanup. API keys are stored here in plain text: keep this file private.\n"
        + &hk("clean_hotkey", s.clean)
        + &hk("ocr_hotkey", s.ocr)
        + &hk("ocr_clean_hotkey", s.ocr_clean)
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
        + "\n; Explorer shortcuts\n"
        + &hk("terminal_hotkey", s.terminal)
        + &hk("everything_hotkey", s.everything)
        + &hk("zip_hotkey", s.zip)
        + &hk("zed_hotkey", s.zed)
        + &format!(
            "everything_exe={}\nseven_zip={}\nzed_exe={}\n; apps that keep the terminal shortcut, comma-separated exe names\nterminal_skip={}\n",
            s.everything_exe, s.seven_zip, s.zed_exe, s.terminal_skip
        )
        + "\n; Search bar\n"
        + &hk("spotlight_hotkey", s.spotlight);
    std::fs::write(path(), text)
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
