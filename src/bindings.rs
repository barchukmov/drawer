//! Keyboard shortcuts for anything the search bar finds: an action, an app,
//! a file or a folder. A binding is a key combination and the item it opens.
//!
//! They live in drawer.ini, one line each:
//! `shortcut=<modifiers>,<vk>\t<source>\t<item id>\t<title>`. Before
//! bindings, each job had its own `<job>_hotkey=` key; `migrate` turns those
//! (or their defaults) into bindings to the matching actions once.
//!
//! What a binding points at may not be there: a command that's gone, or not
//! registered yet. It's kept all the same (`core::registry`).

use crate::base::refs::{ItemRef, ACTIONS};
use crate::settings::{is_off, Hotkey, OffRule};
use std::collections::HashMap;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// The drawer.ini key of a binding line.
pub const KEY: &str = "shortcut";
/// Written once bindings are saved: from then on the old `*_hotkey` keys
/// (and their defaults) are ignored, so a removed shortcut stays removed.
pub const SAVED_KEY: &str = "shortcuts_saved";

#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    pub hotkey: Hotkey,
    pub item: ItemRef,
}

pub fn parse_hotkey(v: &str) -> Option<Hotkey> {
    let (m, k) = v.split_once(',')?;
    Some(Hotkey { mods: m.trim().parse().ok()?, vk: k.trim().parse().ok()? })
}

/// A `shortcut=` value.
pub fn parse(v: &str) -> Option<Binding> {
    let mut f = v.split('\t');
    let hotkey = parse_hotkey(f.next()?)?;
    let (source, id) = (f.next()?.trim(), f.next()?.trim());
    if hotkey.vk == 0 || source.is_empty() || id.is_empty() {
        return None;
    }
    Some(Binding { hotkey, item: ItemRef { source: source.into(), id: id.into(), title: f.next().unwrap_or("").trim().into() } })
}

/// The `shortcut=` value for a binding.
pub fn format(b: &Binding) -> String {
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    format!("{},{}\t{}\t{}\t{}", b.hotkey.mods, b.hotkey.vk, clean(&b.item.source), clean(&b.item.id), clean(&b.item.title))
}

/// A command's id in `shortcuts_known`, which has actions without their prefix.
pub fn known_as(id: &str) -> &str {
    id.strip_prefix("action:").unwrap_or(id)
}

/// The keys from before bindings, and the actions they were for. Files still
/// have them, so none goes, also if its action does.
const LEGACY: [(&str, &str); 12] = [
    ("lang_hotkey", "action:layout-swap"),
    ("caps_hotkey", "action:caps-swap"),
    ("clean_hotkey", "action:clean-selection"),
    ("ocr_hotkey", "action:ocr"),
    ("ocr_clean_hotkey", "action:ocr-clean"),
    ("screenshot_hotkey", "action:screenshot"),
    ("dictate_hotkey", "action:dictate"),
    ("terminal_hotkey", "action:terminal"),
    ("zip_hotkey", "action:7zip"),
    ("zed_hotkey", "action:zed"),
    ("spotlight_hotkey", "action:search-bar"),
    ("clipboard_hotkey", "action:clipboard"),
];
/// Opening Everything had one of them too.
const EVERYTHING_KEY: &str = "everything_hotkey";

/// Whether it's one of the keys from before bindings, which `migrate` knows.
pub fn is_legacy_key(key: &str) -> bool {
    key == EVERYTHING_KEY || LEGACY.iter().any(|(k, _)| *k == key)
}

/// The actions whose old key was set to nothing.
pub fn turned_off(legacy: &HashMap<String, String>) -> impl Iterator<Item = &'static str> + use<'_> {
    LEGACY.into_iter().filter(|(key, _)| legacy.get(*key).and_then(|v| parse_hotkey(v)).is_some_and(|h| h.vk == 0)).map(|(_, id)| id)
}

/// The bindings an ini from before bindings meant: each action's old key, or
/// its default (in `defaults`) when the key is missing. A key set to vk 0 was
/// turned off and stays off. `legacy` maps ini keys to their values.
pub fn migrate(legacy: &HashMap<String, String>, defaults: Vec<Binding>, everything_exe: &str) -> Vec<Binding> {
    let old = |key: &str| legacy.get(key).and_then(|v| parse_hotkey(v));
    let mut list = defaults;
    for (key, id) in LEGACY {
        let Some(hotkey) = old(key) else { continue };
        match list.iter_mut().find(|b| b.item.id == id) {
            Some(b) => b.hotkey = hotkey,
            None => list.push(Binding { hotkey, item: ItemRef { source: ACTIONS.into(), id: id.into(), title: known_as(id).into() } }),
        }
    }
    let find_files = old(EVERYTHING_KEY).unwrap_or(Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: 'F' as u32 });
    list.push(Binding { hotkey: find_files, item: everything(everything_exe) });
    list.retain(|b| b.hotkey.vk != 0);
    list
}

/// Opening Everything was an action once; it's a program like any other. Until
/// its path is known, settings just read have this in its place.
pub const OLD_EVERYTHING: &str = "action:everything";
/// The source of files and programs (`spotlight::sources::everything::NAME`).
pub const FILES: &str = "everything";

/// The Everything program as a bindable item.
pub fn everything(exe: &str) -> ItemRef {
    ItemRef { source: FILES.into(), id: exe.trim().trim_matches('"').into(), title: "Everything".into() }
}

// ------------------------------------------- off while focused ------------

/// What a binding's RegisterHotKey is at.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reg {
    On,
    /// A rule has it off for the focused program.
    Off,
    /// Another app holds the keys. Asked again as the focus moves, in case
    /// they were let go, but reported only the first time.
    Refused,
    /// Its command is missing, so the keys are left to other programs. It's
    /// on again once the settings are loaded with the command there.
    Missing,
}

/// Which bindings to register (true) or unregister (false) now that `exe` is
/// focused; what's right already isn't in it, so most focus changes do
/// nothing. By place in `list`, as are `state`s.
pub fn focus_changes(list: &[Binding], state: &[Reg], rules: &[OffRule], exe: &str) -> Vec<(usize, bool)> {
    let changes = list.iter().zip(state).enumerate().filter_map(|(i, (b, s))| {
        let on = *s != Reg::Missing && !is_off(rules, exe, &b.item.id);
        (on != (*s == Reg::On)).then_some((i, on))
    });
    // Refused and unwanted: nothing is registered, so nothing to undo.
    changes.filter(|&(i, on)| on || state[i] == Reg::On).collect()
}

/// The binding of an item, by id.
pub fn of<'a>(list: &'a [Binding], id: &str) -> Option<&'a Binding> {
    list.iter().find(|b| b.item.id == id)
}

/// Binds `hotkey` to `item`. An item has one shortcut and a shortcut one
/// item: the item's old one goes (the new one takes its place in the list),
/// and an item that had this combination loses it. Returns that item, so the
/// caller can say so.
pub fn assign(list: &mut Vec<Binding>, hotkey: Hotkey, item: ItemRef) -> Option<ItemRef> {
    let taken = list.iter().position(|b| b.hotkey == hotkey && b.item.id != item.id).map(|i| list.remove(i).item);
    match list.iter_mut().find(|b| b.item.id == item.id) {
        Some(b) => *b = Binding { hotkey, item },
        None => list.push(Binding { hotkey, item }),
    }
    taken
}

/// Moves an entry to another's index, the ones between shifting over. For
/// any list the user puts in order.
pub fn move_to<T>(list: &mut Vec<T>, from: usize, to: usize) {
    if from < list.len() {
        let x = list.remove(from);
        list.insert(to.min(list.len()), x);
    }
}

pub fn remove(list: &mut Vec<Binding>, id: &str) {
    list.retain(|b| b.item.id != id);
}

/// Whether another app holds the combination. Drawer's own shortcuts must
/// be paused (unregistered) while asking, or they count too.
pub fn check_free(h: Hotkey) -> Result<(), String> {
    unsafe {
        if RegisterHotKey(std::ptr::null_mut(), 0xBFFF, h.mods | MOD_NOREPEAT, h.vk) == 0 {
            return Err(format!("{} is already used by another app.", crate::settings::describe(h)));
        }
        UnregisterHotKey(std::ptr::null_mut(), 0xBFFF);
    }
    Ok(())
}

// ------------------------------------------------------------ recording ----

/// What a key press means while a shortcut box records.
#[derive(Debug, PartialEq)]
pub enum Recorded {
    /// A modifier alone, or a key we can't bind: keep waiting.
    Wait,
    /// Esc: stop recording, change nothing.
    Cancel,
    /// Backspace / Delete: remove the shortcut.
    Clear,
    Set(Hotkey),
    /// Not allowed; says why.
    Refused(&'static str),
}

pub use crate::base::refs::Place as Where;

/// GPUI's modifiers as MOD_* flags.
fn mod_flags(ctrl: bool, alt: bool, shift: bool, win: bool) -> u32 {
    [(ctrl, MOD_CONTROL), (alt, MOD_ALT), (shift, MOD_SHIFT), (win, MOD_WIN)].into_iter().filter(|(on, _)| *on).map(|(_, flag)| flag).sum()
}

/// A key press as a shortcut. None for a modifier alone, or a key we can't bind.
pub fn pressed(key: &str, ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<Hotkey> {
    Some(Hotkey { mods: mod_flags(ctrl, alt, shift, win), vk: vk_for(key)? })
}

/// GPUI key name + modifiers -> what to do. Shared by the Settings window
/// and the search bar, so both record the same way.
pub fn record(key: &str, ctrl: bool, alt: bool, shift: bool, win: bool, at: Where) -> Recorded {
    if matches!(key, "control" | "alt" | "shift" | "platform" | "function" | "capslock") {
        return Recorded::Wait;
    }
    let plain = !(ctrl || alt || shift || win);
    if plain && key == "escape" {
        return Recorded::Cancel;
    }
    // Delete removes a copy in the clipboard history, so there it's a key.
    if plain && (key == "backspace" || key == "delete" && !matches!(at, Where::Clipboard | Where::Dictation)) {
        return Recorded::Clear;
    }
    let Some(h) = pressed(key, ctrl, alt, shift, win) else { return Recorded::Wait };
    let function = (VK_F1 as u32..=VK_F24 as u32).contains(&h.vk);
    if at != Where::Anywhere {
        let alone = function || [VK_RETURN as u32, VK_TAB as u32, VK_DELETE as u32].contains(&h.vk);
        if (h.mods == 0 || h.mods == MOD_SHIFT) && !alone {
            return Recorded::Refused("Add Ctrl, Alt or Win to the key.");
        }
        // Ctrl+C copies what's selected in the history.
        let copy = at == Where::Clipboard && h.vk == VK_C as u32;
        if h.mods == MOD_CONTROL && !copy && [VK_A, VK_C, VK_V, VK_X, VK_Y, VK_Z].contains(&(h.vk as u16)) {
            return Recorded::Refused("The search box uses that to edit its text.");
        }
    } else if h.mods == 0 && !function {
        return Recorded::Refused("Add Ctrl, Alt, Shift or Win to the key.");
    }
    Recorded::Set(h)
}

/// Maps a GPUI key name to a Windows virtual key.
pub fn vk_for(key: &str) -> Option<u32> {
    let k = key.to_ascii_lowercase();
    if k.len() == 1 {
        let c = k.chars().next()?;
        if c.is_ascii_alphanumeric() {
            return Some(c.to_ascii_uppercase() as u32);
        }
        let scan = unsafe { VkKeyScanW(c as u16) };
        return (scan != -1).then_some((scan & 0xFF) as u32);
    }
    if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)) {
        return Some(VK_F1 as u32 + n - 1);
    }
    Some(match k.as_str() {
        "space" => VK_SPACE,
        "tab" => VK_TAB,
        "enter" => VK_RETURN,
        "insert" => VK_INSERT,
        "delete" => VK_DELETE,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "pause" => VK_PAUSE,
        _ => return None,
    } as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str) -> ItemRef {
        ItemRef { source: "everything".into(), id: id.into(), title: id.rsplit('\\').next().unwrap().into() }
    }

    const CTRL_ALT: u32 = MOD_CONTROL | MOD_ALT;

    #[test]
    fn line_round_trip() {
        let b = Binding { hotkey: Hotkey { mods: CTRL_ALT, vk: 'Q' as u32 }, item: item(r"C:\Work\Q3 report.xlsx") };
        assert_eq!(parse(&format(&b)), Some(b.clone()));
        // tabs in a title can't break the line
        let tabbed = Binding { item: ItemRef { title: "a\tb".into(), ..b.item.clone() }, ..b.clone() };
        assert_eq!(parse(&format(&tabbed)).unwrap().item.title, "a b");
        assert_eq!(parse("3,0\tapps\tx\tX"), None); // off isn't a binding
        assert_eq!(parse("3,81\tapps"), None);
        assert_eq!(parse("junk"), None);
    }

    #[test]
    fn an_old_key_outlives_its_action() {
        let k = |c: char| Hotkey { mods: CTRL_ALT, vk: c as u32 };
        let ocr = || Binding { hotkey: k('O'), item: ItemRef { source: ACTIONS.into(), id: "action:ocr".into(), title: "OCR".into() } };
        let old: HashMap<String, String> = [("ocr_hotkey", "3,81"), ("zed_hotkey", "3,90"), ("zip_hotkey", "3,0"), ("everything_hotkey", "3,0")].map(|(k, v)| (k.into(), v.into())).into();
        let got: Vec<_> = migrate(&old, vec![ocr()], "e.exe").into_iter().map(|b| (b.item.id, b.item.title, b.hotkey)).collect();
        assert_eq!(got, [("action:ocr".into(), "OCR".into(), k('Q')), ("action:zed".into(), "zed".to_string(), k('Z'))]);
        assert_eq!(migrate(&HashMap::new(), vec![ocr()], "e.exe"), [ocr(), Binding { hotkey: k('F'), item: everything("e.exe") }]);
    }

    #[test]
    fn one_item_one_shortcut() {
        let k = |c: char| Hotkey { mods: CTRL_ALT, vk: c as u32 };
        let mut list = Vec::new();
        assert_eq!(assign(&mut list, k('A'), item(r"C:\a")), None);
        assert_eq!(assign(&mut list, k('B'), item(r"C:\b")), None);
        // a new combination for an item replaces its old one
        assert_eq!(assign(&mut list, k('C'), item(r"C:\a")), None);
        assert_eq!(list.len(), 2);
        assert_eq!(of(&list, r"C:\a").unwrap().hotkey, k('C'));
        assert_eq!(list[0].item.id, r"C:\a"); // in its old place
        // a combination another item has moves, and says from where
        assert_eq!(assign(&mut list, k('B'), item(r"C:\a")).map(|s| s.id), Some(r"C:\b".to_string()));
        assert_eq!(list.len(), 1);
        assert!(of(&list, r"C:\b").is_none());
        remove(&mut list, r"C:\a");
        assert!(list.is_empty());
    }

    #[test]
    fn shortcuts_go_off_and_on_with_the_focus() {
        let k = |c: char| Hotkey { mods: CTRL_ALT, vk: c as u32 };
        let list: Vec<Binding> = [('A', "a"), ('B', "b"), ('C', "c")].map(|(c, id)| Binding { hotkey: k(c), item: item(id) }).into();
        let rules = [("AfterFX.exe", "b"), ("game.exe", "a"), ("game.exe", "b"), ("game.exe", "c")].map(|(exe, id)| OffRule { exe: exe.into(), item: id.into() });
        use Reg::*;
        let all_on = [On, On, On];
        assert_eq!(focus_changes(&list, &all_on, &rules, "notepad.exe"), []);
        assert_eq!(focus_changes(&list, &all_on, &rules, "afterfx.exe"), [(1, false)]);
        assert_eq!(focus_changes(&list, &all_on, &rules, "game.exe"), [(0, false), (1, false), (2, false)]);
        // between two of the program's windows, nothing; leaving it, back on
        assert_eq!(focus_changes(&list, &[On, Off, On], &rules, "AfterFX.exe"), []);
        assert_eq!(focus_changes(&list, &[On, Off, On], &rules, "notepad.exe"), [(1, true)]);
        // from one program with rules to another
        assert_eq!(focus_changes(&list, &[Off, Off, Off], &rules, "AfterFX.exe"), [(0, true), (2, true)]);
        // another app's keys: tried again where they'd be on, left alone where off
        assert_eq!(focus_changes(&list, &[Refused, On, On], &rules, "notepad.exe"), [(0, true)]);
        assert_eq!(focus_changes(&list, &[On, Refused, On], &rules, "AfterFX.exe"), []);
        // a missing command's keys are never taken
        assert_eq!(focus_changes(&list, &[Missing, Off, On], &rules, "notepad.exe"), [(1, true)]);
        assert_eq!(focus_changes(&list, &[Missing, Off, Off], &rules, "game.exe"), []);
        // nothing registered (paused while recording): nothing to change
        assert_eq!(focus_changes(&list, &[], &rules, "game.exe"), []);
    }

    #[test]
    fn moves() {
        let moved = |from, to| {
            let mut v = vec!['a', 'b', 'c', 'd'];
            move_to(&mut v, from, to);
            v.into_iter().collect::<String>()
        };
        assert_eq!(moved(0, 2), "bcad");
        assert_eq!(moved(3, 1), "adbc");
        assert_eq!(moved(1, 1), "abcd");
        assert_eq!(moved(3, 9), "abcd"); // past the end
        assert_eq!(moved(9, 0), "abcd");
    }

    #[test]
    fn recording() {
        assert_eq!(record("control", true, false, false, false, Where::Anywhere), Recorded::Wait);
        assert_eq!(record("escape", false, false, false, false, Where::Anywhere), Recorded::Cancel);
        assert_eq!(record("backspace", false, false, false, false, Where::Anywhere), Recorded::Clear);
        assert_eq!(record("t", true, true, false, false, Where::Anywhere), Recorded::Set(Hotkey { mods: CTRL_ALT, vk: 'T' as u32 }));
        assert_eq!(record("f9", false, false, false, false, Where::Anywhere), Recorded::Set(Hotkey { mods: 0, vk: VK_F9 as u32 }));
        assert!(matches!(record("t", false, false, false, false, Where::Anywhere), Recorded::Refused(_)));
        // the search bar's own keys
        let k = |key, ctrl, shift| record(key, ctrl, false, shift, false, Where::Search);
        assert_eq!(k("enter", false, false), Recorded::Set(Hotkey { mods: 0, vk: VK_RETURN as u32 }));
        assert_eq!(k("tab", false, true), Recorded::Set(Hotkey { mods: MOD_SHIFT, vk: VK_TAB as u32 }));
        assert_eq!(k("p", true, false), Recorded::Set(Hotkey { mods: MOD_CONTROL, vk: 'P' as u32 }));
        for refused in [k("p", false, false), k("p", false, true), k("down", false, false), k("v", true, false)] {
            assert!(matches!(refused, Recorded::Refused(_)), "{refused:?}");
        }
    }
}
