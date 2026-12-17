//! The views the bar knows. Register a view for a new item kind here.

mod app;
mod file;
mod plain;

use super::view::Views;

pub fn standard() -> Views {
    Views::new(plain::Plain).with(super::sources::everything::KIND, file::File).with(super::sources::apps::KIND, app::App)
}

/// A lucide icon from gpui-kit's bundled set.
pub(crate) fn icon(name: &str) -> gpui_kit::component::Icon {
    gpui_kit::component::Icon::default().path(format!("icons/{name}.svg"))
}

/// Title over a muted subtitle, both cut with "…" when too long. The
/// item's matched parts of the title are drawn bold in the accent colour.
pub(crate) fn two_lines(item: &crate::spotlight::item::Item, cx: &gpui_kit::App) -> gpui_kit::Div {
    use gpui_kit::component::{v_flex, ActiveTheme as _};
    use gpui_kit::prelude::FluentBuilder as _;
    use gpui_kit::*;
    let style = HighlightStyle { font_weight: Some(FontWeight::BOLD), color: Some(cx.theme().primary), ..Default::default() };
    let len = item.title.len();
    let marks: Vec<_> = item
        .highlights
        .iter()
        .filter(|r| r.start < r.end && r.end <= len && item.title.is_char_boundary(r.start) && item.title.is_char_boundary(r.end))
        .map(|r| (r.clone(), style))
        .collect();
    v_flex()
        .flex_1()
        .min_w_0()
        .child(div().text_sm().truncate().child(StyledText::new(item.title.clone()).with_highlights(marks)))
        .when(!item.subtitle.is_empty(), |d| d.child(div().text_xs().truncate().text_color(cx.theme().muted_foreground).child(item.subtitle.clone())))
}
