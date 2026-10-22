//! User settings, stored as `langswap.ini` next to the exe.

use std::sync::Mutex;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// A global shortcut: RegisterHotKey MOD_* flags + virtual key. vk 0 = off.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Hotkey {
    pub mods: u32,
    pub vk: u32,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub lang: Hotkey,
    pub caps: Hotkey,
    /// How long to wait for the app to put the selection on the clipboard.
    pub copy_ms: u64,
    /// Max wait for the app to pick up our text before pasting.
    pub ready_ms: u64,
    /// Wait after Ctrl+V before the user's clipboard is restored, for apps
    /// that fetched our text before the paste. Other apps signal their read.
    pub post_ms: u64,
    /// Re-check right before Ctrl+V that our text is still on the clipboard.
    pub clipboard_check: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            lang: Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_F10 as u32 },
            caps: Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_F11 as u32 },
            copy_ms: 400,
            ready_ms: 400,
            post_ms: 300,
            clipboard_check: true,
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
        .map(|p| p.with_file_name("langswap.ini"))
        .unwrap_or_else(|_| "langswap.ini".into())
}

fn parse_hotkey(v: &str) -> Option<Hotkey> {
    let (m, k) = v.split_once(',')?;
    Some(Hotkey { mods: m.trim().parse().ok()?, vk: k.trim().parse().ok()? })
}

pub fn load() -> Settings {
    let mut s = Settings::default();
    if let Ok(text) = std::fs::read_to_string(path()) {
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
                _ => {}
            }
        }
    }
    s
}

pub fn save(s: &Settings) -> std::io::Result<()> {
    let text = format!(
        "; langswap settings. Hotkeys are <modifiers>,<virtual key>; modifiers: 1 Alt, 2 Ctrl, 4 Shift, 8 Win. vk 0 = off.\n\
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
