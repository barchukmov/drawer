//! Rows bound to one setting.

use super::{cfg, update};
use crate::settings::{Secret, Settings};
use gpui_kit::component::{
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState},
    setting::{NumberFieldOptions, SettingField, SettingItem},
};
use gpui_kit::*;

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
            move |v, cx| update(cx, |s| set(s, v.max(0.).round() as u64)),
        ),
    )
}

/// An input bound to a setting, kept under `key` so typing isn't reset.
fn bound_input(key: String, value: String, empty: &'static str, masked: bool, set: Set<String>, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let state = window.use_keyed_state(SharedString::from(key), cx, move |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx).masked(masked).placeholder(empty).default_value(value));
        let sub = cx.subscribe(&input, move |_, input, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                let v = input.read(cx).value().trim().to_string();
                update(cx, |s| set(s, v));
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

/// A file path with a Browse button (native open dialog).
pub fn path_field(title: &'static str, get: Get<String>, set: Set<String>) -> SettingItem {
    path_field_or(title, "", get, set)
}

/// The same; `empty` as in [`text_field`].
pub fn path_field_or(title: &'static str, empty: &'static str, get: Get<String>, set: Set<String>) -> SettingItem {
    SettingItem::new(
        title,
        SettingField::render(move |_, window, cx| {
            let input = bound_input(format!("path-{title}"), get(cfg(cx)), empty, false, set, window, cx);
            let target = input.clone();
            let browse = Button::new("browse").outline().label("Browse…").on_click(move |_, window, cx| {
                let target = target.clone();
                pick_path(false, window, cx, move |p, window, cx| {
                    // set_value doesn't emit Change, so store it ourselves
                    target.update(cx, |st, cx| st.set_value(p.clone(), window, cx));
                    update(cx, |s| set(s, p));
                });
            });
            h_flex().gap_2().child(Input::new(&input).aria_label(title).w_80()).child(browse)
        }),
    )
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
