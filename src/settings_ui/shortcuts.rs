//! Settings → Shortcuts: the ones that work anywhere (recorded here, each
//! with the programs it's off in) and the search bar's own keys.

use super::fields::button_row;
use super::rows::{chips, row, tool};
use super::{cfg, picker, reveal, update};
use crate::actions;
use crate::bindings::{self, Binding, Recorded};
use crate::icons::icon;
use crate::settings::{self, Hotkey, OffRule};
use crate::spotlight::bias::Saved;
use crate::tell_tray;
use gpui_kit::component::{
    button::Button,
    h_flex,
    kbd::Kbd,
    notification::Notification,
    setting::{SettingField, SettingGroup, SettingItem, SettingPage},
    v_flex, ActiveTheme as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;

// --------------------------------------------------------- recording ----

/// The shortcut box that records, if one does. One focus handle serves
/// them all: recording is this handle having the focus.
struct Recorder {
    /// May be an item without a shortcut yet, so not in drawer.ini: its row
    /// shows for as long as it records.
    item: Option<Saved>,
    focus: FocusHandle,
    /// Whether this frame drew the recording box.
    drawn: Rc<Cell<bool>>,
}

impl Global for Recorder {}

pub fn init(cx: &mut App) {
    let focus = cx.focus_handle();
    cx.set_global(Recorder { item: None, focus, drawn: Rc::default() });
}

/// Records a shortcut for `item`. The tray's shortcuts pause meanwhile, so
/// the keys reach us; `stop` (or the window closing) resumes them.
fn record(item: Saved, window: &mut Window, cx: &mut App) {
    let r = cx.global_mut::<Recorder>();
    let focus = r.focus.clone();
    if r.item.replace(item).is_none() {
        tell_tray(crate::WM_PAUSE_HOTKEYS, 1);
    }
    window.focus(&focus, cx);
    window.refresh();
}

pub fn stop(window: &mut Window, cx: &mut App) {
    let r = cx.global_mut::<Recorder>();
    if r.item.take().is_none() {
        return;
    }
    let focus = r.focus.clone();
    tell_tray(crate::WM_PAUSE_HOTKEYS, 0);
    if focus.is_focused(window) {
        window.blur(cx);
    }
    window.refresh();
}

/// The window is gone, maybe mid-recording.
pub fn window_closed(cx: &mut App) {
    if cx.global_mut::<Recorder>().item.take().is_some() {
        tell_tray(crate::WM_PAUSE_HOTKEYS, 0);
    }
}

pub fn frame_starts(cx: &App) {
    cx.global::<Recorder>().drawn.set(false);
}

/// Ends recording when its box went away (another page, a search that hides
/// it, scrolled off) or lost the focus. Draws nothing; must come after the
/// rows, so it knows whether they drew the box.
pub fn watch_recording() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, cx| {
            let r = cx.global::<Recorder>();
            if r.item.is_some() && !(r.drawn.get() && r.focus.is_focused(window)) {
                window.defer(cx, stop);
            }
        },
    )
    .absolute()
    .size_0()
}

/// Binds `h` to `item` (the item's old shortcut goes; another item that had
/// `h` loses it, and we say so). False if another app holds `h`.
fn set_shortcut(item: &Saved, h: Hotkey, window: &mut Window, cx: &mut App) -> bool {
    if let Err(e) = bindings::check_free(h) {
        window.push_notification(Notification::error(e), cx);
        return false;
    }
    let mut taken = None;
    update(cx, |s| {
        taken = bindings::assign(&mut s.bindings, h, item.clone());
        if let Some(old) = &taken {
            drop_rules(&mut s.shortcuts_off, &old.id);
        }
    });
    if let Some(old) = taken {
        let msg = format!("{} was the shortcut for {}; now it's for {}.", settings::describe(h), old.title, item.title);
        window.push_notification(Notification::warning(msg), cx);
    }
    true
}

/// The shortcut goes, and with it the programs it was off in.
fn remove_shortcut(id: &str, cx: &mut App) {
    update(cx, |s| {
        bindings::remove(&mut s.bindings, id);
        drop_rules(&mut s.shortcuts_off, id);
    });
}

fn on_record_key(item: &Saved, ev: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    let ks = &ev.keystroke;
    let m = &ks.modifiers;
    cx.stop_propagation();
    match bindings::record(&ks.key, m.control, m.alt, m.shift, m.platform) {
        Recorded::Wait => {}
        Recorded::Cancel => stop(window, cx),
        Recorded::Refused(why) => window.push_notification(Notification::warning(why), cx),
        Recorded::Clear => {
            remove_shortcut(&item.id, cx);
            stop(window, cx);
        }
        Recorded::Set(h) => {
            // Taken by another app: keep recording, for another combination.
            if set_shortcut(item, h, window, cx) {
                stop(window, cx);
            }
        }
    }
}

// ------------------------------------------ programs it's off in ----

/// The programs this item's shortcut is off in.
fn off_in(rules: &[OffRule], id: &str) -> Vec<String> {
    rules.iter().filter(|r| r.item.as_deref() == Some(id)).map(|r| r.exe.clone()).collect()
}

fn add_rule(rules: &mut Vec<OffRule>, id: &str, exe: &str) {
    if !off_in(rules, id).iter().any(|e| e.eq_ignore_ascii_case(exe)) {
        rules.push(OffRule { exe: exe.into(), item: Some(id.into()) });
    }
}

fn remove_rule(rules: &mut Vec<OffRule>, id: &str, exe: &str) {
    rules.retain(|r| !(r.item.as_deref() == Some(id) && r.exe.eq_ignore_ascii_case(exe)));
}

fn drop_rules(rules: &mut Vec<OffRule>, id: &str) {
    rules.retain(|r| r.item.as_deref() != Some(id));
}

// ---------------------------------------------------------- anywhere ----

fn row_id(item_id: &str) -> SharedString {
    format!("shortcut-{item_id}").into()
}

/// An item's shortcut box. Click, then press the keys. Backspace / Delete
/// removes the shortcut, Esc cancels.
fn hotkey_box(item: &Saved, current: Option<Hotkey>, cx: &App) -> impl IntoElement {
    let r = cx.global::<Recorder>();
    let recording = r.item.as_ref().is_some_and(|i| i.id == item.id);
    if recording {
        r.drawn.set(true);
    }
    let focus = r.focus.clone();
    let theme = cx.theme();
    let label = if recording { "Press a shortcut…".to_string() } else { current.map_or("None".to_string(), settings::describe) };
    let item = item.clone();
    div()
        .id("hotkey")
        .w_48()
        .h_8()
        .px_3()
        .flex()
        .flex_shrink_0()
        .items_center()
        .rounded(theme.radius)
        .border_1()
        .border_color(if recording { theme.ring } else { theme.input })
        .bg(theme.background)
        .text_sm()
        .when(recording || current.is_none(), |d| d.text_color(theme.muted_foreground))
        .cursor_pointer()
        .child(label)
        .map(|d| {
            if recording {
                d.track_focus(&focus).on_key_down(move |ev: &KeyDownEvent, window, cx| on_record_key(&item, ev, window, cx)).on_mouse_down_out(|_, window, cx| stop(window, cx))
            } else {
                d.on_click(move |_, window, cx| record(item.clone(), window, cx))
            }
        })
}

/// `at`: the shortcut's place in the list; None while the item has none.
fn hotkey_row(item: Saved, at: Option<usize>) -> SettingItem {
    let mut keywords = vec![item.title.clone(), "Anywhere".into()];
    if let Some(a) = actions::by_item_id(&item.id) {
        keywords.extend([a.subtitle.to_string(), a.keywords.to_string()]);
    }
    let id = row_id(&item.id);
    SettingItem::render(move |_, _, cx| {
        let s = cfg(cx);
        let current = bindings::of(&s.bindings, &item.id).map(|b| b.hotkey);
        let off = if current.is_some() { off_in(&s.shortcuts_off, &item.id) } else { Vec::new() };
        let (chip_id, add_id, rm_id) = (item.id.clone(), item.id.clone(), item.id.clone());
        let title = v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(div().text_sm().truncate().child(item.title.clone()))
            .children(chips(off, "Enable in this program", move |exe, cx| update(cx, |s| remove_rule(&mut s.shortcuts_off, &chip_id, exe)), cx));
        let disable = tool("off-add", "ban", "Disable while a program is focused").on_click(move |_, window, cx| {
            let id = add_id.clone();
            picker::pick_program(window, cx, move |exe, _, cx| update(cx, |s| add_rule(&mut s.shortcuts_off, &id, &exe)));
        });
        let remove = tool("hotkey-rm", "x", "Remove the shortcut").on_click(move |_, _, cx| remove_shortcut(&rm_id, cx));
        // Without a shortcut the buttons keep their space, so the boxes line up.
        let button = |b: Button| div().flex_shrink_0().when(current.is_none(), |d| d.invisible()).child(b);
        let content = h_flex().flex_1().min_w_0().gap_1().items_center().child(title).child(button(disable)).child(hotkey_box(&item, current, cx)).child(button(remove));
        row("shortcuts", at, &item.title, |from, to, _, cx| update(cx, |s| bindings::move_to(&mut s.bindings, from, to)), content, cx)
    })
    .id(id)
    .keywords(keywords)
}

/// What the list shows, with the place of those that have a shortcut: these
/// in their order, then an item being recorded for the first time (it stays
/// there once bound), then the actions without one.
fn anywhere(bound: &[Binding], recording: Option<&Saved>) -> Vec<(Saved, Option<usize>)> {
    let mut rows: Vec<(Saved, Option<usize>)> = Vec::new();
    let recording = recording.filter(|i| i.source != actions::SOURCE).cloned();
    let all = bound.iter().enumerate().map(|(i, b)| (b.item.clone(), Some(i)));
    for (item, at) in all.chain(recording.map(|i| (i, None))).chain(actions::ALL.iter().map(|a| (actions::saved(a), None))) {
        if !rows.iter().any(|(i, _)| i.id == item.id) {
            rows.push((item, at));
        }
    }
    rows
}

fn anywhere_group(cx: &App) -> SettingGroup {
    let rows = anywhere(&cfg(cx).bindings, cx.global::<Recorder>().item.as_ref()).into_iter().map(|(item, at)| hotkey_row(item, at));
    let add = SettingItem::render(|_, _, _| {
        button_row(Button::new("shortcut-add").outline().icon(icon("plus")).label("Add shortcut").on_click(|_, window, cx| {
            picker::pick_item(|_| true, window, cx, |item, window, cx| {
                let id = row_id(&item.id);
                record(item, window, cx);
                reveal(id, cx);
            });
        }))
    });
    SettingGroup::new().title("Anywhere").items(rows).item(add.id("add-shortcut").keywords(["Add shortcut", "Anywhere"]))
}

// --------------------------------------------------------- in search ----

/// The search bar's fixed keys (`on_key` in spotlight/bar.rs).
const IN_SEARCH: [(&str, &str); 10] = [
    ("Open", "Enter"),
    ("Show in folder", "Ctrl+Enter"),
    ("Open as administrator", "Ctrl+Shift+Enter"),
    ("Show details", "Tab"),
    ("Pin", "Ctrl+P"),
    ("Nickname", "Ctrl+N"),
    ("Shortcut", "Ctrl+K"),
    ("Push down", "Ctrl+B"),
    ("Favorite folder", "Ctrl+F"),
    ("Reset rank", "Ctrl+R"),
];

fn in_search_group() -> SettingGroup {
    let rows = IN_SEARCH.map(|(what, keys)| SettingItem::new(what, SettingField::render(move |_, _, _| Kbd::label(keys))).keywords([keys, "In search"]));
    SettingGroup::new().title("In search").items(rows)
}

pub fn page(cx: &App) -> SettingPage {
    SettingPage::new("Shortcuts").icon(icon("keyboard")).groups([anywhere_group(cx), in_search_group()])
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{add_rule, anywhere, drop_rules, off_in, remove_rule};
    use crate::actions;
    use crate::bindings::Binding;
    use crate::settings::Hotkey;
    use crate::spotlight::bias::Saved;

    fn app(id: &str) -> Saved {
        Saved { source: "apps".into(), id: id.into(), title: id.to_uppercase() }
    }

    fn bound(item: Saved) -> Binding {
        Binding { hotkey: Hotkey { mods: 3, vk: 65 }, item }
    }

    #[test]
    fn bound_ones_come_first_in_their_order() {
        let n = actions::ALL.len();
        let action = actions::saved(&actions::ALL[3]);
        let list = [bound(app("x")), bound(action.clone())];
        let rows = anywhere(&list, None);
        assert_eq!(rows.len(), n + 1);
        assert_eq!(rows[..2], [(app("x"), Some(0)), (action.clone(), Some(1))]);
        assert!(rows[2..].iter().all(|(_, at)| at.is_none()));
        // an item picked to record shows before it's bound, where it will stay
        assert_eq!(anywhere(&list, Some(&app("y")))[2], (app("y"), None));
        // one that's listed already doesn't show twice or move
        assert_eq!(anywhere(&list, Some(&app("x"))), rows);
        assert_eq!(anywhere(&list, Some(&actions::saved(&actions::ALL[5]))), rows);
    }

    #[test]
    fn rules_are_per_shortcut() {
        let mut r = Vec::new();
        add_rule(&mut r, "x", "a.exe");
        add_rule(&mut r, "x", "A.EXE");
        add_rule(&mut r, "x", "b.exe");
        add_rule(&mut r, "y", "a.exe");
        assert_eq!(off_in(&r, "x"), ["a.exe", "b.exe"]);
        assert!(r.iter().all(|r| r.item.is_some()));
        remove_rule(&mut r, "x", "a.exe");
        assert_eq!(off_in(&r, "x"), ["b.exe"]);
        drop_rules(&mut r, "x");
        assert_eq!(off_in(&r, "x"), [""; 0]);
        assert_eq!(off_in(&r, "y"), ["a.exe"]);
    }
}
