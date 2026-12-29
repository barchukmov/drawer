//! How a result looks: the row's content, whatever it is of and whichever window
//! has it. The window draws the frame (selection, hover). An item says all there
//! is to its row (`search::item`), so any source's looks right.

pub(crate) mod file;

pub(crate) use crate::core::content::size_text;
pub(crate) use crate::icons::icon;
pub(crate) use file::{ago, is_image, key_hint};

/// Title over a muted subtitle, both cut with "…" when too long. The
/// item's matched parts of the title are drawn bold in the accent colour.
/// Found by a nickname, the nickname is the title and the real name the
/// subtitle.
fn two_lines(item: &crate::search::rank::Ranked, cx: &gpui_kit::App) -> gpui_kit::Div {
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

/// A row's content: its icon, the two lines and its detail.
pub fn row(item: &crate::search::rank::Ranked, cx: &gpui_kit::App) -> gpui_kit::AnyElement {
    use gpui_kit::component::{h_flex, ActiveTheme as _};
    use gpui_kit::prelude::FluentBuilder as _;
    use gpui_kit::*;
    h_flex()
        .flex_1()
        .min_w_0()
        .gap_3()
        .items_center()
        // Without an icon there's no room kept for one.
        .children(lead(item, cx))
        .child(two_lines(item, cx))
        .when(!item.detail.is_empty(), |d| d.child(div().flex_shrink_0().text_xs().text_color(cx.theme().muted_foreground).child(item.detail.clone())))
        .into_any_element()
}

/// The row's leading icon: the item's nickname icon if it has one, else the
/// item's, in the same box either way so titles line up.
fn lead(item: &crate::search::rank::Ranked, cx: &gpui_kit::App) -> Option<gpui_kit::AnyElement> {
    use crate::search::item::Icon;
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::*;
    let size = px(24.);
    let windows = |of: &str| Some(crate::icons::nick_icon(of, size, cx));
    let own = match (&item.nick_icon, item.icon.as_ref()) {
        (Some(icon), _) | (None, Some(Icon::Shell(icon))) => return windows(icon),
        // With a nickname it's one of the user's own things: as Windows shows it.
        (None, Some(Icon::File { path, .. })) if item.named => return windows(&path.to_string_lossy()),
        (None, Some(Icon::File { path, is_dir, modified })) => file::sign(path, *is_dir, *modified, cx),
        (None, Some(Icon::Image(image))) => img(image.clone()).size(size).into_any_element(),
        (None, Some(Icon::Sign(name))) => icon(crate::icons::bundled(name)).size(px(18.)).text_color(cx.theme().muted_foreground).into_any_element(),
        (None, Some(Icon::Own(name))) => {
            let sign = icon(crate::icons::bundled(name)).size(px(16.)).text_color(cx.theme().primary);
            let tint = cx.theme().primary.opacity(0.14);
            div().size(size).flex().items_center().justify_center().rounded(px(6.)).bg(tint).child(sign).into_any_element()
        }
        (None, None) => return None,
    };
    Some(div().size(size).flex_shrink_0().flex().items_center().justify_center().child(own).into_any_element())
}
