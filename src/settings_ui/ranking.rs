//! The ranking in a popup: what the user picked in the search and how often,
//! which is what lifts it there. One can be reset, or all.

use super::picker::{Choices, Picker};
use super::rows::tool;
use super::search::after;
use super::{cfg, picker};
use crate::icons::icon;
use crate::saved_texts::SavedId;
use crate::search::item::Item;
use crate::search::rank::Ranked;
use crate::spotlight::history::Picked;
use crate::spotlight::{edits, sources, views};
use crate::ui::list::Change;
use gpui_kit::component::{button::Button, h_flex, notification::Notification, ActiveTheme as _, WindowExt as _};
use gpui_kit::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// How many of the typed queries a row names.
const QUERIES: usize = 3;

struct Entry {
    /// Its place among all, from 1.
    place: usize,
    picked: Picked,
    item: Ranked,
}

/// Something that's gone (a deleted file) still has its count: shown by the
/// end of its id, if that says anything.
fn gone(id: &str) -> Item {
    let title = match SavedId::of_ref(id) {
        Some(_) => "Deleted saved item",
        None => id.rsplit(['\\', ':']).find(|p| !p.is_empty()).unwrap_or(id),
    };
    Item::new("", id.into(), title.into(), "Not found".into(), 0, Arc::new(()))
}

/// The popup, while it shows.
type Popup = Rc<RefCell<Option<WeakEntity<Picker<Ranking>>>>>;

/// Opens the popup. What the items are is looked up off the UI thread.
pub fn show(window: &mut Window, cx: &mut App) {
    let settings = cfg(cx).clone();
    let read = edits::ranks();
    let look = cx.background_executor().spawn(async move {
        let (rows, damaged) = read.await;
        let all = sources::all(&settings);
        let entry = |(i, picked): (usize, Picked)| {
            let item = all.all().iter().find_map(|s| s.resolve(&picked.id)).unwrap_or_else(|| gone(&picked.id));
            Entry { place: i + 1, picked, item: item.into() }
        };
        (rows.into_iter().enumerate().map(entry).collect::<Vec<_>>(), damaged)
    });
    window
        .spawn(cx, async move |cx| {
            let (all, damaged) = look.await;
            let _ = cx.update(|window, cx| {
                let popup = Popup::default();
                let its = popup.clone();
                let footer = (damaged || !all.is_empty()).then(|| Rc::new(move || reset_all(its.clone())) as Rc<dyn Fn() -> Button>);
                let ranking = Ranking;
                let picker = picker::open(ranking, all, "Search the ranking", footer, window, cx);
                popup.replace(Some(picker.downgrade()));
                if damaged {
                    picker.update(cx, |p, cx| {
                        p.list.warn("Could not read the ranking. Reset all rankings to back up the file and start over.");
                        cx.notify();
                    });
                }
            });
        })
        .detach();
}

fn reset_all(popup: Popup) -> Button {
    Button::new("reset-ranks").outline().icon(icon("rotate-ccw")).label("Reset all rankings").on_click(move |_, window, cx| {
        let popup = popup.clone();
        after(edits::reset_ranks(), window, cx, move |done, window, cx| {
            let Some(backup) = done else { return };
            // Unless the user closed it: what shows now may be another.
            if popup.take().is_some_and(|p| p.upgrade().is_some()) {
                window.close_dialog(cx);
            }
            if let Some(path) = backup {
                window.push_notification(Notification::success(crate::base::redact::text(&format!("Rankings reset. Original file saved at {}", path.display()))), cx);
            }
        });
    })
}

struct Ranking;

impl Picker<Ranking> {
    /// Its rank was reset.
    fn forget(&mut self, id: &str, cx: &mut Context<Self>) {
        let q = self.list.query(cx).trim().to_lowercase();
        self.list.edit(|all| {
            all.retain(|e| e.picked.id != id);
            for (i, e) in all.iter_mut().enumerate() {
                e.place = i + 1;
            }
            all.iter().enumerate().filter_map(|(i, e)| matches(e, &q).then_some(i)).collect()
        });
        cx.notify();
    }
}

fn matches(e: &Entry, q: &str) -> bool {
    e.item.title.to_lowercase().contains(q) || e.picked.queries.iter().any(|t| t.contains(q))
}

impl Choices for Ranking {
    type Row = Entry;
    const EMPTY: &'static str = "Nothing picked yet";

    fn id(e: &Entry) -> &String {
        &e.picked.id
    }

    fn search(picker: &mut Picker<Self>, query: &str, _: &mut Window, _: &mut Context<Picker<Self>>) {
        let q = query.to_lowercase();
        let indices = picker.list.all().iter().enumerate().filter_map(|(i, e)| matches(e, &q).then_some(i)).collect();
        picker.list.arrange(indices, Change::Reset(None));
    }

    fn row(&self, e: &Entry, row: Stateful<Div>, cx: &mut Context<Picker<Self>>) -> AnyElement {
        let (muted, id) = (cx.theme().muted_foreground, e.picked.id.clone());
        let reset = tool("reset", "rotate-ccw", "Reset its ranking").on_click(cx.listener(move |_, _, window, cx| {
            cx.stop_propagation();
            let (this, id) = (cx.weak_entity(), id.clone());
            after(edits::reset_rank(id.clone()), window, cx, move |done, _, cx| {
                if done.is_some() {
                    let _ = this.update(cx, |picker, cx| picker.forget(&id, cx));
                }
            });
        }));
        let typed = e.picked.queries.iter().take(QUERIES).cloned().collect::<Vec<_>>().join(", ");
        let small = || div().flex_shrink_0().text_xs().text_color(muted);
        let content = h_flex()
            .w_full()
            .gap_3()
            .items_center()
            .child(small().w_5().text_right().child(e.place.to_string()))
            .child(h_flex().flex_1().min_w_0().child(views::row(&e.item, cx)))
            .child(small().max_w(px(140.)).truncate().child(typed))
            .child(small().w_8().text_right().child(format!("{}×", e.picked.times)))
            .child(reset);
        row.child(content).into_any_element()
    }
}
