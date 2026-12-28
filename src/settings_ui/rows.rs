//! Rows of the lists the user edits: a grip to drag them by, the mark of
//! where a dragged one will land, buttons at the end.

use crate::icons::icon;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tooltip::Tooltip,
    ActiveTheme as _, Sizable as _,
};
use gpui_kit::*;

/// A row being dragged. `list` names its list, so it can't drop into another.
#[derive(Clone)]
struct Drag {
    list: &'static str,
    from: usize,
    title: SharedString,
}

impl Render for Drag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().px_3().py_1().rounded(cx.theme().radius).border_1().border_color(cx.theme().ring).bg(cx.theme().background).text_color(cx.theme().foreground).text_sm().child(self.title.clone())
    }
}

/// The edge of the row under the mouse that the dragged one will land at.
/// It takes that row's index, so coming from above it ends up below it.
#[derive(Debug, PartialEq)]
enum Edge {
    Top,
    Bottom,
}

fn edge(from: usize, over: usize) -> Option<Edge> {
    match from.cmp(&over) {
        std::cmp::Ordering::Less => Some(Edge::Bottom),
        std::cmp::Ordering::Greater => Some(Edge::Top),
        std::cmp::Ordering::Equal => None,
    }
}

/// Space between two rows of a group (gpui-kit's `gap_4`), which a row's
/// drop area covers half of on each side.
const GAP: Pixels = px(16.);

/// A list row around `content`. With its place in the list (`at`) it can be
/// dragged by a grip, or moved with the arrow keys while the grip has the
/// focus; without one it only keeps the grip's space. `mv(from, to)` moves
/// the row to another's index (`bindings::move_to`).
pub fn row(
    list: &'static str,
    at: Option<usize>,
    title: &str,
    mv: impl Fn(usize, usize, &mut Window, &mut App) + Copy + 'static,
    content: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let (mark, ring) = (cx.theme().primary, cx.theme().ring);
    let grip = div().id("grip").size_5().flex_shrink_0().flex().items_center().justify_center().rounded_sm().border_1().border_color(transparent_black());
    let base = h_flex().id("row").w_full().gap_2().items_center().py(GAP / 2.).my(-GAP / 2.);
    let Some(at) = at else { return base.child(grip).child(content).into_any_element() };
    let grip = grip
        .cursor_grab()
        .child(icon("grip-vertical").size(px(14.)).text_color(cx.theme().muted_foreground))
        .on_drag(Drag { list, from: at, title: title.to_string().into() }, |d, _, _, cx| cx.new(|_| d.clone()))
        .focusable()
        .tab_index(0)
        .focus(move |s| s.border_color(ring))
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            match ev.keystroke.key.as_str() {
                "up" if at > 0 => mv(at, at - 1, window, cx),
                "down" => mv(at, at + 1, window, cx),
                _ => return,
            }
            cx.stop_propagation();
        });
    base.can_drop(move |drag, _, _| drag.downcast_ref::<Drag>().is_some_and(|d| d.list == list))
        // Drawn over the row, so nothing shifts while dragging.
        .drag_over::<Drag>(move |s, d, _, _| match edge(d.from, at) {
            Some(Edge::Top) => s.border_t_2().border_color(mark),
            Some(Edge::Bottom) => s.border_b_2().border_color(mark),
            None => s,
        })
        .on_drop(move |d: &Drag, window, cx| {
            if d.from != at {
                mv(d.from, at, window, cx);
            }
        })
        .child(grip)
        .child(content)
        .into_any_element()
}

/// A row's usual content: its title, then buttons. `full` (an item's path)
/// shows on hover, to tell apart items of the same name. A command's id, or a
/// saved item's, tells nobody anything.
pub fn titled(title: &str, full: &str, buttons: impl IntoIterator<Item = Button>) -> Div {
    let text = div().id("title").flex_1().min_w_0().text_sm().truncate().child(title.to_string());
    let full = SharedString::from(full.trim_start_matches("shell:AppsFolder\\").to_string());
    let text = if full.is_empty() || full.starts_with("action:") || full.starts_with("saved:") { text } else { text.tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx)) };
    h_flex().flex_1().min_w_0().gap_2().items_center().child(text).children(buttons)
}

/// A small icon-only button; the tooltip is its label.
pub fn tool(id: &'static str, name: &str, tip: &'static str) -> Button {
    Button::new(id).ghost().small().icon(icon(name)).tooltip(tip)
}

/// Small labels with a remove button each, for the programs of a shortcut or
/// the nicknames of a text.
pub fn chips(names: Vec<String>, tip: &'static str, remove: impl Fn(&str, &mut Window, &mut App) + Clone + 'static, cx: &App) -> Option<Div> {
    let bg = cx.theme().secondary;
    let chip = |name: String| {
        let remove = remove.clone();
        h_flex()
            .id(SharedString::from(format!("chip-{name}")))
            .pl_2()
            .gap_1()
            .items_center()
            .rounded(cx.theme().radius)
            .bg(bg)
            .text_xs()
            .child(name.clone())
            .child(Button::new("remove").ghost().xsmall().icon(icon("x")).tooltip(tip).on_click(move |_, window, cx| remove(&name, window, cx)))
    };
    (!names.is_empty()).then(|| h_flex().flex_wrap().gap_1().children(names.into_iter().map(chip)))
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{edge, Edge};
    use crate::bindings::move_to;

    #[test]
    fn a_row_lands_where_the_mark_showed() {
        for from in 0..5 {
            for over in 0..5 {
                let mut list: Vec<usize> = (0..5).collect();
                move_to(&mut list, from, over);
                let at = |x: usize| list.iter().position(|v| *v == x).unwrap();
                match edge(from, over) {
                    Some(Edge::Top) => assert_eq!(at(from) + 1, at(over), "{from} over {over}"),
                    Some(Edge::Bottom) => assert_eq!(at(from), at(over) + 1, "{from} over {over}"),
                    None => assert_eq!(list, [0, 1, 2, 3, 4]),
                }
            }
        }
    }
}
