//! The view for whatever has none of its own: its icon, title and subtitle.

use crate::search::rank::Ranked;
use crate::spotlight::view::ItemView;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

pub struct Plain;

impl ItemView for Plain {
    fn row(&self, item: &Ranked, cx: &App) -> AnyElement {
        super::row(item, cx, |sign| sign.size(px(18.)).text_color(cx.theme().muted_foreground).into_any_element())
    }
}
