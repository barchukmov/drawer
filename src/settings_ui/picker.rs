//! Popups that pick one thing from a searched list: an item (as the search
//! bar finds them) or a running program.

use super::fields::pick_path;
use crate::icons::icon;
use crate::spotlight::bias::Saved;
use crate::spotlight::engine;
use crate::spotlight::item::{Item, Query};
use crate::spotlight::rank::Relevance;
use crate::spotlight::source::Source;
use crate::spotlight::sources;
use crate::spotlight::view::Views;
use crate::spotlight::views;
use futures::StreamExt as _;
use gpui_kit::component::{
    button::Button,
    h_flex,
    list::{List, ListDelegate, ListItem, ListState},
    notification::Notification,
    ActiveTheme as _, IndexPath, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const LIMIT: usize = 50;
/// Wait for a pause in typing before searching, as the bar does.
const DEBOUNCE: Duration = Duration::from_millis(60);

type Done<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

/// Closes the popup, then hands over what was picked: after the popup gave
/// the focus back, so `done` may move it.
fn finish<T: 'static>(picked: T, done: &Done<T>, window: &mut Window, cx: &mut App) {
    window.close_dialog(cx);
    let done = done.clone();
    window.defer(cx, move |window, cx| done(picked, window, cx));
}

/// Shows a searchable list in a popup, its search box focused. Escape or a
/// click outside closes it.
fn open<D: ListDelegate>(delegate: D, placeholder: &'static str, footer: Option<Rc<dyn Fn() -> Button>>, window: &mut Window, cx: &mut App) {
    let list = cx.new(|cx| ListState::new(delegate, window, cx).searchable(true));
    list.update(cx, |l, cx| {
        let first = (l.delegate().items_count(0, cx) > 0).then(IndexPath::default);
        l.set_selected_index(first, window, cx);
    });
    let opening = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if opening.replace(false) {
            list.update(cx, |l, cx| l.focus(window, cx));
        }
        dialog
            .close_button(false)
            .w(px(560.))
            .p_2()
            .child(div().h(px(400.)).child(List::new(&list).search_placeholder(placeholder)))
            .when_some(footer.as_ref(), |d, footer| d.footer(h_flex().justify_end().child(footer())))
    });
}

// ------------------------------------------------------------- items ----

/// Opens the item picker. It offers what the search bar finds, as long as
/// its id passes `accept` and its source can bring it back by id (the tray
/// opens saved items that way).
pub fn pick_item(accept: fn(&str) -> bool, window: &mut Window, cx: &mut App, done: impl Fn(Saved, &mut Window, &mut App) + 'static) {
    let items = Items { items: Vec::new(), selected: None, views: views::standard(), accept, cancel: Arc::default(), done: Rc::new(done) };
    open(items, "Search apps, files and folders", None, window, cx);
}

struct Items {
    items: Vec<Item>,
    selected: Option<usize>,
    views: Views,
    accept: fn(&str) -> bool,
    cancel: Arc<AtomicBool>,
    done: Done<Saved>,
}

impl Drop for Items {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A slot per source, empty until it answers.
type Answers = Vec<Option<Result<Vec<Item>, String>>>;

/// The best of what the sources answered so far that can be picked. Reads
/// the disk (`resolve`): off the UI thread.
fn best(text: &str, answered: &Answers, all: &[Arc<dyn Source>], accept: fn(&str) -> bool) -> Vec<Item> {
    let outcome = engine::merge(text, answered.iter().flatten(), &Relevance, LIMIT);
    for e in &outcome.errors {
        crate::log!("settings, picking an item: {e}");
    }
    let mut items = outcome.items;
    items.retain(|i| accept(&i.id) && all.iter().any(|s| s.name() == i.source && s.resolve(&i.id).is_some()));
    items
}

/// Where the selection goes when later results come in: it follows the item
/// the user moved to; untouched, it stays on the top result.
fn keep_selected<S: PartialEq>(old: &[S], selected: Option<usize>, new: &[S]) -> Option<usize> {
    let moved_to = selected.filter(|&i| i > 0).and_then(|i| old.get(i));
    moved_to.and_then(|id| new.iter().position(|n| n == id)).or((!new.is_empty()).then_some(0))
}

impl Items {
    fn show(list: &mut ListState<Self>, items: Vec<Item>, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        let d = list.delegate_mut();
        let ids = |items: &[Item]| items.iter().map(|i| i.id.clone()).collect::<Vec<String>>();
        let at = keep_selected(&ids(&d.items), d.selected, &ids(&items));
        d.items = items;
        list.set_selected_index(at.map(|row| IndexPath::default().row(row)), window, cx);
        cx.notify();
    }
}

impl ListDelegate for Items {
    type Item = ListItem;

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.items.len()
    }

    fn perform_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<ListState<Self>>) -> Task<()> {
        // Stop the search in flight; its results would be stale.
        self.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let text = query.to_string();
        if text.is_empty() {
            self.items.clear();
            return Task::ready(());
        }
        let accept = self.accept;
        cx.spawn_in(window, async move |list, cx| {
            let bg = cx.background_executor().clone();
            // As in the bar: each source's quick provisional answer at
            // first, its real one once it comes.
            let all = sources::all(&crate::settings::load());
            let (mut answered, items) = bg
                .spawn({
                    let (all, text) = (all.clone(), text.clone());
                    async move {
                        let answered: Answers = all.iter().map(|s| s.provisional(&Query { text: text.clone(), limit: LIMIT }).map(Ok)).collect();
                        let items = best(&text, &answered, &all, accept);
                        (answered, items)
                    }
                })
                .await;
            if !items.is_empty() {
                let _ = list.update_in(cx, |list, window, cx| Self::show(list, items, window, cx));
            }
            bg.timer(DEBOUNCE).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let mut running: futures::stream::FuturesUnordered<_> = all
                .iter()
                .cloned()
                .enumerate()
                .map(|(i, src)| {
                    let (text, cancel) = (text.clone(), cancel.clone());
                    bg.spawn(async move { (i, src.search(&Query { text, limit: LIMIT }, &cancel)) })
                })
                .collect();
            while let Some((i, r)) = running.next().await {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                answered[i] = Some(r);
                let (all, text) = (all.clone(), text.clone());
                let items;
                (answered, items) = bg
                    .spawn(async move {
                        let items = best(&text, &answered, &all, accept);
                        (answered, items)
                    })
                    .await;
                let _ = list.update_in(cx, |list, window, cx| Self::show(list, items, window, cx));
            }
        })
    }

    fn render_item(&mut self, ix: IndexPath, _: &mut Window, cx: &mut Context<ListState<Self>>) -> Option<ListItem> {
        let item = self.items.get(ix.row)?;
        let row = h_flex().w_full().child(self.views.get(item.kind).row(item, cx));
        Some(ListItem::new(ix.row).h(px(48.)).rounded(cx.theme().radius).child(row))
    }

    fn render_empty(&mut self, _: &mut Window, _: &mut Context<ListState<Self>>) -> impl IntoElement {
        div()
    }

    fn set_selected_index(&mut self, ix: Option<IndexPath>, _: &mut Window, _: &mut Context<ListState<Self>>) {
        self.selected = ix.map(|i| i.row);
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        let Some(item) = self.selected.and_then(|i| self.items.get(i)) else { return };
        let saved = Saved { source: item.source.to_string(), id: item.id.clone(), title: item.title.clone() };
        finish(saved, &self.done, window, cx);
    }
}

// ---------------------------------------------------------- programs ----

/// Opens the program picker: the exe names of programs with a window now,
/// or any .exe through Browse….
pub fn pick_program(window: &mut Window, cx: &mut App, done: impl Fn(String, &mut Window, &mut App) + 'static) {
    let done: Done<String> = Rc::new(done);
    let all = programs(window_owners());
    let picked = done.clone();
    let browse = move || {
        let done = picked.clone();
        Button::new("browse").outline().label("Browse…").on_click(move |_, window, cx| {
            let done = done.clone();
            pick_path(false, window, cx, move |path, window, cx| {
                let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
                if name.to_lowercase().ends_with(".exe") {
                    finish(name, &done, window, cx);
                } else {
                    window.push_notification(Notification::error(format!("{name} isn't an .exe.")), cx);
                }
            });
        })
    };
    open(Programs { shown: all.clone(), all, selected: None, done }, "Search running programs", Some(Rc::new(browse)), window, cx);
}

struct Programs {
    all: Vec<String>,
    shown: Vec<String>,
    selected: Option<usize>,
    done: Done<String>,
}

impl ListDelegate for Programs {
    type Item = ListItem;

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.shown.len()
    }

    fn perform_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<ListState<Self>>) -> Task<()> {
        let q = query.to_lowercase();
        self.shown = self.all.iter().filter(|p| p.to_lowercase().contains(&q)).cloned().collect();
        // The list moves the selection itself right after this, by the rows
        // it had before; put it on the first match once that's done.
        let first = (!self.shown.is_empty()).then(IndexPath::default);
        cx.spawn_in(window, async move |list, cx| {
            let _ = list.update_in(cx, |list, window, cx| {
                list.set_selected_index(first, window, cx);
                cx.notify();
            });
        })
    }

    fn render_item(&mut self, ix: IndexPath, _: &mut Window, cx: &mut Context<ListState<Self>>) -> Option<ListItem> {
        let name = self.shown.get(ix.row)?.clone();
        let row = h_flex()
            .w_full()
            .gap_3()
            .items_center()
            .text_sm()
            .child(icon("app-window").size(px(16.)).text_color(cx.theme().muted_foreground))
            .child(div().flex_1().min_w_0().truncate().child(name));
        Some(ListItem::new(ix.row).h(px(36.)).rounded(cx.theme().radius).child(row))
    }

    fn render_empty(&mut self, _: &mut Window, _: &mut Context<ListState<Self>>) -> impl IntoElement {
        div()
    }

    fn set_selected_index(&mut self, ix: Option<IndexPath>, _: &mut Window, _: &mut Context<ListState<Self>>) {
        self.selected = ix.map(|i| i.row);
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        let Some(name) = self.selected.and_then(|i| self.shown.get(i)) else { return };
        finish(name.clone(), &self.done, window, cx);
    }
}

/// The exe names to offer: each once (ignoring case), sorted, without
/// Drawer itself and the processes we may not look into ("pid 123").
fn programs(exes: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = exes.into_iter().filter(|e| e.to_lowercase().ends_with(".exe") && !e.eq_ignore_ascii_case("drawer.exe")).collect();
    out.sort_by_key(|e| e.to_lowercase());
    out.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    out
}

/// The exe names of the processes that show a window the user can see:
/// visible, titled, and not cloaked (as suspended Store apps' windows are).
fn window_owners() -> Vec<String> {
    use std::collections::BTreeSet;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible};
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmGetWindowAttribute(hwnd: HWND, attr: u32, value: *mut std::ffi::c_void, size: u32) -> i32;
    }
    const DWMWA_CLOAKED: u32 = 14;
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> i32 {
        let pids = &mut *(lp as *mut BTreeSet<u32>);
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
        if IsWindowVisible(hwnd) != 0 && cloaked == 0 && GetWindowTextLengthW(hwnd) > 0 {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            pids.insert(pid);
        }
        1
    }
    let mut pids = BTreeSet::<u32>::new();
    unsafe { EnumWindows(Some(each), &mut pids as *mut _ as LPARAM) };
    pids.into_iter().map(crate::process_name).collect()
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{keep_selected, programs};

    #[test]
    fn programs_are_offered_once() {
        let exes = ["chrome.exe", "Zed.exe", "pid 4", "drawer.exe", "Chrome.exe", "AfterFX.exe"].map(String::from).to_vec();
        assert_eq!(programs(exes), ["AfterFX.exe", "chrome.exe", "Zed.exe"]);
    }

    #[test]
    fn selection_follows_only_a_moved_to_item() {
        assert_eq!(keep_selected(&["a", "b"], Some(0), &["c", "a"]), Some(0));
        assert_eq!(keep_selected(&["a", "b"], Some(1), &["c", "a", "b"]), Some(2));
        assert_eq!(keep_selected(&["a", "b"], Some(1), &["c"]), Some(0));
        assert_eq!(keep_selected(&["a"], Some(0), &[]), None);
        assert_eq!(keep_selected(&[], None, &["a"]), Some(0));
    }
}
