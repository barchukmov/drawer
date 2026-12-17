//! The fallback view: title and subtitle.

use crate::spotlight::item::Item;
use crate::spotlight::view::ItemView;
use gpui_kit::component::h_flex;
use gpui_kit::*;

pub struct Plain;

impl ItemView for Plain {
    fn row(&self, item: &Item, cx: &App) -> AnyElement {
        h_flex().flex_1().min_w_0().child(super::two_lines(&item.title, &item.subtitle, cx)).into_any_element()
    }
}
