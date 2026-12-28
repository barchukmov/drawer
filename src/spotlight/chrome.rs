//! The look the modes of the search window share: the frame, the header with
//! the query box, the rows, the footer, and the histories'
//! list beside a preview. A mode fills these in; it doesn't style its own.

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
/// box (what's being named, say).
pub fn header(icon: &'static str, input: &Entity<InputState>, extras: Vec<AnyElement>, cx: &App) -> Div {
    h_flex()
        .h(px(HEADER_H))
        .flex_shrink_0()
        .px_4()
        .gap_3()
        .items_center()
        .child(crate::icons::icon(icon).size(px(20.)).text_color(cx.theme().muted_foreground))
        .children(extras)
        .child(Input::new(input).appearance(false).large().flex_1())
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

/// The two histories have a fixed frame. Only Clipboard adds a filter strip.
pub fn history(top: Div, filters: Option<Div>, list: AnyElement, preview: Option<AnyElement>, bottom: Div, cx: &App) -> Div {
    frame(cx)
        .child(top)
        .when_some(filters, |d, filters| d.child(line(cx)).child(filters))
        .child(line(cx))
        .child(body(list, preview, cx))
        .child(line(cx))
        .child(bottom)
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

/// The bottom line: what went wrong, else what the keys do.
pub fn footer(error: Option<&str>, hints: Vec<Div>, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex().h(px(FOOTER_H)).flex_shrink_0().px_4().gap_4().items_center().text_xs().text_color(theme.muted_foreground).map(|d| match error {
        Some(e) => d.child(crate::icons::icon("triangle-alert").size(px(14.))).child(div().flex_1().min_w_0().truncate().child(e.to_string())),
        None => d.children(hints),
    })
}
