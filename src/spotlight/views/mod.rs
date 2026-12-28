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
pub(crate) use file::{ago, is_image, key_hint, size_text};

/// Title over a muted subtitle, both cut with "…" when too long. The
/// item's matched parts of the title are drawn bold in the accent colour.
/// Found by a nickname, the nickname is the title and the real name the
/// subtitle.
pub(crate) fn two_lines(item: &crate::search::rank::Ranked, cx: &gpui_kit::App) -> gpui_kit::Div {
    use gpui_kit::component::{v_flex, ActiveTheme as _};
    use gpui_kit::prelude::FluentBuilder as _;
    use gpui_kit::*;
    let style = HighlightStyle { font_weight: Some(FontWeight::BOLD), color: Some(cx.theme().primary), ..Default::default() };
    let (title, ranges, subtitle) = match &item.alias {
        Some((nick, ranges)) => (nick, ranges.clone(), &item.title),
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

/// The row's leading icon: the item's nickname icon if it has one, else the
/// item's, else what `own` draws, in the same box either way so titles line up.
pub(crate) fn lead(item: &crate::search::rank::Ranked, cx: &gpui_kit::App, own: impl FnOnce() -> gpui_kit::AnyElement) -> gpui_kit::AnyElement {
    use crate::search::item::Icon;
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::*;
    let size = px(24.);
    let own = match (&item.nick_icon, &item.icon) {
        (Some(icon), _) | (None, Some(Icon::Shell(icon))) => return crate::icons::nick_icon(icon, size, cx),
        (None, Some(Icon::Image(image))) => img(image.clone()).size(size).into_any_element(),
        (None, Some(Icon::Sign(name))) => icon(crate::icons::bundled(name)).size(px(18.)).text_color(cx.theme().muted_foreground).into_any_element(),
        (None, None) => own(),
    };
    div().size(size).flex_shrink_0().flex().items_center().justify_center().child(own).into_any_element()
}
