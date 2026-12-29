//! The commands and what the files keep of them, together: every registry here
//! is filled as each process fills its own. (The settings alone are below them.)

use crate::base::refs::{ItemRef, Place, ACTIONS, CLIPBOARD, DICTATION, PATTERNS, SAVED, SEARCH};
use crate::bindings::{self, Binding};
use crate::core::commands::{Command, Does, How, Meta, Run};
use crate::core::registry::{missing, Registry};
use crate::programs;
use crate::settings::{is_off, read_with, to_text, Hotkey, OffRule, Settings};
use crate::spotlight::bias::Bias;
use crate::spotlight::sources;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

const CTRL_ALT: u32 = MOD_CONTROL | MOD_ALT;

fn commands() -> Registry {
    let r = Registry::default();
    crate::register_commands(&r);
    r
}

fn parse(text: &str) -> Settings {
    read_with(text, &commands())
}

fn defaults(place: Place) -> Vec<Binding> {
    commands().defaults(place)
}

fn action(id: &str) -> ItemRef {
    commands().find(&format!("action:{id}")).unwrap().item()
}

fn hotkey_of(s: &Settings, id: &str) -> Option<Hotkey> {
    s.shortcut_of(&action(id).id)
}

fn item(source: &str, id: &str, title: &str) -> ItemRef {
    ItemRef { source: source.into(), id: id.into(), title: title.into() }
}

#[test]
fn every_command_has_a_bundled_icon() {
    use gpui_kit::AssetSource as _;
    for c in commands().all().iter().filter(|c| !matches!(c.does, Does::Offered)) {
        let path = format!("icons/{}.svg", c.meta.icon);
        assert!(matches!(crate::icons::Assets.load(&path), Ok(Some(_))), "{} uses {}, not bundled", c.meta.id, c.meta.icon);
    }
}

// ------------------------------------------------------ registered later ----

/// Like one an add-on would bring, with a default key, counting its runs.
fn late(id: &str, place: Place, vk: char, runs: &Arc<AtomicUsize>) -> Command {
    let meta = Meta { id: id.into(), title: "Late one".into(), keywords: String::new(), icon: "no-such-icon".into(), default_key: Some(Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: vk as u32 }), place };
    let runs = runs.clone();
    let run = Run::Job(Arc::new(move |_| {
        runs.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }));
    let does = if place == Place::Anywhere { Does::Global { how: How::Instant, in_bar: true, run } } else { Does::Offered };
    Command { meta: Arc::new(meta), late: true, does }
}

/// One of each place, by its source.
const LATER: [(&str, &str, Place, char); 4] =
    [(ACTIONS, "action:late", Place::Anywhere, 'J'), (SEARCH, "search:late", Place::Search, 'K'), (CLIPBOARD, "clipboard:late", Place::Clipboard, 'L'), (DICTATION, "dictation:late", Place::Dictation, 'M')];

/// The tray without them, before they're registered or after they've gone,
/// changes the settings.
fn saved_without(s: &Settings) -> Settings {
    let nothing = Registry::default();
    let once = read_with(&to_text(s), &nothing);
    parse(&to_text(&once))
}

#[test]
fn a_command_registered_later_keeps_what_points_at_it() {
    let runs = Arc::new(AtomicUsize::new(0));
    let r = commands();
    let old = to_text(&parse(""));
    for (_, id, place, key) in LATER {
        r.register(late(id, place, key, &runs)).unwrap();
    }
    // Its default key comes to a file from before it...
    let mut s = read_with(&old, &r);
    for (_, id, _, key) in LATER {
        assert_eq!(s.shortcut_of(id), Some(Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: key as u32 }), "{id}");
        // ...and the user picks another.
        s.bind(Hotkey { mods: CTRL_ALT, vk: key as u32 }, r.find(id).unwrap().item()).unwrap();
    }
    s.shortcuts_off.push(OffRule { exe: "game.exe".into(), item: "action:late".into() });
    let mut bias = Bias::default();
    let global = r.find("action:late").unwrap().item();
    bias.set_pinned(global.clone(), true);
    crate::spotlight::names::add_in(&mut bias, &global, "tardy").unwrap();
    let bias = bias.again();

    // Saved by a Drawer without it, twice over, nothing is lost.
    let gone = commands();
    let kept = saved_without(&s);
    assert_eq!((&kept.bindings, &kept.search_bindings, &kept.clip_bindings, &kept.dictation_bindings), (&s.bindings, &s.search_bindings, &s.clip_bindings, &s.dictation_bindings));
    assert_eq!((&kept.shortcuts_off, &kept.shortcuts_known), (&s.shortcuts_off, &s.shortcuts_known));
    assert_eq!((bias.pin_index("action:late").is_some(), bias.nicks_of("action:late").collect::<Vec<_>>()), (true, vec!["tardy"]));
    assert!(bias.pinned.iter().chain(bias.nicks.iter().map(|n| &n.item)).all(|i| gone.is_missing(i)));
    // They're missing, and say so when pressed.
    for (source, id, place, key) in LATER {
        let pointed = item(source, id, "Late one");
        assert!(gone.is_missing(&pointed) && !r.is_missing(&pointed), "{id}");
        if place == Place::Anywhere {
            assert_eq!(gone.bound(&pointed).err(), Some(missing(&pointed)));
        } else {
            let pressed = |r: &Registry| r.pressed(&kept.window_bindings(), place, Hotkey { mods: CTRL_ALT, vk: key as u32 }).unwrap().map(|c| c.meta.id.clone());
            assert_eq!((pressed(&gone), pressed(&r)), (Err(missing(&pointed)), Ok(id.to_string())));
        }
    }
    // Back again, the same shortcut runs it.
    gone.register(late("action:late", Place::Anywhere, 'J', &runs)).unwrap();
    let back = read_with(&to_text(&kept), &gone);
    assert_eq!(back.bindings, s.bindings);
    let shortcut = back.bindings.iter().find(|b| b.item.id == "action:late").unwrap();
    let Ok(Some(command)) = gone.bound(&shortcut.item) else { panic!() };
    let none = std::ptr::null_mut();
    crate::jobs::run(command, &crate::core::commands::Ctx { hwnd: none, target: none, vk: 0 }, None);
    assert_eq!(runs.load(Ordering::Relaxed), 1);
}

#[test]
fn a_default_key_comes_once() {
    let runs = Arc::default();
    let r = commands();
    let old = to_text(&parse(""));
    for (_, id, place, key) in LATER {
        r.register(late(id, place, key, &runs)).unwrap();
    }
    let mut s = read_with(&old, &r);
    for (_, id, ..) in LATER {
        s.unbind(&r.find(id).unwrap().item());
    }
    // Removed, it stays so: with the command there, and after a while without.
    for s in [read_with(&to_text(&s), &r), read_with(&to_text(&saved_without(&s)), &r)] {
        for (_, id, ..) in LATER {
            assert_eq!(s.shortcut_of(id), None, "{id}");
        }
    }
    // An id from a Drawer that knew more, whatever it is, is still there.
    let s = parse("shortcuts_saved=1\nshortcuts_known=clipboard, plugin:x/y ,,action:z\n");
    let line = to_text(&s).lines().find_map(|l| l.strip_prefix("shortcuts_known=").map(String::from)).unwrap();
    assert!(line.starts_with("clipboard,plugin:x/y,action:z,screenshot"), "{line}");
    // Keys that something else has aren't taken, now or later.
    let taken = format!("{old}shortcut={},{}\tapps\tx\tX\n", MOD_CONTROL | MOD_SHIFT, 'J' as u32);
    let s = read_with(&taken, &r);
    assert_eq!((s.shortcut_of("action:late"), s.shortcut_of("x").is_some()), (None, true));
}

#[test]
fn built_ins_leave_the_plugins_ids() {
    let r = commands();
    assert!(r.register(late("plugin:x", Place::Anywhere, 'J', &Arc::default())).is_err());
    assert!(r.all().iter().all(|c| !c.meta.id.starts_with("plugin:")));
}

// ------------------------------------------------- what the file says ----

#[test]
fn new_install_gets_the_default_shortcuts() {
    let s = parse("");
    assert_eq!(hotkey_of(&s, "layout-swap"), Some(Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_F10 as u32 }));
    assert_eq!(hotkey_of(&s, "caps-swap"), Some(Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: VK_F11 as u32 }));
    for (id, key) in [("clean-selection", 'C'), ("ocr", 'O'), ("ocr-clean", 'P'), ("terminal", 'T'), ("7zip", 'X')] {
        assert_eq!(hotkey_of(&s, id), Some(Hotkey { mods: CTRL_ALT, vk: key as u32 }), "{id}");
    }
    assert_eq!(hotkey_of(&s, "search-bar"), Some(Hotkey { mods: MOD_ALT, vk: VK_SPACE as u32 }));
    assert_eq!(hotkey_of(&s, "settings"), None);
    let everything = bindings::everything(&programs::default_everything().to_string_lossy());
    assert_eq!(s.bindings.iter().find(|b| b.item == everything).map(|b| b.hotkey), Some(Hotkey { mods: CTRL_ALT, vk: 'F' as u32 }));
    assert_eq!(hotkey_of(&s, "clipboard"), Some(Hotkey { mods: CTRL_ALT, vk: 'V' as u32 }));
    assert_eq!(hotkey_of(&s, "screenshot"), Some(Hotkey { mods: CTRL_ALT, vk: 'S' as u32 }));
    assert_eq!(hotkey_of(&s, "dictate"), Some(Hotkey { mods: CTRL_ALT, vk: 'D' as u32 }));
    assert_eq!(s.dictation_bindings, defaults(Place::Dictation));
    assert_eq!(s.bindings.len(), 12);
    // Nobody's own programs, links or rules.
    assert_eq!(s.openers.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), ["action:terminal"]);
    assert!(s.shortcuts_off.is_empty());
}

#[test]
fn a_window_s_keys_count_without_their_marker() {
    let key = Hotkey { mods: CTRL_ALT, vk: 'K' as u32 };
    for (line, place, id) in [("search_shortcut", Place::Search, "search:pin"), ("clipboard_shortcut", Place::Clipboard, "clipboard:pin"), ("dictation_shortcut", Place::Dictation, "dictation:play")] {
        let source = place.source().unwrap();
        // What's new since comes as it does to any saved file.
        let known: Vec<_> = defaults(place).iter().map(|b| b.item.id.clone()).collect();
        let text = format!("shortcuts_saved=1\nshortcuts_known={}\n{line}={},{}\t{source}\t{id}\tX\n", known.join(","), key.mods, key.vk);
        let s = parse(&text);
        let of = |s: &Settings| match place {
            Place::Search => s.search_bindings.clone(),
            Place::Clipboard => s.clip_bindings.clone(),
            _ => s.dictation_bindings.clone(),
        };
        // By the name it has now, not the one in the file.
        let title = commands().find(id).unwrap().meta.title.clone();
        assert_eq!(of(&s), [Binding { hotkey: key, item: item(source, id, &title) }], "{line}");
        assert_eq!(of(&parse(&to_text(&s))), of(&s));
        // None that could be read: the defaults, and the line stays.
        let s = parse(&format!("shortcuts_saved=1\n{line}=junk\n"));
        assert_eq!(of(&s), defaults(place), "{line}");
        assert!(to_text(&s).contains(&format!("\n{line}=junk\n")));
    }
}

#[test]
fn bindings_round_trip() {
    let mut s = parse("");
    let app = item("apps", r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", "Calculator");
    let file = item("everything", r"C:\Users\me\Documents\Q3 = report.xlsx", "Q3 = report.xlsx");
    bindings::assign(&mut s.bindings, Hotkey { mods: CTRL_ALT, vk: 'K' as u32 }, app);
    bindings::assign(&mut s.bindings, Hotkey { mods: MOD_WIN | MOD_SHIFT, vk: VK_F5 as u32 }, file);
    bindings::remove(&mut s.bindings, "action:7zip");
    let again = parse(&to_text(&s));
    assert_eq!(again.bindings, s.bindings);
    // all removed stays removed (no defaults coming back)
    s.bindings.clear();
    assert!(parse(&to_text(&s)).bindings.is_empty());
}

#[test]
fn search_keys_are_shortcuts_too() {
    let key = |id: &str| commands().find(&format!("search:{id}")).unwrap().item();
    let ctrl = |c: char| Hotkey { mods: MOD_CONTROL, vk: c as u32 };
    let mut s = parse("shortcuts_saved=1\nshortcuts_known=clipboard,screenshot,dictate\n"); // from before they could change
    assert_eq!(s.search_bindings, defaults(Place::Search));
    assert_eq!(s.shortcut_of(&key("pin").id), Some(ctrl('P')));
    // one key takes another's, as anywhere
    assert_eq!(s.bind(ctrl('N'), key("pin")), Ok(vec![key("nickname")]));
    s.unbind(&key("reset-rank"));
    let again = parse(&to_text(&s));
    assert_eq!(again.search_bindings, s.search_bindings);
    assert_eq!((again.shortcut_of(&key("pin").id), again.shortcut_of(&key("nickname").id), again.shortcut_of(&key("reset-rank").id)), (Some(ctrl('N')), None, None));
    assert!(again.bindings.is_empty()); // the tray doesn't get them
    // one that works anywhere takes a search key's, but not the reverse
    let app = item("apps", "x", "X");
    assert_eq!(s.bind(ctrl('F'), app.clone()), Ok(vec![key("favorite-folder")]));
    assert!(s.bind(ctrl('F'), key("favorite-folder")).is_err());
    assert_eq!(s.shortcut_of("x"), Some(ctrl('F')));
    // It says all that lost it, of whichever window.
    let lost = s.bind(ctrl('P'), app).unwrap();
    assert_eq!(lost.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["clipboard:pin", "dictation:keep"]);
    assert_eq!(crate::settings::titles(&lost), "Pin (History)"); // one thing to the user
    let more = [lost, vec![key("pin"), key("nickname")]].concat();
    assert_eq!(crate::settings::titles(&more), format!("Pin (History), {} and {}", key("pin").title, key("nickname").title));
}

#[test]
fn the_history_gets_its_shortcut_once() {
    let h = Hotkey { mods: CTRL_ALT, vk: 'V' as u32 };
    // saved before there was one
    let mut s = parse("shortcuts_saved=1\n");
    assert_eq!(hotkey_of(&s, "clipboard"), Some(h));
    assert_eq!(s.clip_bindings, defaults(Place::Clipboard));
    s.unbind(&action("clipboard"));
    s.unbind(&defaults(Place::Clipboard)[0].item);
    (s.clip_history, s.clip_keep) = (false, 20);
    let s = parse(&to_text(&s));
    assert_eq!((hotkey_of(&s, "clipboard"), s.clip_bindings.len(), s.clip_history, s.clip_keep), (None, defaults(Place::Clipboard).len() - 1, false, 20));
    // not from something the user gave these keys
    let s = parse(&format!("shortcut={},{}\tapps\tx\tX\n", h.mods, h.vk));
    assert_eq!((hotkey_of(&s, "clipboard"), s.shortcut_of("x")), (None, Some(h)));
}

#[test]
fn new_keys_of_a_window_come_once() {
    let save = Hotkey { mods: MOD_CONTROL, vk: 'S' as u32 };
    let old = "shortcuts_saved=1\nclipboard_shortcuts_saved=1\nclipboard_shortcut=2,80\tclipboard\tclipboard:pin\tPin\n";
    let mut s = parse(old);
    let clean = Hotkey { mods: MOD_CONTROL, vk: 'E' as u32 };
    assert_eq!((s.clip_bindings.len(), s.shortcut_of("clipboard:save"), s.shortcut_of("clipboard:copy-cleaned")), (3, Some(save), Some(clean)));
    for new in s.clip_bindings[1..].to_vec() {
        s.unbind(&new.item);
    }
    assert_eq!(s.clip_bindings.len(), 1);
    assert_eq!(parse(&to_text(&s)).clip_bindings, s.clip_bindings); // removed for good
    // not from something else the user gave these keys
    let s = parse(&format!("{old}clipboard_shortcut=2,83\tclipboard\tclipboard:remove\tRemove\n"));
    assert_eq!(s.shortcut_of("clipboard:save"), None);
}

#[test]
fn new_actions_get_their_shortcut_once() {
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
    // not from what has the keys: anywhere, or in any of the windows
    for (key, source, item) in [("shortcut", "apps", "x"), ("search_shortcut", "search", "search:pin"), ("clipboard_shortcut", "clipboard", "clipboard:pin"), ("dictation_shortcut", "dictation", "dictation:play")] {
        let s = parse(&format!("{old}search_shortcuts_saved=1\ndictation_shortcuts_saved=1\n{key}={},{}\t{source}\t{item}\tX\n", d.mods, d.vk));
        assert_eq!((hotkey_of(&s, "dictate"), s.shortcut_of(item)), (None, Some(d)), "{key}");
        assert_eq!(hotkey_of(&s, "screenshot"), Some(shot));
    }
}

/// Terminal, Zed and the Zoom room were commands with settings of their own: they
/// stay what they were, with their keys, now in "Open with".
#[test]
fn what_opened_before_still_does() {
    let old = "terminal_folder=D:\\work\nzed_exe=\nzoom_room=https://meet.example.com\ncleanup_hebrew_to_cloud=0\nshortcuts_saved=1\n\
        shortcut=3,84\tactions\taction:terminal\tOpen in Terminal\nshortcut=3,90\tactions\taction:zed\tOpen in Zed\nshortcuts_off_saved=1\nshortcut_off=AfterFX.exe\taction:terminal\n";
    let s = parse(old);
    let list: Vec<_> = s.openers.iter().map(|o| (o.id.as_str(), o.title(), o.target(), o.folder.as_str())).collect();
    assert_eq!(list, [
        ("action:terminal", "Open in Terminal".to_string(), "wt.exe", r"D:\work"),
        ("action:zed", "Open in Zed".into(), "Zed.exe", ""),
        ("action:zoom-room", "Open my Zoom room".into(), "https://meet.example.com", ""),
    ]);
    assert!(!s.non_latin_cloud);
    let key = |vk: char| Some(Hotkey { mods: CTRL_ALT, vk: vk as u32 });
    let text = to_text(&s);
    for gone in ["terminal_folder", "zed_exe", "zoom_room", "hebrew"] {
        assert!(!text.contains(gone), "{gone}");
    }
    // By a tray that hasn't registered them yet too.
    for mut again in [parse(&text), saved_without(&s)] {
        assert_eq!((again.openers.clone(), again.non_latin_cloud, again.shortcuts_off.len()), (s.openers.clone(), false, 1));
        assert_eq!((again.shortcut_of("action:terminal"), again.shortcut_of("action:zed")), (key('T'), key('Z')));
        // Its shortcut has the name it's given.
        again.openers[1].name = "Edit".into();
        let renamed = parse(&to_text(&again));
        assert_eq!(renamed.bindings.iter().find(|b| b.item.id == "action:zed").unwrap().item.title, "Edit");
        // Removed for good, and its shortcut with it.
        for id in ["action:terminal", "action:zed", "action:zoom-room"] {
            again.remove_opener(id);
        }
        let none = parse(&to_text(&again));
        assert!(none.openers.is_empty() && none.shortcut_of("action:zed").is_none() && none.shortcuts_off.is_empty());
    }
    // One with the keys there were at first.
    assert_eq!(parse("zed_exe=D:\\zed\\Zed.exe\n").shortcut_of("action:zed"), key('Z'));
    // What can't be read stays in the file.
    let odd = "open_with_saved=1\nopen_with=action:open-1\tX\tgame\ta\tselection\t\t\n";
    assert!(parse(odd).openers.is_empty() && to_text(&parse(odd)).contains("open_with=action:open-1\tX\tgame"));
}

#[test]
fn a_feature_that_s_off_is_nowhere_and_comes_back_as_it_was() {
    use crate::optional::Feature;
    let r = commands();
    let ids = |r: &crate::core::registry::Registry| r.all().iter().map(|c| c.meta.id.clone()).collect::<Vec<_>>();
    let all = ids(&r);
    // Every command is of some feature, but the one that opens Settings.
    r.turn_off(&Feature::ALL);
    assert_eq!(ids(&r), ["action:settings"]);
    for f in Feature::ALL {
        r.turn_off(&[f]);
        assert!(f == Feature::Saved || ids(&r).len() < all.len(), "{f:?}");
    }

    let s = parse("");
    let zip = s.bindings.iter().find(|b| b.item.id == "action:7zip").unwrap();
    r.turn_off(&[Feature::Zip, Feature::Cleanup]);
    assert!(r.is_missing(&zip.item) && r.is_off("action:7zip") && r.find("action:7zip").is_none());
    assert!(r.find("action:ocr").is_some() && r.find("action:ocr-clean").is_none());
    // Its key in a window of ours does nothing, and isn't an error.
    let clean = s.clip_bindings.iter().find(|b| b.item.id == "clipboard:copy-cleaned").unwrap();
    assert!(r.pressed(&s.clip_bindings, Place::Clipboard, clean.hotkey).is_none());
    // What was never there is missing, not off.
    assert!(!r.is_off("action:gone"));

    // The file keeps its shortcuts and settings, read while it's off too.
    let mut off = s.clone();
    off.turn(Feature::Zip, false);
    off.turn(Feature::History, false);
    assert!(!off.keeps_copies() && off.clip_history);
    let mut again = crate::settings::read_with(&to_text(&off), &r);
    assert_eq!((again.features_off.len(), again.shortcut_of("action:7zip")), (2, Some(zip.hotkey)));
    again.turn(Feature::Zip, true);
    again.turn(Feature::History, true);
    assert!(again.keeps_copies() && again.features_off.is_empty());
    r.turn_off(&[]);
    assert_eq!(ids(&r), all);
}

#[test]
fn the_list_s_commands_follow_it() {
    let r = commands();
    let mut list = crate::openers::first();
    let set = |list: &[crate::openers::Opener]| crate::tray::actions::openers(&r, list);
    let n = r.all().len();
    list.push(crate::openers::Opener::program("action:open-1".into(), r"C:\x\blender.exe"));
    set(&list);
    assert_eq!(r.find("action:open-1").unwrap().meta.title, "Open in Blender");
    list.remove(0);
    list[0].name = "Model it".into();
    list.push(crate::openers::Opener { id: "action:ocr".into(), ..list[0].clone() }); // one of Drawer's own stays that
    set(&list);
    assert_eq!((r.all().len(), r.find("action:open-1").unwrap().meta.title.clone()), (n, "Model it".into()));
    assert!(r.find("action:terminal").is_none() && r.find("action:ocr").unwrap().meta.title != "Model it");
}

#[test]
fn off_rules_migrate_and_round_trip() {
    let rule = |exe: &str, item: &str| OffRule { exe: exe.into(), item: item.into() };
    // the old terminal-only list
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

/// The user's files name a source with each shortcut, pin and nickname. One that
/// no source has would lead nowhere, and one that's also the name of a window's
/// keys would be taken for those.
#[test]
fn what_the_files_name_is_a_source() {
    let all = sources::registered().open(&Settings::default());
    for name in [ACTIONS, PATTERNS, SAVED, bindings::FILES, sources::apps::NAME, sources::everything::NAME] {
        assert!(all.find(name).is_some(), "{name}");
    }
    for source in all.all() {
        let name = source.name();
        assert!(Place::of(name) == Place::Anywhere, "{name}");
        assert!(!name.is_empty() && name.trim() == name && !name.contains(char::is_control), "{name:?}"); // a field of a line
    }
    // What Drawer itself puts in them: the shortcuts there are at first, and
    // every command that can have one.
    let first = parse("").bindings;
    assert!(first.len() > 5);
    for item in first.into_iter().map(|b| b.item).chain(commands().all().iter().map(|c| c.item())) {
        assert!(Place::of(&item.source) != Place::Anywhere || all.find(&item.source).is_some(), "{} is from {}", item.id, item.source);
    }
}

/// The ranks have only ids, so whose each is has to be plain from it.
#[test]
fn an_id_is_of_one_source() {
    let r = crate::search::registry::Registry::default();
    let commands: &'static Registry = Box::leak(Box::new(commands()));
    r.register(|_| Arc::new(sources::patterns::Patterns(commands)));
    r.register(|_| Arc::new(sources::actions::Actions(commands)));
    r.register(|_| Arc::new(sources::everything::Everything::new("", commands)));
    let all = r.open(&Settings::default());
    for (id, whose) in [("action:settings", "actions"), ("pattern:youtube-video:https://youtu.be/dQw4w9WgXcQ", "patterns"), (r"C:\Windows", "everything")] {
        let owners: Vec<&str> = all.all().iter().filter(|s| s.resolve(id).is_some()).map(|s| s.name()).collect();
        assert_eq!(owners, [whose], "{id}");
    }
}
