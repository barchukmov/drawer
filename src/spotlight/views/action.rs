//! Drawer's actions: their icon, title over what they do. The shortcut, if
//! one is bound, shows with the row's buttons, as for any item.

use crate::spotlight::item::Item;
use crate::spotlight::sources::actions::ActionHit;
use crate::spotlight::view::ItemView;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _};
use gpui_kit::*;

pub struct Action;

impl ItemView for Action {
    fn row(&self, item: &Item, cx: &App) -> AnyElement {
        let Some(ActionHit(a)) = item.data::<ActionHit>() else { return super::plain::Plain.row(item, cx) };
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
                    .child(super::icon(a.icon).size(px(16.)).text_color(cx.theme().primary))
                    .into_any_element()
            }))
            .child(super::two_lines(item, cx))
            .into_any_element()
    }

    fn preview(&self, item: &Item, cx: &App) -> Option<AnyElement> {
        let ActionHit(a) = item.data::<ActionHit>()?;
        let muted = cx.theme().muted_foreground;
        let tile = div()
            .size(px(64.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(14.))
            .bg(cx.theme().primary.opacity(0.14))
            .child(super::icon(a.icon).size(px(36.)).text_color(cx.theme().primary));
        let body = div().id("action-preview").flex_1().min_h_0().p_3().text_sm().overflow_y_scroll().child(
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(tile)
                .child(div().max_w_full().truncate().child(a.title))
                .child(div().text_center().text_color(muted).child(a.subtitle)),
        );
        Some(
            v_flex()
                .size_full()
                .min_w_0()
                .child(body)
                .child(
                    v_flex()
                        .px_3()
                        .py_2()
                        .min_w_0()
                        .text_xs()
                        .child(div().truncate().child(a.title))
                        .child(div().truncate().text_color(muted).child("Action")),
                )
                .into_any_element(),
        )
    }
}
