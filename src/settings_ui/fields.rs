//! Rows bound to one setting.

use super::{cfg, update};
use crate::settings::{Secret, Settings};
use crate::programs::Program;
use gpui_kit::component::{
    button::Button,
    h_flex,
    notification::Notification,
    input::{Input, InputEvent, InputState},
    setting::{NumberFieldOptions, SettingField, SettingItem},
    ActiveTheme as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::any::Any;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

type Get<T> = fn(&Settings) -> T;
type Set<T> = fn(&mut Settings, T);

/// `empty` shows while the box is empty: what an empty value means.
pub fn text_field(title: &'static str, empty: &'static str, get: Get<String>, set: Set<String>) -> SettingItem {
    SettingItem::new(
        title,
        SettingField::render(move |_, window, cx| {
            let input = bound_input(format!("text-{title}"), get(cfg(cx)), empty, false, set, window, cx);
            Input::new(&input).aria_label(title).w_80()
        }),
    )
}

pub fn number_field(title: &'static str, max: f64, get: Get<u64>, set: Set<u64>) -> SettingItem {
    SettingItem::new(
        title,
        SettingField::number_input(
            NumberFieldOptions { min: 0., max, step: if max > 1000. { 50. } else { 1. } },
            move |cx| get(cfg(cx)) as f64,
            move |v, cx| update(cx, move |s| set(s, v.max(0.).round() as u64)),
        ),
    )
}

/// An input bound to a setting, kept under `key` so typing isn't reset.
pub(super) fn bound_input(key: String, value: String, empty: &'static str, masked: bool, set: Set<String>, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let state = window.use_keyed_state(SharedString::from(key), cx, move |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx).masked(masked).placeholder(empty).default_value(value));
        let sub = cx.subscribe(&input, move |_, input, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                let v = input.read(cx).value().trim().to_string();
                update(cx, move |s| set(s, v.clone()));
            }
        });
        (input, sub)
    });
    state.read(cx).0.clone()
}

/// An API key: masked, with a reveal toggle.
pub fn secret_field(title: &'static str, get: fn(&Settings) -> &Secret, set: Set<String>) -> SettingItem {
    SettingItem::new(
        title,
        SettingField::render(move |_, window, cx| {
            let input = bound_input(format!("secret-{title}"), get(cfg(cx)).0.clone(), "", true, set, window, cx);
            Input::new(&input).aria_label(title).mask_toggle().w_80()
        }),
    )
}

/// What the disk, or Windows, says about something a row shows.
struct Looked {
    now: Option<Rc<dyn Any>>,
    at: Instant,
    looking: bool,
}

#[derive(Default)]
struct Looks(HashMap<&'static str, Looked>);
impl Global for Looks {}

/// What `look` gives, off this thread: at first, and again now and then while a row
/// shows it. None while that's not known yet.
pub fn looked<T: Clone + PartialEq + Send + 'static>(what: &'static str, look: fn() -> T, cx: &mut App) -> Option<T> {
    let seen = cx.default_global::<Looks>().0.entry(what).or_insert_with(|| Looked { now: None, at: Instant::now(), looking: false });
    let now = seen.now.as_ref().and_then(|n| n.downcast_ref::<T>()).cloned();
    if !seen.looking && (now.is_none() || seen.at.elapsed() > Duration::from_secs(3)) {
        (seen.looking, seen.at) = (true, Instant::now());
        let (at, before) = (seen.at, now.clone());
        let looking = cx.background_executor().spawn(async move { look() });
        cx.spawn(async move |cx| {
            let now = looking.await;
            cx.update(|cx| {
                // Not if it was changed meanwhile.
                let Some(seen) = cx.default_global::<Looks>().0.get_mut(what).filter(|s| s.at == at) else { return };
                let changed = before.as_ref() != Some(&now);
                *seen = Looked { now: Some(Rc::new(now)), at: Instant::now(), looking: false };
                if changed {
                    cx.refresh_windows();
                }
            });
        })
        .detach();
    }
    now
}

/// The row's own button changed it: it's looked at again.
pub fn look_again(what: &'static str, cx: &mut App) {
    cx.default_global::<Looks>().0.remove(what);
    cx.refresh_windows();
}

/// What was last found for a program in the list, kept while its row shows.
struct Seen {
    set: String,
    path: Option<Result<PathBuf, String>>,
    at: Instant,
    looking: bool,
}

#[derive(Default)]
struct Finds(HashMap<&'static str, Seen>);
impl Global for Finds {}

/// Where the program is, looked up in the background: at first, when its
/// path changes, and again now and then as it may be installed meanwhile.
/// None while that's not known yet.
fn found(p: &'static Program, cx: &mut App) -> Option<Result<PathBuf, String>> {
    let set = (p.get)(cfg(cx)).clone();
    let seen = cx.default_global::<Finds>().0.entry(p.name).or_insert_with(|| Seen { set: set.clone(), path: None, at: Instant::now(), looking: false });
    if seen.set != set {
        *seen = Seen { set, path: None, at: Instant::now(), looking: false };
    }
    let path = seen.path.clone();
    if !seen.looking && (path.is_none() || seen.at.elapsed() > Duration::from_secs(3)) {
        seen.looking = true;
        let set = seen.set.clone();
        let settings = cfg(cx).clone();
        let look = cx.background_executor().spawn(async move { p.find(&settings).map_err(|e| crate::base::redact::text(&e.to_string())) });
        cx.spawn(async move |cx| {
            let now = look.await;
            cx.update(|cx| {
                let Some(seen) = cx.default_global::<Finds>().0.get_mut(p.name).filter(|s| s.set == set) else { return };
                let changed = seen.path.as_ref() != Some(&now);
                *seen = Seen { set, path: Some(now), at: Instant::now(), looking: false };
                if changed {
                    cx.refresh_windows();
                }
            });
        })
        .detach();
    }
    path
}

/// The row to choose a program's path, the same wherever it's asked for: its
/// path, or the one Drawer found by itself while the box is empty.
pub fn program_field(p: &'static Program) -> SettingItem {
    let title = p.title();
    let label = title.clone();
    SettingItem::new(
        title,
        SettingField::render(move |_, window, cx| {
            let set = (p.get)(cfg(cx)).clone();
            let at = found(p, cx);
            let input = bound_input(format!("program-{}", p.name), set.clone(), "", false, p.set, window, cx);
            let auto: SharedString = match &at {
                Some(Ok(path)) => path.display().to_string().into(),
                Some(Err(_)) => "Not installed".into(),
                None => "".into(),
            };
            // The row may be on two pages, and the other one changed it.
            let stale = input.read(cx).value().trim() != set && !input.focus_handle(cx).is_focused(window);
            let shown = window.use_keyed_state(SharedString::from(format!("found-{}", p.name)), cx, |_, _| SharedString::default());
            let other = shown.read(cx) != &auto;
            if stale || (set.is_empty() && other) {
                input.update(cx, |st, cx| {
                    if stale {
                        st.set_value(set.clone(), window, cx);
                    }
                    if set.is_empty() && other {
                        st.set_placeholder(auto.clone(), window, cx);
                    }
                });
                if set.is_empty() {
                    shown.update(cx, |s, _| *s = auto);
                }
            }
            let missing = !set.is_empty() && matches!(at, Some(Err(_)));
            let target = input.clone();
            let browse = Button::new("browse").outline().label("Browse…").on_click(move |_, window, cx| {
                let target = target.clone();
                pick_path(false, window, cx, move |path, window, cx| {
                    if !std::path::Path::new(&path).extension().is_some_and(|e| e.eq_ignore_ascii_case(p.ext)) {
                        window.push_notification(Notification::error(crate::base::redact::text(&format!("{} is a .{} file.", p.name, p.ext))), cx);
                        return;
                    }
                    // set_value doesn't emit Change, so store it ourselves
                    target.update(cx, |st, cx| st.set_value(path.clone(), window, cx));
                    update(cx, move |s| (p.set)(s, path.clone()));
                });
            });
            h_flex()
                .gap_2()
                .when(missing, |d| d.child(div().text_sm().text_color(cx.theme().danger).child("Not found")))
                .child(Input::new(&input).aria_label(label.clone()).w_80())
                .child(browse)
        }),
    )
    .keywords([p.name, p.file, "path", "program"])
}

/// The native dialog for a file or a folder; `done` gets the chosen one.
pub fn pick_path(folder: bool, window: &mut Window, cx: &mut App, done: impl FnOnce(String, &mut Window, &mut App) + 'static) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: !folder, directories: folder, multiple: false, prompt: None });
    window
        .spawn(cx, async move |cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.first() {
                    let p = p.display().to_string();
                    let _ = cx.update(|window, cx| done(p, window, cx));
                }
            }
        })
        .detach();
}

/// A row of nothing but a button, at its end.
pub fn button_row(button: Button) -> Div {
    h_flex().w_full().justify_end().child(button)
}
