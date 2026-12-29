//! Settings → Shortcuts: the ones that work anywhere (each with the programs
//! it's off in) and those of our own windows, all recorded the same way. Every
//! command that's registered is listed, and so is a shortcut to one that isn't.

use super::fields::button_row;
use super::rows::{chips, tool};
use super::{cfg, picker, reveal, texts, update};
use crate::base::messages::{self, to_tray, ToTray};
use crate::bindings::{self, Binding, Recorded};
use crate::core::commands::{Command, Does};
use crate::core::refs::{ItemRef, Place};
use crate::core::registry::{self, Registry};
use crate::features::saved::{pointed_at, says_gone};
use crate::icons::icon;
use crate::saved_texts::Now;
use crate::settings::{self, Hotkey, OffRule, Settings};
use crate::spotlight::find_titled;
use crate::ui::history::commands::{conflicts, twin, TWINS};
use gpui_kit::component::{
    button::Button,
    h_flex,
    notification::Notification,
    setting::{SettingGroup, SettingItem, SettingPage},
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
    item: Option<ItemRef>,
    focus: FocusHandle,
    /// Whether this frame drew the recording box.
    drawn: Rc<Cell<bool>>,
}

impl Global for Recorder {}

pub fn init(id: WindowId, cx: &mut App) -> Subscription {
    let focus = cx.focus_handle();
    cx.set_global(Recorder { item: None, focus, drawn: Rc::default() });
    // Before the key bindings of gpui-kit's widgets, which would take Tab.
    cx.intercept_keystrokes(move |ev, window, cx| {
        if window.window_handle().window_id() != id {
            return;
        }
        let r = cx.global::<Recorder>();
        if let Some(item) = r.item.clone().filter(|_| r.focus.is_focused(window)) {
            on_record_key(&item, &ev.keystroke, window, cx);
        }
    })
}

/// Records a shortcut for `item`. The tray's shortcuts pause meanwhile, so
/// the keys reach us; `stop` (or the window closing) resumes them.
fn record(item: ItemRef, window: &mut Window, cx: &mut App) {
    let r = cx.global_mut::<Recorder>();
    let focus = r.focus.clone();
    if r.item.replace(item).is_none() {
        messages::mark_recording(find_titled(super::TITLE), true);
        to_tray(&ToTray::PauseHotkeys(Some(messages::Recorder::Settings)));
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
    messages::mark_recording(find_titled(super::TITLE), false);
    if let Some(warning) = to_tray(&ToTray::PauseHotkeys(None)).or_warn(messages::STILL_PAUSED) {
        window.push_notification(Notification::warning(warning), cx);
    }
    if focus.is_focused(window) {
        window.blur(cx);
    }
    window.refresh();
}

/// The window is gone, maybe mid-recording. If the tray doesn't take this, it
/// sees by itself that the window is gone.
pub fn window_closed(cx: &mut App) {
    if cx.remove_global::<Recorder>().item.is_some() {
        to_tray(&ToTray::PauseHotkeys(None));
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

/// What a row of the list is for: the item, and what does the same on the
/// History's other kind of entry as long as both have the same shortcut, or
/// none. The user sees one command then, and changes one.
fn items_of(commands: &Registry, s: &Settings, item: &ItemRef) -> Vec<ItemRef> {
    let other = twin(&item.id).and_then(|id| commands.find(id)).filter(|_| commands.find(&item.id).is_some());
    let other = other.map(|c| c.item()).filter(|i| s.shortcut_of(&i.id) == s.shortcut_of(&item.id));
    [item.clone()].into_iter().chain(other).collect()
}

/// Gives them all the shortcut. Returns what lost it.
fn bind(s: &mut Settings, h: Hotkey, items: Vec<ItemRef>) -> Result<Vec<ItemRef>, String> {
    let mut taken = Vec::new();
    for item in items {
        taken.extend(s.bind(h, item)?);
    }
    Ok(taken)
}

/// Binds `h` to `item` (the item's old shortcut goes; another item that had
/// `h` loses it, and we say so). False if another app holds `h`.
fn set_shortcut(item: &ItemRef, h: Hotkey, window: &mut Window, cx: &mut App) -> bool {
    if let Err(e) = bindings::check_free(h) {
        window.push_notification(Notification::error(crate::base::redact::text(&e)), cx);
        return false;
    }
    let items = items_of(registry::shared(), cfg(cx), item);
    let (title, handle) = (settings::titles(std::slice::from_ref(item)), window.window_handle());
    super::commit(cx, move |s| bind(s, h, items.clone()), move |taken, cx| {
        if !taken.is_empty() {
            let msg = format!("{} was the shortcut for {}; now it's for {title}.", settings::describe(h), settings::titles(&taken));
            let _ = handle.update(cx, |_, window, cx| window.push_notification(Notification::warning(crate::base::redact::text(&msg)), cx));
        }
    })
}

/// The shortcut goes, and with it the programs it was off in (on saving).
fn remove_shortcut(item: &ItemRef, cx: &mut App) {
    let items = items_of(registry::shared(), cfg(cx), item);
    update(cx, move |s| items.iter().for_each(|i| s.unbind(i)));
}

fn on_record_key(item: &ItemRef, ks: &Keystroke, window: &mut Window, cx: &mut App) {
    let m = &ks.modifiers;
    cx.stop_propagation();
    match bindings::record(&ks.key, m.control, m.alt, m.shift, m.platform, Place::of(&item.source)) {
        Recorded::Wait => {}
        Recorded::Cancel => stop(window, cx),
        Recorded::Refused(why) => window.push_notification(Notification::warning(crate::base::redact::text(why)), cx),
        Recorded::Clear => {
            remove_shortcut(item, cx);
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
    rules.iter().filter(|r| r.item == id).map(|r| r.exe.clone()).collect()
}

fn add_rule(rules: &mut Vec<OffRule>, id: &str, exe: &str) {
    if !off_in(rules, id).iter().any(|e| e.eq_ignore_ascii_case(exe)) {
        rules.push(OffRule { exe: exe.into(), item: id.into() });
    }
}

fn remove_rule(rules: &mut Vec<OffRule>, id: &str, exe: &str) {
    rules.retain(|r| !(r.item == id && r.exe.eq_ignore_ascii_case(exe)));
}

// -------------------------------------------------------------- rows ----

fn row_id(item_id: &str) -> SharedString {
    format!("shortcut-{item_id}").into()
}

/// An item's shortcut box. Click, then press the keys. Backspace / Delete
/// removes the shortcut, Esc cancels.
fn hotkey_box(item: &ItemRef, current: Option<Hotkey>, cx: &App) -> impl IntoElement {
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
                d.track_focus(&focus).on_mouse_down_out(|_, window, cx| stop(window, cx))
            } else {
                d.on_click(move |_, window, cx| record(item.clone(), window, cx))
            }
        })
}

/// Says why a row has no shortcut box, or what's wrong with its shortcut.
const MISSING: &str = "Not found. The shortcut will work again if it comes back.";
const BY_TEXT: &str = "Appears when you paste a matching link";

/// What the keys of one of the History's commands do on its other kind of
/// entry, if the user gave them something else there. Neither loses them.
fn clash(commands: &Registry, s: &Settings, item: &ItemRef) -> Option<String> {
    let place = Place::of(&item.source);
    conflicts(commands, &s.clip_bindings, &s.dictation_bindings).into_iter().find_map(|(copy, dictation)| {
        let (own, other, on) = match place {
            Place::Clipboard => (copy, dictation, "dictations"),
            Place::Dictation => (dictation, copy, "copied items"),
            Place::Anywhere | Place::Search => return None,
        };
        let does = commands.find(&other.item.id).map_or(other.item.title, |c| c.meta.title.clone());
        (own.item.id == item.id).then(|| format!("{} does something else on {on}: \"{does}\".", settings::describe(own.hotkey)))
    })
}

/// A row of the list.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    item: ItemRef,
    /// More that the search in Settings finds it by.
    keywords: Vec<String>,
    /// It's a command that isn't there, or a saved item that was removed.
    missing: bool,
    /// False for a command that needs a text: a shortcut has none to give it.
    takes_key: bool,
    /// The kind of entry it's for, if the same on the other kind has other keys.
    only_on: Option<&'static str>,
}

impl Row {
    fn of(commands: &Registry, item: ItemRef) -> Row {
        let missing = commands.is_missing(&item);
        match commands.find(&item.id) {
            Some(c) => Row { item: ItemRef { title: c.meta.title.clone(), ..item }, ..Row::command(&c) },
            None => Row { item, keywords: Vec::new(), missing, takes_key: true, only_on: None },
        }
    }

    /// A saved item's row by what it is now, as far as that's known (`now`).
    fn with_saved(self, now: Option<&Now>) -> Row {
        let (item, gone) = pointed_at(self.item, now);
        Row { item, missing: self.missing || gone, ..self }
    }

    /// By its title now: the file has the one from when it was bound.
    fn command(c: &Command) -> Row {
        let keywords = [&c.meta.subtitle, &c.meta.keywords].into_iter().filter(|k| !k.is_empty()).cloned().collect();
        Row { item: c.item(), keywords, missing: false, takes_key: !matches!(c.does, Does::Text { .. }), only_on: None }
    }

    fn title(&self) -> String {
        self.only_on.map_or(self.item.title.clone(), |kind| format!("{} — {kind}", self.item.title))
    }
}

fn hotkey_row(row: Row) -> SettingItem {
    let title = row.title();
    let Row { item, keywords: more, missing, takes_key, .. } = row;
    let place = Place::of(&item.source);
    let mut keywords = vec![title.clone(), place_name(place).into()];
    keywords.extend(more);
    if missing {
        keywords.push("Missing".into());
    }
    let id = row_id(&item.id);
    SettingItem::render(move |_, _, cx| {
        let s = cfg(cx);
        let current = s.shortcut_of(&item.id);
        let off = if current.is_some() { off_in(&s.shortcuts_off, &item.id) } else { Vec::new() };
        let (chip_id, add_id, gone) = (item.id.clone(), item.id.clone(), item.clone());
        let title = v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(div().text_sm().truncate().child(title.clone()))
            .when(missing, |d| d.child(div().text_xs().text_color(cx.theme().muted_foreground).child(says_gone(&item).unwrap_or(MISSING))))
            .children(clash(registry::shared(), s, &item).map(|why| div().text_xs().text_color(cx.theme().warning).child(why)))
            .children(chips(off, "Enable in this program", move |exe, _, cx| {
                let (id, exe) = (chip_id.clone(), exe.to_string());
                update(cx, move |s| remove_rule(&mut s.shortcuts_off, &id, &exe));
            }, cx));
        let disable = tool("off-add", "ban", "Disable while a program is focused").on_click(move |_, window, cx| {
            let id = add_id.clone();
            picker::pick_program(window, cx, move |exe, _, cx| {
                let id = id.clone();
                update(cx, move |s| add_rule(&mut s.shortcuts_off, &id, &exe));
            });
        });
        let remove = tool("hotkey-rm", "x", "Remove the shortcut").on_click(move |_, _, cx| remove_shortcut(&gone, cx));
        if !takes_key {
            return h_flex().w_full().gap_1().items_center().child(title).child(div().text_sm().text_color(cx.theme().muted_foreground).child(BY_TEXT)).into_any_element();
        }
        // Without a shortcut the buttons keep their space, so the boxes line up.
        let button = |b: Button| div().flex_shrink_0().when(current.is_none(), |d| d.invisible()).child(b);
        h_flex()
            .w_full()
            .gap_1()
            .items_center()
            .child(title)
            // In our own windows no other program is focused.
            .when(place == Place::Anywhere, |d| d.child(button(disable)))
            .child(hotkey_box(&item, current, cx))
            .child(button(remove))
            .into_any_element()
    })
    .id(id)
    .keywords(keywords)
}

fn place_name(place: Place) -> &'static str {
    match place {
        Place::Anywhere => "Anywhere",
        Place::Search => "In search",
        Place::Clipboard | Place::Dictation => "In History",
    }
}

/// What the list shows: what has a shortcut, then an item being recorded
/// for the first time (it stays there once bound), then the commands without
/// one.
fn anywhere(commands: &Registry, bound: &[Binding], recording: Option<&ItemRef>) -> Vec<Row> {
    let recording = recording.filter(|i| Place::of(&i.source) == Place::Anywhere && commands.find(&i.id).is_none_or(|c| matches!(c.does, Does::Text { .. })));
    let mut rows: Vec<Row> = Vec::new();
    for item in bound.iter().map(|b| &b.item).chain(recording) {
        if !rows.iter().any(|r| r.item.id == item.id) {
            // With a text, one for texts can have a shortcut.
            rows.push(Row { takes_key: true, ..Row::of(commands, item.clone()) });
        }
    }
    add_commands(&mut rows, commands, Place::Anywhere);
    rows
}

/// The commands of one of our windows, then the shortcuts there to missing ones.
fn in_window(commands: &Registry, bound: &[Binding], place: Place, recording: Option<&ItemRef>) -> Vec<Row> {
    let mut rows = Vec::new();
    add_commands(&mut rows, commands, place);
    let recording = recording.filter(|i| Place::of(&i.source) == place);
    for item in bound.iter().map(|b| &b.item).chain(recording) {
        if !rows.iter().any(|r| r.item.id == item.id) {
            rows.push(Row::of(commands, item.clone()));
        }
    }
    rows
}

/// The commands of the History, and the shortcuts there to missing ones. What
/// does the same on a copy and on a dictation is there once, for both, unless
/// the user gave them different keys.
fn in_history(commands: &Registry, s: &Settings, recording: Option<&ItemRef>) -> Vec<Row> {
    let on = |place, bound, kind: &'static str| in_window(commands, bound, place, recording).into_iter().map(move |mut r| {
        r.keywords.push(kind.into());
        r
    });
    let mut rows: Vec<Row> = on(Place::Clipboard, &s.clip_bindings, "clipboard").chain(on(Place::Dictation, &s.dictation_bindings, "dictation")).collect();
    for (copy, said) in TWINS {
        let [Some(a), Some(b)] = [copy, said].map(|id| rows.iter().position(|r| r.item.id == id)) else { continue };
        if items_of(commands, s, &rows[a].item).len() > 1 {
            let other = rows.remove(b);
            rows[a].keywords.push(other.item.title);
            rows[a].keywords.extend(other.keywords);
        } else {
            (rows[a].only_on, rows[b].only_on) = (Some("copied items"), Some("dictations"));
        }
    }
    rows
}

/// Those of a place that aren't among `rows` yet.
fn add_commands(rows: &mut Vec<Row>, commands: &Registry, place: Place) {
    for c in commands.of(place) {
        if !rows.iter().any(|r| r.item.id == c.meta.id) {
            rows.push(Row::command(&c));
        }
    }
}

fn anywhere_group(cx: &App) -> SettingGroup {
    let rows = anywhere(registry::shared(), &cfg(cx).bindings, cx.global::<Recorder>().item.as_ref()).into_iter().map(|r| hotkey_row(r.with_saved(texts::known(cx))));
    let add = SettingItem::render(|_, _, _| {
        button_row(Button::new("shortcut-add").outline().icon(icon("plus")).label("Add shortcut").on_click(|_, window, cx| {
            picker::pick_item(|_| true, window, cx, |item, window, cx| {
                let id = row_id(&item.id);
                record(item, window, cx);
                reveal(id, cx);
            });
        }))
    });
    SettingGroup::new().title(place_name(Place::Anywhere)).items(rows).item(add.id("add-shortcut").keywords(["Add shortcut", place_name(Place::Anywhere)]))
}

pub fn page(cx: &App) -> SettingPage {
    let (commands, s, recording) = (registry::shared(), cfg(cx), cx.global::<Recorder>().item.as_ref());
    let group = |place, rows: Vec<Row>| SettingGroup::new().title(place_name(place)).items(rows.into_iter().map(hotkey_row));
    let search = in_window(commands, &s.search_bindings, Place::Search, recording);
    let windows = [group(Place::Search, search), group(Place::Clipboard, in_history(commands, s, recording))];
    SettingPage::new("Shortcuts").icon(icon("keyboard")).group(anywhere_group(cx)).groups(windows)
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{add_rule, anywhere, bind, clash, in_history, in_window, items_of, off_in, remove_rule, Row};
    use crate::bindings::Binding;
    use crate::core::commands::Meta;
    use crate::core::refs::{ItemRef, Place};
    use crate::core::registry::Registry;
    use crate::settings::{read_with, titles, Hotkey};
    use crate::ui::history::commands::TWINS;
    use std::sync::Arc;

    fn commands() -> Registry {
        let r = Registry::default();
        crate::register_commands(&r);
        r
    }

    fn item(source: &str, id: &str) -> ItemRef {
        ItemRef { source: source.into(), id: id.into(), title: id.to_uppercase() }
    }

    fn app(id: &str) -> ItemRef {
        item("apps", id)
    }

    fn bound(item: ItemRef) -> Binding {
        Binding { hotkey: Hotkey { mods: 3, vk: 65 }, item }
    }

    fn ids(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.item.id.as_str()).collect()
    }

    #[test]
    fn bound_ones_come_first_in_their_order() {
        let r = commands();
        let n = r.of(Place::Anywhere).len();
        let ocr = r.find("action:ocr").unwrap().item();
        let list = [bound(app("x")), bound(ItemRef { title: "Its old title".into(), ..ocr.clone() })];
        let rows = anywhere(&r, &list, None);
        assert_eq!(rows.len(), n + 1);
        assert_eq!((&rows[0].item, &rows[1].item), (&app("x"), &ocr)); // by its title now
        // an item picked to record shows before it's bound, where it will stay
        assert_eq!(anywhere(&r, &list, Some(&app("y")))[2].item, app("y"));
        // one that's listed already doesn't show twice or move
        assert_eq!(anywhere(&r, &list, Some(&app("x"))), rows);
        assert_eq!(anywhere(&r, &list, Some(&r.find("action:zed").unwrap().item())), rows);
        // nor does one of the other list
        assert_eq!(anywhere(&r, &list, Some(&r.find("search:pin").unwrap().item())), rows);
    }

    #[test]
    fn every_command_is_listed_as_soon_as_it_is_registered() {
        let r = commands();
        let all = |r: &Registry| {
            let mut rows = anywhere(r, &[], None);
            rows.extend(in_window(r, &[], Place::Search, None));
            rows.extend(in_history(r, &read_with("", r), None));
            rows
        };
        let before = all(&r).len();
        assert_eq!(before, r.all().len() - TWINS.len()); // each pair is one
        for (like, id) in [("action:zed", "action:late"), ("clipboard:copy", "clipboard:late")] {
            let mut c = r.find(like).unwrap();
            c.meta = Arc::new(Meta { id: id.into(), title: "Late one".into(), keywords: "tardy".into(), ..(*c.meta).clone() });
            r.register(c).unwrap();
        }
        let rows = all(&r);
        assert_eq!(rows.len(), before + 2);
        for id in ["action:late", "clipboard:late"] {
            let row = rows.iter().find(|r| r.item.id == id).unwrap();
            assert!(!row.missing && row.takes_key && row.item.title == "Late one" && row.keywords.contains(&"tardy".to_string()));
        }
        // One for texts has no box; with a text, it's an item like any other.
        let video = "pattern:youtube-video";
        assert!(rows.iter().filter(|r| !r.takes_key).map(|r| r.item.id.as_str()).eq([video, "pattern:download-audio"]));
        let link = item("patterns", "pattern:youtube-video:https://www.youtube.com/watch?v=jNQXAC9IVRw");
        for rows in [anywhere(&r, &[bound(link.clone())], None), anywhere(&r, &[], Some(&link))] {
            assert!(rows[0].item.id == link.id && rows[0].takes_key && !rows[0].missing);
        }
    }

    /// What's the same on a copy and a dictation is one row, and changing it
    /// changes both; until the user has given them different keys.
    #[test]
    fn the_history_has_one_row_for_what_both_kinds_have() {
        let r = commands();
        let key = |c: char| Hotkey { mods: 2, vk: c as u32 };
        let item = |id: &str| r.find(id).unwrap().item();
        let titles_in = |s: &crate::settings::Settings| in_history(&r, s, None).iter().map(Row::title).filter(|t| t.starts_with("Pin")).collect::<Vec<_>>();
        let keeps = |s: &crate::settings::Settings| ["clipboard:pin", "dictation:keep"].map(|id| s.shortcut_of(id));
        let mut s = read_with("", &r);
        assert_eq!(titles_in(&s), ["Pin"]);
        let row = in_history(&r, &s, None).into_iter().find(|r| r.title() == "Pin").unwrap();
        for word in ["clipboard", "dictation"] {
            assert!(row.keywords.iter().any(|k| k == word), "{word}");
        }

        // Both get the key, and what had it on either loses it, named once.
        s.bind(key('G'), item("clipboard:save")).unwrap();
        s.bind(key('G'), item("dictation:again")).unwrap();
        let both = items_of(&r, &s, &row.item);
        let taken = bind(&mut s, key('G'), both).unwrap();
        assert_eq!((keeps(&s), titles(&taken)), ([Some(key('G')); 2], "Add to saved items and Transcribe again".into()));
        let both = items_of(&r, &s, &item("clipboard:remove"));
        assert_eq!(titles(&bind(&mut s, key('G'), both).unwrap()), "Pin (History)");
        assert_eq!((keeps(&s), titles_in(&s)), ([None; 2], vec!["Pin".to_string()]));
        // Without keys it's still one, and gets them on both.
        let both = items_of(&r, &s, &row.item);
        bind(&mut s, key('P'), both).unwrap();
        items_of(&r, &s, &row.item).iter().for_each(|i| s.unbind(i));
        assert_eq!(keeps(&s), [None; 2]);

        // Different ones, as in an old file: each is changed by itself.
        s.bind(key('Q'), item("dictation:keep")).unwrap();
        assert_eq!(titles_in(&s), ["Pin — copied items", "Pin — dictations"]);
        let one = items_of(&r, &s, &row.item);
        bind(&mut s, key('U'), one).unwrap();
        assert_eq!(keeps(&s), [Some(key('U')), Some(key('Q'))]);
        // A key that works anywhere changes neither.
        s.bind(key('J'), app("x")).unwrap();
        let both = items_of(&r, &s, &item("clipboard:copy"));
        assert!(both.len() == 2 && bind(&mut s, key('J'), both).is_err());
    }

    #[test]
    fn a_missing_one_is_listed_and_says_so() {
        let r = commands();
        let gone = item("actions", "action:gone");
        let rows = anywhere(&r, &[bound(gone.clone()), bound(app("x"))], None);
        assert_eq!((&rows[0].item, rows[0].missing, rows[1].missing), (&gone, true, false)); // an app isn't a command
        for place in [Place::Search, Place::Clipboard, Place::Dictation] {
            let source = place.source().unwrap();
            let gone = item(source, &format!("{source}:gone"));
            let here = r.of(place);
            let first = bound(here[1].item());
            let rows = in_window(&r, &[bound(gone.clone()), first.clone()], place, None);
            // Its commands stay where they are, whatever is bound.
            assert_eq!(ids(&rows)[..here.len()], here.iter().map(|c| c.meta.id.as_str()).collect::<Vec<_>>());
            assert_eq!((rows.len(), &rows[here.len()].item, rows[here.len()].missing), (here.len() + 1, &gone, true));
            // Recorded again after its shortcut was removed, it's still there.
            assert_eq!(in_window(&r, &[first], place, Some(&gone)), rows);
        }
    }

    #[test]
    fn a_removed_saved_item_is_missing_and_a_renamed_one_goes_by_its_name() {
        let r = commands();
        let now = crate::saved_texts::tests::now_with(&[("post", "x")]);
        let (renamed, gone) = (item("texts", "saved:1-1"), item("texts", "saved:2-1"));
        let [renamed, gone] = [renamed, gone].map(|i| ItemRef { source: crate::base::refs::SAVED.into(), ..i });
        let list = [bound(renamed.clone()), bound(gone.clone()), bound(app("x"))];
        let rows = |now: Option<&crate::saved_texts::Now>| anywhere(&r, &list, None).into_iter().take(3).map(|r| r.with_saved(now)).map(|r| (r.item.title, r.missing)).collect::<Vec<_>>();
        assert_eq!(rows(Some(&now)), [("post".into(), false), (gone.title.clone(), true), ("X".into(), false)]);
        // Nothing is missing because the items couldn't be read.
        assert_eq!(rows(None), [(renamed.title, false), (gone.title, false), ("X".into(), false)]);
    }

    #[test]
    fn a_clash_between_copies_and_dictations_is_told_at_both() {
        let r = commands();
        let mut s = crate::settings::read_with("", &r);
        let told = |s: &crate::settings::Settings| -> Vec<(String, String)> {
            let all = r.all().into_iter().map(|c| c.item()).chain([item("dictation", "dictation:gone")]);
            all.filter_map(|i| Some((i.id.clone(), clash(&r, s, &i)?))).collect()
        };
        assert_eq!(told(&s), []);
        let key = |c: char| Hotkey { mods: 2, vk: c as u32 };
        s.bind(key('G'), r.find("clipboard:save").unwrap().item()).unwrap();
        s.bind(key('G'), r.find("dictation:again").unwrap().item()).unwrap();
        s.bind(key('E'), item("dictation", "dictation:gone")).unwrap();
        let want = [
            ("clipboard:copy-cleaned", "Ctrl+E does something else on dictations: \"DICTATION:GONE\"."),
            ("clipboard:save", "Ctrl+G does something else on dictations: \"Transcribe again\"."),
            ("dictation:again", "Ctrl+G does something else on copied items: \"Add to saved items\"."),
            ("dictation:gone", "Ctrl+E does something else on copied items: \"Copy cleaned-up text\"."),
        ];
        assert_eq!(told(&s), want.map(|(a, b)| (a.to_string(), b.to_string())));
        // Changed on one side, it's over.
        s.unbind(&r.find("dictation:again").unwrap().item());
        assert_eq!(told(&s).len(), 2);
    }

    #[test]
    fn rules_are_per_shortcut() {
        let mut r = Vec::new();
        add_rule(&mut r, "x", "a.exe");
        add_rule(&mut r, "x", "A.EXE");
        add_rule(&mut r, "x", "b.exe");
        add_rule(&mut r, "y", "a.exe");
        assert_eq!(off_in(&r, "x"), ["a.exe", "b.exe"]);
        remove_rule(&mut r, "x", "a.exe");
        assert_eq!(off_in(&r, "x"), ["b.exe"]);
        assert_eq!(off_in(&r, "y"), ["a.exe"]);
    }
}
