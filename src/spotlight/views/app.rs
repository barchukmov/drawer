//! Installed apps: the app's own icon, name over where it lives.

use crate::spotlight::item::Item;
use crate::spotlight::sources::apps::AppHit;
use crate::spotlight::view::ItemView;
use gpui_kit::component::{h_flex, ActiveTheme as _};
use gpui_kit::*;

pub struct App;

impl ItemView for App {
    fn row(&self, item: &Item, cx: &gpui_kit::App) -> AnyElement {
        let Some(hit) = item.data::<AppHit>() else { return super::plain::Plain.row(item, cx) };
        let icon = super::lead(item, cx, || match &hit.icon {
            Some(image) => img(image.clone()).size(px(24.)).flex_shrink_0().into_any_element(),
            None => div()
                .size(px(24.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(super::icon("app-window").size(px(18.)).text_color(cx.theme().muted_foreground))
                .into_any_element(),
        });
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_3()
            .items_center()
            .child(icon)
            .child(super::two_lines(item, cx))
            .into_any_element()
    }

}
