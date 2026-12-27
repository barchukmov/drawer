//! Synthetic keystrokes. Every event carries both the virtual key and the real
//! scan code (raw-input apps like Blender read the scan code), and navigation
//! keys carry the extended flag so they are not mistaken for numpad 7/1.

use crate::platform::wait::pump_for;
use crate::platform::window::in_front;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

#[cfg(not(test))]
const MAGIC: usize = 0x4C53_5750; // "LSWP", marks our own injected input

#[derive(Clone, Copy)]
#[cfg_attr(test, allow(dead_code))]
struct Key {
    vk: u16,
    sc: u16,
    ext: bool,
}

const CTRL: Key = Key { vk: VK_CONTROL, sc: 0x1D, ext: false };
const SHIFT: Key = Key { vk: VK_SHIFT, sc: 0x2A, ext: false };
const HOME: Key = Key { vk: VK_HOME, sc: 0x47, ext: true };
const END: Key = Key { vk: VK_END, sc: 0x4F, ext: true };
const DELETE: Key = Key { vk: VK_DELETE, sc: 0x53, ext: true };
const KEY_C: Key = Key { vk: 0x43, sc: 0x2E, ext: false };
const KEY_V: Key = Key { vk: 0x56, sc: 0x2F, ext: false };
const CAPS: Key = Key { vk: VK_CAPITAL, sc: 0x3A, ext: false };
const ALT: Key = Key { vk: VK_MENU, sc: 0x38, ext: false };
const LWIN: Key = Key { vk: VK_LWIN, sc: 0x5B, ext: true };

#[cfg(not(test))]
fn ev(k: Key, up: bool) -> INPUT {
    let mut flags = 0;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if k.ext {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: k.vk, wScan: k.sc, dwFlags: flags, time: 0, dwExtraInfo: MAGIC },
        },
    }
}

/// False if Windows didn't let all of it through: it doesn't for a program run
/// as administrator.
#[cfg(not(test))]
fn chord(mods: &[Key], key: Key) -> bool {
    let mut v = Vec::new();
    for &m in mods {
        v.push(ev(m, false));
    }
    v.push(ev(key, false));
    v.push(ev(key, true));
    for &m in mods.iter().rev() {
        v.push(ev(m, true));
    }
    let sent = unsafe { SendInput(v.len() as u32, v.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
    sent as usize == v.len()
}

/// The tests press no real keys.
#[cfg(test)]
fn chord(mods: &[Key], key: Key) -> bool {
    crate::platform::fake::press(mods.iter().map(|m| m.vk).collect(), key.vk)
}

pub fn copy() -> bool {
    chord(&[CTRL], KEY_C)
}
pub fn paste() -> bool {
    chord(&[CTRL], KEY_V)
}
pub fn select_line(target: windows_sys::Win32::Foundation::HWND) -> bool {
    if !in_front(target) || !chord(&[], HOME) {
        return false;
    }
    pump_for(30);
    in_front(target) && chord(&[SHIFT], END)
}
pub fn end() {
    chord(&[], END);
}
pub fn delete() {
    chord(&[], DELETE);
}
pub fn toggle_caps() {
    chord(&[], CAPS);
}

/// True while a modifier, a mouse button or the hotkey's own key is down.
#[cfg(test)]
pub fn any_held(_: u32) -> bool {
    crate::platform::fake::held()
}

/// True while a modifier, a mouse button or the hotkey's own key is down.
#[cfg(not(test))]
pub fn any_held(hotkey_vk: u32) -> bool {
    const KEYS: [u16; 7] = [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_LBUTTON, VK_RBUTTON];
    KEYS.iter()
        .map(|&k| k as i32)
        .chain([hotkey_vk as i32])
        .any(|k| unsafe { GetAsyncKeyState(k) } as u16 & 0x8000 != 0)
}

/// Re-sends a shortcut to the foreground app (our hotkey must be
/// unregistered first). Modifiers the user still holds are not pressed again.
pub fn send_hotkey(mods: u32, vk: u32) {
    let held = |k: u16| unsafe { GetAsyncKeyState(k as i32) } as u16 & 0x8000 != 0;
    let mut press = Vec::new();
    for (flag, key) in [(MOD_CONTROL, CTRL), (MOD_SHIFT, SHIFT), (MOD_ALT, ALT), (MOD_WIN, LWIN)] {
        if mods & flag != 0 && !held(key.vk) {
            press.push(key);
        }
    }
    let sc = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) } as u16;
    chord(&press, Key { vk: vk as u16, sc, ext: false });
}
