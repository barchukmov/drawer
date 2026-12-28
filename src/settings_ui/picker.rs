//! Popups that pick one thing from a searched list: an item (as the search
//! bar finds them) or a running program.

use super::fields::pick_path;
use crate::core::refs::ItemRef;
use crate::icons::icon;
use crate::base::notices::Problem;
use crate::core::commands::After;
use crate::search::rank::Ranked;
use crate::search::session::{Eligible, Session, Step};
use crate::spotlight::views;
use crate::ui::list::{Change, List, Owner, Policy};
use crate::ui::searching::{bottom, Bottom, Searcher};
use gpui_kit::component::{button::Button, h_flex, input::Input, notification::Notification, v_flex, ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;

const LIMIT: usize = 50;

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
    /// Enter, or a click on a row.
    fn confirm(_picker: &mut Picker<Self>, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {}
    /// What's under the rows: `warning` is why some may be missing.
    fn bottom(_picker: &Picker<Self>, warning: Option<String>, cx: &mut Context<Picker<Self>>) -> Option<AnyElement> {
        warning.map(|e| message(e, cx).into_any_element())
    }
}

fn message(warning: String, cx: &App) -> Div {
    crate::spotlight::chrome::message("triangle-alert", warning, cx)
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
        D::confirm(self, window, cx);
    }
}

impl<D: Choices> Render for Picker<D> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = Input::new(&self.list.input).prefix(icon("search").text_color(cx.theme().muted_foreground)).cleanable(true).p_0().appearance(false);
        let rows = self.list.view("choices", "search", D::EMPTY, cx);
        let bottom = D::bottom(self, self.list.warning().map(String::from), cx);
        v_flex()
            .size_full()
            .child(div().px_2().border_b_1().border_color(cx.theme().border).child(input))
            .child(div().flex_1().min_h_0().child(rows))
            .children(bottom)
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
                    D::confirm(picker, window, cx);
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
/// opens saved items that way). It's the same search as the bar's (`Session`),
/// and helps a source that couldn't answer the same way.
pub fn pick_item(accept: fn(&str) -> bool, window: &mut Window, cx: &mut App, done: impl Fn(ItemRef, &mut Window, &mut App) + 'static) {
    let items = Items { session: Session::new(LIMIT, Eligible::Lasting(accept)), done: Rc::new(done) };
    open(items, vec![], "Search apps, files and folders", None, window, cx);
}

struct Items {
    session: Session<()>,
    done: Done<ItemRef>,
}

impl Searcher for Picker<Items> {
    type Press = ();

    fn session(&mut self) -> &mut Session<()> {
        &mut self.choices.session
    }

    fn step(&mut self, Step { show, act }: Step<()>, window: &mut Window, cx: &mut Context<Self>) {
        let session = &self.choices.session;
        if let Some(show) = show {
            let change = if show.fresh { Change::Reset(None) } else { Change::Refresh };
            self.list.results(show.rows, &session.says(), change);
        }
        let searching = session.is_searching();
        self.list.input.update(cx, |input, cx| input.set_loading(searching, window, cx));
        cx.notify();
        if act.is_none() {
            return;
        }
        match self.list.current() {
            Some(item) => finish(ItemRef { source: item.source.to_string(), id: item.id.clone(), title: item.title.clone() }, &self.choices.done, window, cx),
            None => _ = self.mend(window, cx), // as the bar's
        }
    }

    fn mended(&mut self, result: Result<After, Problem>, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Ok(After::Stay) => {}
            Ok(_) => {
                let query = self.choices.session.query().to_string();
                self.search = self.find(query, window, cx);
            }
            Err(e) => window.push_notification(Notification::error(crate::base::redact::text(&e.text)), cx),
        }
    }
}

impl Choices for Items {
    type Row = Ranked;
    const POLICY: Policy = Policy::Follow;

    fn id(item: &Ranked) -> &String {
        &item.id
    }

    fn search(picker: &mut Picker<Self>, query: &str, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        picker.search = picker.find(query.to_string(), window, cx);
        if picker.choices.session.is_stale() {
            picker.list.follow();
        }
        picker.list.input.update(cx, |input, cx| input.set_loading(picker.choices.session.is_searching(), window, cx));
    }

    fn row(&self, item: &Ranked, row: Stateful<Div>, cx: &mut Context<Picker<Self>>) -> AnyElement {
        row.child(h_flex().w_full().child(views::row(item, cx))).into_any_element()
    }

    fn selected(&mut self) {
        self.session.chose();
    }

    fn confirm(picker: &mut Picker<Self>, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let step = picker.choices.session.enter((), picker.list.moved());
        picker.step(step, window, cx);
    }

    fn bottom(picker: &Picker<Self>, warning: Option<String>, cx: &mut Context<Picker<Self>>) -> Option<AnyElement> {
        let Bottom { says, fix, .. } = bottom(&picker.choices.session, None, warning, false);
        if says.is_none() && fix.is_none() {
            return None;
        }
        // Without rows, the list itself has the warning.
        let says = says.map(|e| message(e, cx).flex_1().min_w_0());
        Some(h_flex().w_full().justify_center().children(says).children(fix.map(|fix| picker.fix_button(fix, cx))).into_any_element())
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

    fn confirm(picker: &mut Picker<Self>, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if let Some(name) = picker.list.current() {
            finish(name.clone(), &picker.choices.done, window, cx);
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
    pids.into_iter().map(crate::platform::window::process_name).collect()
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::programs;

    #[test]
    fn programs_are_offered_once() {
        let exes = ["chrome.exe", "Zed.exe", "pid 4", "drawer.exe", "Chrome.exe", "AfterFX.exe"].map(String::from).to_vec();
        assert_eq!(programs(exes), ["AfterFX.exe", "chrome.exe", "Zed.exe"]);
    }
}
