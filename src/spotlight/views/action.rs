//! Drawer's actions: their icon, title over what they do. The shortcut, if
//! one is bound, shows with the row's buttons, as for any item.

use crate::search::rank::Ranked;
use crate::spotlight::sources::actions::ActionHit;
use crate::spotlight::view::ItemView;
use gpui_kit::component::{h_flex, ActiveTheme as _};
use gpui_kit::*;

pub struct Action;

impl ItemView for Action {
    fn row(&self, item: &Ranked, cx: &App) -> AnyElement {
        let Some(ActionHit { icon, .. }) = item.data::<ActionHit>() else { return super::plain::Plain.row(item, cx) };
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_3()
            .items_center()
            .child(super::lead(item, cx, || {
                div()
                    .size(px(24.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .bg(cx.theme().primary.opacity(0.14))
                    .child(super::icon(crate::icons::bundled(icon)).size(px(16.)).text_color(cx.theme().primary))
                    .into_any_element()
            }))
            .child(super::two_lines(item, cx))
            .into_any_element()
    }

}
