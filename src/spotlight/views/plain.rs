//! The view for whatever has none of its own: its icon, title and subtitle.

use crate::search::rank::Ranked;
use crate::spotlight::view::ItemView;
use gpui_kit::component::h_flex;
use gpui_kit::*;

pub struct Plain;

impl ItemView for Plain {
    fn row(&self, item: &Ranked, cx: &App) -> AnyElement {
        // Without an icon there's no room kept for one.
        let icon = (item.nick_icon.is_some() || item.icon.is_some()).then(|| super::lead(item, cx, || div().into_any_element()));
        h_flex().flex_1().min_w_0().gap_3().items_center().children(icon).child(super::two_lines(item, cx)).into_any_element()
    }
}
