//! The views the bar knows. Register a view for a new item kind here.

mod file;
mod plain;

use super::view::Views;

pub fn standard() -> Views {
    Views::new(plain::Plain).with(super::sources::everything::KIND, file::File)
}

/// A lucide icon from gpui-kit's bundled set.
pub(crate) fn icon(name: &str) -> gpui_kit::component::Icon {
    gpui_kit::component::Icon::default().path(format!("icons/{name}.svg"))
}

/// Title over a muted subtitle, both cut with "…" when too long.
pub(crate) fn two_lines(title: &str, subtitle: &str, cx: &gpui_kit::App) -> gpui_kit::Div {
    use gpui_kit::component::{v_flex, ActiveTheme as _};
    use gpui_kit::prelude::FluentBuilder as _;
    use gpui_kit::*;
    v_flex()
        .flex_1()
        .min_w_0()
        .child(div().text_sm().truncate().child(title.to_string()))
        .when(!subtitle.is_empty(), |d| d.child(div().text_xs().truncate().text_color(cx.theme().muted_foreground).child(subtitle.to_string())))
}
