//! Popups that pick one thing from a searched list: an item (as the search
//! bar finds them) or a running program.

use super::fields::pick_path;
use crate::core::refs::ItemRef;
use crate::icons::icon;
use crate::search::engine;
use crate::search::rank::{Ranked, Relevance};
use crate::search::registry::Sources;
use crate::spotlight::sources;
use crate::spotlight::view::Views;
use crate::spotlight::views;
use crate::ui::list::{Change, List, Owner, Policy};
use gpui_kit::component::{button::Button, h_flex, input::Input, notification::Notification, v_flex, ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const LIMIT: usize = 50;
/// Of the results, from the best down, to see whether they're still there.
const LOOKED_UP: usize = 3 * LIMIT;

type Done<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

/// Closes the popup, then hands over what was picked: after the popup gave
/// the focus back, so `done` may move it.
fn finish<T: 'static>(picked: T, done: &Done<T>, window: &mut Window, cx: &mut App) {
    window.close_dialog(cx);
    let done = done.clone();
    window.defer(cx, move |window, cx| done(picked, window, cx));
}

/// The dialog owns focus and dismissal. Its rows and keys are the same as
/// in the search window, including stopping at the ends.
pub(super) struct Picker<D: Choices> {
    pub list: List<D::Row>,
    choices: D,
    _keys: Subscription,
    search: Option<Task<()>>,
}

pub(super) trait Choices: Sized + 'static {
    type Row: 'static;
    const POLICY: Policy = Policy::Stay;
    const EMPTY: &'static str = "";

    fn id(row: &Self::Row) -> &String;
    fn search(picker: &mut Picker<Self>, query: &str, window: &mut Window, cx: &mut Context<Picker<Self>>);
    fn row(&self, item: &Self::Row, row: Stateful<Div>, cx: &mut Context<Picker<Self>>) -> AnyElement;
    fn selected(&mut self) {}
    fn confirm(&mut self, _list: &List<Self::Row>, _window: &mut Window, _cx: &mut App) {}
}

impl<D: Choices> Owner for Picker<D> {
    type Row = D::Row;
    type Target = ();

    fn list(&mut self) -> &mut List<D::Row> {
        &mut self.list
    }

    fn query_changed(&mut self, _: bool, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.list.query(cx);
        D::search(self, query.trim(), window, cx);
        cx.notify();
    }

    fn row(&self, ix: usize, row: Stateful<Div>, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.list.rows().get(ix) else { return div().into_any_element() };
        // The ranking stays open after a click. Its keys need the input focused.
        let row = row.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default());
        self.choices.row(item, row, cx)
    }

    fn selected(&mut self, _: &mut Context<Self>) {
        self.choices.selected();
    }

    fn clicked(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.choices.confirm(&self.list, window, cx);
    }
}

impl<D: Choices> Render for Picker<D> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = Input::new(&self.list.input).prefix(icon("search").text_color(cx.theme().muted_foreground)).cleanable(true).p_0().appearance(false);
        let rows = self.list.view("choices", "search", D::EMPTY, cx);
        v_flex()
            .size_full()
            .child(div().px_2().border_b_1().border_color(cx.theme().border).child(input))
            .child(div().flex_1().min_h_0().child(rows))
            .children(self.list.warning().map(|e| crate::spotlight::chrome::message("triangle-alert", e.to_owned(), cx)))
    }
}

pub(super) fn open<D: Choices>(
    choices: D,
    rows: Vec<D::Row>,
    placeholder: &'static str,
    footer: Option<Rc<dyn Fn() -> Button>>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Picker<D>> {
    let picker = cx.new(|cx: &mut Context<Picker<D>>| {
        let mut list = List::new(D::POLICY, D::id, placeholder, window, cx);
        list.replace(rows, Change::Reset(None));
        let focus = list.input.focus_handle(cx);
        let weak = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |ev, window, cx| {
            if !focus.is_focused(window) {
                return;
            }
            let _ = weak.update(cx, |picker, cx| match ev.keystroke.key.as_str() {
                // Escape belongs to the dialog, even when the query has text.
                "escape" => {}
                "enter" => {
                    cx.stop_propagation();
                    picker.choices.confirm(&picker.list, window, cx);
                }
                key => picker.navigate(key, window, cx),
            });
        });
        Picker { choices, list, _keys: keys, search: None }
    });
    let list = picker.clone();
    let opening = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if opening.replace(false) {
            list.update(cx, |p, cx| p.list.focus(window, cx));
        }
        dialog
            .close_button(false)
            .w(px(560.))
            .p_2()
            .child(div().h(px(400.)).child(list.clone()))
            .when_some(footer.as_ref(), |d, footer| d.footer(h_flex().justify_end().child(footer())))
    });
    picker
}

// ------------------------------------------------------------- items ----

/// Opens the item picker. It offers what the search bar finds, as long as
/// its id passes `accept` and its source can bring it back by id (the tray
/// opens saved items that way).
pub fn pick_item(accept: fn(&str) -> bool, window: &mut Window, cx: &mut App, done: impl Fn(ItemRef, &mut Window, &mut App) + 'static) {
    let items = Items { views: views::standard(), accept, stale: false, enter: false, cancel: Arc::default(), done: Rc::new(done) };
    open(items, vec![], "Search apps, files and folders", None, window, cx);
}

struct Items {
    views: Views,
    accept: fn(&str) -> bool,
    /// The rows are still for the query before the one in the box.
    stale: bool,
    /// Enter was pressed meanwhile: pick the top result once it's there.
    enter: bool,
    cancel: Arc<AtomicBool>,
    done: Done<ItemRef>,
}

impl Drop for Items {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The best of what the sources answered so far that can be picked. Reads
/// the disk (`resolve`): off the UI thread.
fn best(text: &str, answered: &engine::Answers, all: &Sources, accept: fn(&str) -> bool, cancel: &AtomicBool) -> engine::Outcome {
    let looked = Cell::new(0);
    let outcome = engine::merge(text, answered.iter().flatten(), all, &Relevance, LIMIT, |i| {
        // Many may be gone, or on a drive that's slow to say so.
        if cancel.load(Ordering::Relaxed) || looked.get() >= LOOKED_UP || !accept(&i.id) {
            return false;
        }
        looked.set(looked.get() + 1);
        all.is_lasting(i)
    });
    if !outcome.errors.is_empty() {
        crate::log!("settings picker: {} search errors", outcome.errors.len());
    }
    outcome
}

impl Items {
    fn pick(&self, item: &Ranked, window: &mut Window, cx: &mut App) {
        let saved = ItemRef { source: item.source.to_string(), id: item.id.clone(), title: item.title.clone() };
        finish(saved, &self.done, window, cx);
    }
}

impl Choices for Items {
    type Row = Ranked;
    const POLICY: Policy = Policy::Follow;

    fn id(item: &Ranked) -> &String {
        &item.id
    }

    fn search(picker: &mut Picker<Self>, query: &str, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let d = &mut picker.choices;
        d.cancel.store(true, Ordering::Relaxed);
        picker.search = None;
        let cancel = Arc::new(AtomicBool::new(false));
        d.cancel = cancel.clone();
        d.enter = false;
        let text = query.to_string();
        d.stale = !text.is_empty();
        picker.list.follow();
        picker.list.input.update(cx, |input, cx| input.set_loading(d.stale, window, cx));
        if text.is_empty() {
            picker.list.replace(vec![], Change::Reset(None));
            return;
        }
        let accept = d.accept;
        picker.search = Some(cx.spawn_in(window, async move |list, cx| {
            let bg = cx.background_executor().clone();
            let all = bg.spawn(async { sources::all(&crate::settings::load()) }).await;
            let mut search = engine::Search::new(all.clone(), text.clone(), engine::candidates(LIMIT), cancel.clone(), bg.clone());
            // As in the bar: shown together, once every source has something.
            while let Some(p) = search.next().await {
                if !p.show {
                    continue;
                }
                let (all, text, answers, cancel_look) = (all.clone(), text.clone(), search.answers.clone(), cancel.clone());
                let (outcome, sure) = bg
                    .spawn(async move {
                        let outcome = best(&text, &answers, &all, accept, &cancel_look);
                        let sure = engine::sure(&outcome.items);
                        (outcome, sure)
                    })
                    .await;
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if outcome.items.is_empty() && !p.done {
                    continue; // keep the rows until there are others
                }
                let _ = list.update_in(cx, |picker, window, cx| {
                    let d = &mut picker.choices;
                    let change = if std::mem::take(&mut d.stale) { Change::Reset(None) } else { Change::Refresh };
                    let errors = outcome.says();
                    picker.list.results(outcome.items, &errors, change);
                    if p.done {
                        picker.list.input.update(cx, |input, cx| input.set_loading(false, window, cx));
                    }
                    cx.notify();
                    if (p.done || sure) && std::mem::take(&mut d.enter) {
                        if let Some(item) = picker.list.current() {
                            d.pick(item, window, cx);
                        }
                    }
                });
            }
        }));
    }

    fn row(&self, item: &Ranked, row: Stateful<Div>, cx: &mut Context<Picker<Self>>) -> AnyElement {
        row.child(h_flex().w_full().child(self.views.get(item.kind).row(item, cx))).into_any_element()
    }

    fn selected(&mut self) {
        self.enter = false;
    }

    fn confirm(&mut self, list: &List<Ranked>, window: &mut Window, cx: &mut App) {
        if self.stale && !list.moved() {
            self.enter = true;
        } else if let Some(item) = list.current() {
            self.pick(item, window, cx);
        }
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
                    window.push_notification(Notification::error(crate::base::redact::text(&format!("{name} isn't an .exe."))), cx);
                }
            });
        })
    };
    open(Programs { done }, all, "Search running programs", Some(Rc::new(browse)), window, cx);
}

struct Programs {
    done: Done<String>,
}

impl Choices for Programs {
    type Row = String;

    fn id(name: &String) -> &String {
        name
    }

    fn search(picker: &mut Picker<Self>, query: &str, _: &mut Window, _: &mut Context<Picker<Self>>) {
        let q = query.to_lowercase();
        let indices = picker.list.all().iter().enumerate().filter_map(|(i, name)| name.to_lowercase().contains(&q).then_some(i)).collect();
        picker.list.arrange(indices, Change::Reset(None));
    }

    fn row(&self, name: &String, row: Stateful<Div>, cx: &mut Context<Picker<Self>>) -> AnyElement {
        let content = h_flex()
            .w_full()
            .gap_3()
            .items_center()
            .text_sm()
            .child(icon("app-window").size(px(16.)).text_color(cx.theme().muted_foreground))
            .child(div().flex_1().min_w_0().truncate().child(name.clone()));
        row.h(px(36.)).child(content).into_any_element()
    }

    fn confirm(&mut self, list: &List<String>, window: &mut Window, cx: &mut App) {
        if let Some(name) = list.current() {
            finish(name.clone(), &self.done, window, cx);
        }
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
    use super::{best, programs, views, AtomicBool, Choices, Items, Rc, Sources, LOOKED_UP};
    use crate::search::fake::{item, Fake};
    use crate::search::item::Item;

    #[test]
    fn moving_the_selection_cancels_enter_while_results_are_pending() {
        let mut items = Items {
            views: views::standard(),
            accept: |_| true,
            stale: true,
            enter: true,
            cancel: Default::default(),
            done: Rc::new(|_, _, _| unreachable!()),
        };
        items.selected();
        assert!(!items.enter);
        assert!(items.stale);
    }

    /// All that were found are gone, but the last: it isn't looked for that far,
    /// nor at all once the search is another.
    #[test]
    fn only_so_many_are_looked_up() {
        let found = |n: usize| -> Vec<Item> { (0..n).map(|i| Item { source_rank: i, ..item("s", &format!("a{i:03}")) }).collect() };
        let there = |n: usize| found(n).pop().unwrap();
        let run = |n: usize, cancel: bool| best("a", &vec![Some(Ok(found(n)))], &Sources::new([Fake::new("s").has(vec![there(n)]).source()]), |_| true, &AtomicBool::new(cancel)).items.len();
        assert_eq!((run(LOOKED_UP, false), run(LOOKED_UP + 1, false), run(LOOKED_UP, true)), (1, 0, 0));
    }

    #[test]
    fn programs_are_offered_once() {
        let exes = ["chrome.exe", "Zed.exe", "pid 4", "drawer.exe", "Chrome.exe", "AfterFX.exe"].map(String::from).to_vec();
        assert_eq!(programs(exes), ["AfterFX.exe", "chrome.exe", "Zed.exe"]);
    }
}
