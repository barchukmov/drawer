//! The fallback view: title and subtitle.

use crate::spotlight::item::Item;
use crate::spotlight::view::ItemView;
use gpui_kit::component::h_flex;
use gpui_kit::*;

pub struct Plain;

impl ItemView for Plain {
    fn row(&self, item: &Item, cx: &App) -> AnyElement {
        // No icon of its own: only a nickname's.
        let icon = item.nick_icon.as_ref().map(|i| crate::icons::nick_icon(i, px(24.), cx));
        h_flex().flex_1().min_w_0().gap_3().items_center().children(icon).child(super::two_lines(item, cx)).into_any_element()
    }
}
