//! Installed apps: the app's own icon, name over where it lives; the preview pane shows the icon large with its facts.

use super::file::fact;
use crate::spotlight::item::Item;
use crate::spotlight::sources::apps::AppHit;
use crate::spotlight::view::ItemView;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _};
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

    fn preview(&self, item: &Item, cx: &gpui_kit::App) -> Option<AnyElement> {
        let hit = item.data::<AppHit>()?;
        let muted = cx.theme().muted_foreground;
        let big = match &hit.icon {
            Some(image) => img(image.clone()).size(px(64.)).flex_shrink_0().into_any_element(),
            None => super::icon("app-window").size(px(64.)).text_color(muted).into_any_element(),
        };
        let mut facts = v_flex().w_full().gap_1().child(fact("Type", if hit.store { "Store app" } else { "Desktop app" }.to_string(), cx));
        if let Some(t) = hit.target.as_ref().filter(|_| !hit.store) {
            facts = facts.child(fact("Target", t.clone(), cx));
        }
        if let Some(d) = hit.package_dir.as_ref().filter(|_| hit.store) {
            facts = facts.child(fact("Package", d.clone(), cx));
        }
        facts = facts.child(fact(if hit.store { "AUMID" } else { "App ID" }, hit.parsing.clone(), cx));
        let body = div().id("app-preview").flex_1().min_h_0().p_3().text_sm().overflow_y_scroll().child(
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(big)
                .child(div().max_w_full().truncate().child(item.title.clone()))
                .child(facts),
        );
        let about = if hit.store { "Store app" } else { "Desktop app" };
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
                        .child(div().truncate().child(item.title.clone()))
                        .child(div().truncate().text_color(muted).child(about)),
                )
                .into_any_element(),
        )
    }
}
