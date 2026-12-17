//! The views the bar knows. Register a view for a new item kind here.

mod action;
mod app;
mod file;
mod plain;

use super::view::Views;

pub fn standard() -> Views {
    Views::new(plain::Plain).with(super::sources::everything::KIND, file::File).with(super::sources::apps::KIND, app::App).with(super::sources::actions::KIND, action::Action)
}

pub(crate) use crate::icons::icon;

/// Title over a muted subtitle, both cut with "…" when too long. The
/// item's matched parts of the title are drawn bold in the accent colour.
/// Found by a nickname, the nickname is the title and the real name the
/// subtitle.
pub(crate) fn two_lines(item: &crate::spotlight::item::Item, cx: &gpui_kit::App) -> gpui_kit::Div {
    use gpui_kit::component::{v_flex, ActiveTheme as _};
    use gpui_kit::prelude::FluentBuilder as _;
    use gpui_kit::*;
    let style = HighlightStyle { font_weight: Some(FontWeight::BOLD), color: Some(cx.theme().primary), ..Default::default() };
    let (title, ranges, subtitle) = match &item.alias {
        Some((nick, n)) => (nick, vec![0..*n], &item.title),
        None => (&item.title, item.highlights.clone(), &item.subtitle),
    };
    let len = title.len();
    let marks: Vec<_> = ranges
        .into_iter()
        .filter(|r| r.start < r.end && r.end <= len && title.is_char_boundary(r.start) && title.is_char_boundary(r.end))
        .map(|r| (r, style))
        .collect();
    v_flex()
        .flex_1()
        .min_w_0()
        .child(div().text_sm().truncate().child(StyledText::new(title.clone()).with_highlights(marks)))
        .when(!subtitle.is_empty(), |d| d.child(div().text_xs().truncate().text_color(cx.theme().muted_foreground).child(subtitle.clone())))
}
