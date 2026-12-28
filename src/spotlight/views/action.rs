//! What Drawer does itself: its sign tinted, title over what it does. The
//! shortcut, if one is bound, shows with the row's buttons, as for any item.

use crate::search::rank::Ranked;
use crate::spotlight::view::ItemView;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

pub struct Action;

impl ItemView for Action {
    fn row(&self, item: &Ranked, cx: &App) -> AnyElement {
        super::row(item, cx, |sign| {
            div()
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .bg(cx.theme().primary.opacity(0.14))
                .child(sign.size(px(16.)).text_color(cx.theme().primary))
                .into_any_element()
        })
    }
}
