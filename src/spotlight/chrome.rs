//! The look both modes of the search window share: the frame, the header
//! with the query box and the mode tabs, the list beside the preview, the
//! rows and the footer. A mode fills these in; it doesn't style its own.

use super::control::Mode;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Sizable as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub const WIDTH: f32 = 780.;
pub const HEIGHT: f32 = 520.;
pub const HEADER_H: f32 = 56.;
pub const LIST_W: f32 = 372.;
pub const ROW_H: f32 = 48.;
pub const FOOTER_H: f32 = 36.;
/// Space around the list's rows.
pub const LIST_PAD: f32 = 6.;
/// Rows a Page Up or Page Down moves by.
pub const PAGE: usize = 7;

/// The window's outline: everything goes inside.
pub fn frame(cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .size_full()
        .bg(theme.popover)
        .text_color(theme.popover_foreground)
        .border_1()
        .border_color(theme.border)
        .rounded(px(12.))
        .overflow_hidden()
}

/// The query box under its mode's icon. `extras` go between the icon and the
/// box (what's being named, say); the mode tabs end the row.
pub fn header(icon: &'static str, input: &Entity<InputState>, mode: Mode, extras: Vec<AnyElement>, cx: &App) -> Div {
    h_flex()
        .h(px(HEADER_H))
        .flex_shrink_0()
        .px_4()
        .gap_3()
        .items_center()
        .child(crate::icons::icon(icon).size(px(20.)).text_color(cx.theme().muted_foreground))
        .children(extras)
        .child(Input::new(input).appearance(false).large().flex_1())
        .child(tabs(mode, cx))
}

/// Search | Clipboard. A click switches the window's mode.
fn tabs(current: Mode, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let tab = |mode: Mode, name: &'static str, icon: &'static str| {
        let on = mode == current;
        h_flex()
            .id(name)
            .gap_1p5()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .text_xs()
            .when(on, |d| d.bg(theme.accent).text_color(theme.accent_foreground))
            .when(!on, |d| d.text_color(theme.muted_foreground).hover(|s| s.bg(theme.accent.opacity(0.5))))
            .child(crate::icons::icon(icon).size(px(14.)))
            .child(name)
            .on_click(move |_: &ClickEvent, window, cx| super::shell::switch_to(mode, window, cx))
    };
    h_flex()
        .flex_shrink_0()
        .gap_0p5()
        .p_0p5()
        .rounded(px(8.))
        .bg(theme.muted.opacity(0.5))
        .child(tab(Mode::Search, "Search", "search"))
        .child(tab(Mode::Clipboard, "Clipboard", "clipboard-list"))
}

/// A one-pixel line across the window.
pub fn line(cx: &App) -> Div {
    div().h(px(1.)).flex_shrink_0().bg(cx.theme().border)
}

/// The list beside the selected item's preview.
pub fn body(list: AnyElement, preview: Option<AnyElement>, cx: &App) -> Div {
    h_flex()
        .flex_1()
        .min_h_0()
        .items_start()
        .child(div().w(px(LIST_W)).h_full().flex_shrink_0().child(list))
        .child(div().w(px(1.)).h_full().flex_shrink_0().bg(cx.theme().border))
        .child(div().flex_1().h_full().min_w_0().children(preview))
}

/// A row's box: rounded, the accent when selected, half of it on hover.
/// The caller adds its id, content and handlers.
pub fn row(selected: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let hover = theme.accent.opacity(0.5);
    h_flex()
        .h(px(ROW_H))
        .mx(px(LIST_PAD))
        .px_3()
        .gap_3()
        .items_center()
        .rounded(px(8.))
        .when(selected, |d| d.bg(theme.accent))
        .when(!selected, |d| d.hover(move |s| s.bg(hover)))
}

/// In place of the list: why it's empty, or a message about what happened.
pub fn message(icon: &'static str, text: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .h(px(ROW_H))
        .mx(px(LIST_PAD))
        .px_3()
        .gap_3()
        .items_center()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(crate::icons::icon(icon).size(px(18.)))
        .child(div().flex_1().min_w_0().line_clamp(2).child(text.into()))
}

/// A preview for something with only a name: its title over a muted line.
pub fn plain_preview(title: &str, subtitle: &str, cx: &App) -> AnyElement {
    v_flex()
        .size_full()
        .p_4()
        .gap_1()
        .justify_center()
        .items_center()
        .child(div().text_sm().max_w_full().truncate().child(title.to_string()))
        .child(div().text_xs().max_w_full().truncate().text_color(cx.theme().muted_foreground).child(subtitle.to_string()))
        .into_any_element()
}

/// The bottom line: what went wrong, else what the keys do.
pub fn footer(error: Option<&str>, hints: Vec<Div>, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex().h(px(FOOTER_H)).flex_shrink_0().px_4().gap_4().items_center().text_xs().text_color(theme.muted_foreground).map(|d| match error {
        Some(e) => d.child(crate::icons::icon("triangle-alert").size(px(14.))).child(div().flex_1().min_w_0().truncate().child(e.to_string())),
        None => d.children(hints),
    })
}
