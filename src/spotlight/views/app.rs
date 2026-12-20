//! Installed apps: the app's own icon, name over where it lives; expanded, its AUMID or path and what the keys do.

use super::file::{fact, key_hint};
use crate::spotlight::item::Item;
use crate::spotlight::keys::Command;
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

    fn detail(&self, item: &Item, cx: &gpui_kit::App) -> Option<AnyElement> {
        let hit = item.data::<AppHit>()?;
        let mut facts = v_flex().gap_1().child(fact(if hit.store { "AUMID" } else { "App ID" }, hit.parsing.clone(), cx));
        if let Some(t) = &hit.target {
            facts = facts.child(fact("Target", t.clone(), cx));
        }
        if let Some(d) = &hit.package_dir {
            facts = facts.child(fact("Package", d.clone(), cx));
        }
        Some(
            v_flex()
                .size_full()
                .justify_between()
                .text_xs()
                .child(facts)
                .child(
                    h_flex()
                        .gap_4()
                        .text_color(cx.theme().muted_foreground)
                        .children(key_hint(Command::Open, "Open", cx))
                        .children(key_hint(Command::Admin, "Run as admin", cx))
                        .children(key_hint(Command::Reveal, "Show in folder", cx)),
                )
                .into_any_element(),
        )
    }

    fn detail_height(&self) -> Pixels {
        px(96.)
    }
}
