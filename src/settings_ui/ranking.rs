//! The ranking in a popup: what the user picked in the search and how often,
//! which is what lifts it there. One can be reset, or all.

use super::rows::tool;
use super::{cfg, picker};
use crate::icons::icon;
use crate::spotlight::history::{self, Picked};
use crate::spotlight::item::Item;
use crate::spotlight::view::Views;
use crate::spotlight::{sources, views};
use gpui_kit::component::{
    button::Button,
    h_flex,
    list::{ListDelegate, ListItem, ListState},
    notification::Notification,
    ActiveTheme as _, IndexPath, WindowExt as _,
};
use gpui_kit::*;
use std::rc::Rc;
use std::sync::Arc;

/// How many of the typed queries a row names.
const QUERIES: usize = 3;

#[derive(Clone)]
struct Entry {
    /// Its place among all, from 1.
    place: usize,
    picked: Picked,
    item: Item,
}

/// Something that's gone (a deleted file) still has its count: shown by the
/// end of its id.
fn gone(id: &str) -> Item {
    let title = id.rsplit(['\\', ':']).find(|p| !p.is_empty()).unwrap_or(id);
    Item::new("", "plain", id.into(), title.into(), "Not found".into(), 0, Arc::new(()))
}

/// Opens the popup. What the items are is looked up off the UI thread.
pub fn show(window: &mut Window, cx: &mut App) {
    let settings = cfg(cx).clone();
    let look = cx.background_executor().spawn(async move {
        let all = sources::all(&settings);
        let entry = |(i, picked): (usize, Picked)| {
            let item = all.iter().find_map(|s| s.resolve(&picked.id)).unwrap_or_else(|| gone(&picked.id));
            Entry { place: i + 1, picked, item }
        };
        let (rows, damaged) = history::all();
        (rows.into_iter().enumerate().map(entry).collect::<Vec<_>>(), damaged)
    });
    window
        .spawn(cx, async move |cx| {
            let (all, damaged) = look.await;
            let _ = cx.update(|window, cx| {
                let footer = (damaged || !all.is_empty()).then(|| Rc::new(reset_all) as Rc<dyn Fn() -> Button>);
                let ranking = Ranking { shown: all.clone(), all, damaged, views: views::standard(), selected: None };
                picker::open(ranking, "Search the ranking", footer, window, cx);
            });
        })
        .detach();
}

fn reset_all() -> Button {
    Button::new("reset-ranks").outline().icon(icon("rotate-ccw")).label("Reset all ranks").on_click(|_, window, cx| match history::reset_all() {
        Ok(backup) => {
            window.close_dialog(cx);
            if let Some(path) = backup {
                window.push_notification(Notification::success(crate::base::redact::text(&format!("Ranks reset. Original file saved at {}", path.display()))), cx);
            }
        }
        Err(e) => window.push_notification(Notification::error(crate::base::redact::text(&e)), cx),
    })
}

struct Ranking {
    all: Vec<Entry>,
    shown: Vec<Entry>,
    damaged: bool,
    views: Views,
    selected: Option<usize>,
}

fn matches(e: &Entry, q: &str) -> bool {
    e.item.title.to_lowercase().contains(q) || e.picked.queries.iter().any(|t| t.contains(q))
}

impl ListDelegate for Ranking {
    type Item = ListItem;

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.shown.len()
    }

    fn perform_search(&mut self, query: &str, _: &mut Window, cx: &mut Context<ListState<Self>>) -> Task<()> {
        let q = query.trim().to_lowercase();
        self.shown = self.all.iter().filter(|e| matches(e, &q)).cloned().collect();
        cx.notify();
        Task::ready(())
    }

    fn render_item(&mut self, ix: IndexPath, _: &mut Window, cx: &mut Context<ListState<Self>>) -> Option<ListItem> {
        let e = self.shown.get(ix.row)?;
        let (muted, id) = (cx.theme().muted_foreground, e.picked.id.clone());
        let reset = tool("reset", "rotate-ccw", "Reset its rank").on_click(cx.listener(move |list, _, window, cx| {
            cx.stop_propagation();
            if let Err(e) = history::reset(&id) {
                return window.push_notification(Notification::error(crate::base::redact::text(&e)), cx);
            }
            let d = list.delegate_mut();
            d.all.retain(|e| e.picked.id != id);
            d.shown.retain(|e| e.picked.id != id);
            for (i, e) in d.all.iter_mut().enumerate() {
                e.place = i + 1;
            }
            for e in &mut d.shown {
                e.place = d.all.iter().position(|a| a.picked.id == e.picked.id).map_or(e.place, |i| i + 1);
            }
            cx.notify();
        }));
        let typed = e.picked.queries.iter().take(QUERIES).cloned().collect::<Vec<_>>().join(", ");
        let small = || div().flex_shrink_0().text_xs().text_color(muted);
        let row = h_flex()
            .w_full()
            .gap_3()
            .items_center()
            .child(small().w_5().text_right().child(e.place.to_string()))
            .child(h_flex().flex_1().min_w_0().child(self.views.get(e.item.kind).row(&e.item, cx)))
            .child(small().max_w(px(140.)).truncate().child(typed))
            .child(small().w_8().text_right().child(format!("{}×", e.picked.times)))
            .child(reset);
        Some(ListItem::new(ix.row).h(px(48.)).rounded(cx.theme().radius).child(row))
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<ListState<Self>>) -> impl IntoElement {
        let message = if !self.all.is_empty() {
            "No matches"
        } else if self.damaged {
            "Could not read the ranks. Reset all ranks to back up the file and start over."
        } else {
            "Nothing picked yet"
        };
        div().p_3().text_sm().text_color(cx.theme().muted_foreground).child(message)
    }

    fn set_selected_index(&mut self, ix: Option<IndexPath>, _: &mut Window, _: &mut Context<ListState<Self>>) {
        self.selected = ix.map(|i| i.row);
    }
}
