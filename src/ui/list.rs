//! Searchable rows shared by the search window and settings dialogs.
//! A feature supplies row content, actions and any preview. The list owns
//! the input, visible order, cursor, scrolling and transient menu.
pub(super) mod model;
use crate::base::notices::Problem;
use crate::core::commands::{Meta, Offer};
pub use crate::core::cursor::Policy;
use crate::core::refs::Place;
use crate::spotlight::{chrome, keys};
use gpui_kit::component::{
    h_flex,
    input::{InputEvent, InputState},
    tooltip::Tooltip,
    v_flex, ActiveTheme as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
pub use model::Change;
use model::Model;
use std::sync::Arc;

const MENU_W: f32 = 240.;
const MENU_ROW: f32 = 30.;

pub struct List<R, T = ()> {
    pub input: Entity<InputState>,
    model: Model<R, T>,
    scroll: UniformListScrollHandle,
    at: Point<Pixels>,
    _changes: Subscription,
}

impl<R: 'static, T: 'static> List<R, T> {
    pub fn new<O: Owner<Row = R, Target = T>>(policy: Policy, id: fn(&R) -> &String, placeholder: &'static str, window: &mut Window, cx: &mut Context<O>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let changes = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::Change = ev {
                this.query_changed(false, window, cx);
            }
        });
        Self { input, model: Model::new(policy, id), scroll: UniformListScrollHandle::new(), at: Default::default(), _changes: changes }
    }

    pub fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    /// The History lets Delete edit a nonempty query before consulting
    /// bindings. Search has its own Delete commands.
    pub fn binding(&self, place: Place, ks: &Keystroke, cx: &App) -> Option<Result<Arc<Meta>, Problem>> {
        let m = &ks.modifiers;
        if place != Place::Search && ks.key == "delete" && !m.modified() && !self.input.read(cx).value().is_empty() {
            return None;
        }
        let h = crate::bindings::pressed(&ks.key, m.control, m.alt, m.shift, m.platform)?;
        keys::pressed(place, h).map(|command| command.map(|c| c.meta))
    }

    /// A single click leaves focus in the filter. A double click copies.
    pub fn history_click(&self, ev: &ClickEvent, copy: &str, window: &mut Window, cx: &mut App) -> Option<Arc<Meta>> {
        if ev.click_count() >= 2 {
            keys::meta(copy)
        } else {
            self.focus(window, cx);
            None
        }
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.replace(vec![], Change::Reset(None));
    }

    pub fn rows(&self) -> &Model<R, T> {
        &self.model
    }

    pub fn all(&self) -> &[R] {
        &self.model.all
    }

    pub fn current(&self) -> Option<&R> {
        self.model.current()
    }

    pub fn index(&self) -> Option<usize> {
        self.model.cursor.index()
    }

    pub fn follow(&mut self) {
        self.model.cursor.follow();
    }

    pub fn hover(&mut self, id: Option<&String>) -> bool {
        self.model.menu.is_none() && self.model.cursor.hover(id)
    }

    pub fn hovered(&self) -> Option<&String> {
        self.model.cursor.hovered()
    }

    pub fn read_error(&self) -> Option<&str> {
        self.model.read_error.as_deref()
    }

    /// Some sources can return both usable rows and a read failure.
    pub fn warn(&mut self, error: &str) {
        self.model.read_error = Some(crate::base::redact::text(error));
    }

    /// An incremental search can return useful results from other sources.
    pub fn results(&mut self, rows: Vec<R>, errors: &[String], change: Change) {
        self.replace(rows, change);
        if !errors.is_empty() {
            self.warn(&errors.join(" · "));
        }
    }

    /// Empty views already carry the error in place of their empty message.
    pub fn warning(&self) -> Option<&str> {
        self.read_error().filter(|_| self.current().is_some())
    }

    pub fn moved(&self) -> bool {
        self.model.cursor.moved()
    }

    pub fn read(&mut self, result: Result<Vec<R>, String>, change: Change, filter: impl FnOnce(&[R]) -> Vec<usize>) {
        self.model.read(result.map_err(|e| crate::base::redact::text(&e)), change, filter);
        self.reveal();
    }

    pub fn replace(&mut self, rows: Vec<R>, change: Change) {
        self.read(Ok(rows), change, |all| (0..all.len()).collect());
    }

    pub fn arrange(&mut self, visible: Vec<usize>, change: Change) {
        self.model.arrange(visible, change);
        self.reveal();
    }

    /// A local change to the source and its filtered order, published together.
    pub fn edit(&mut self, update: impl FnOnce(&mut Vec<R>) -> Vec<usize>) {
        let visible = update(&mut self.model.all);
        self.arrange(visible, Change::Refresh);
    }

    pub fn reorder(&mut self, order: impl FnOnce(&mut Vec<R>)) {
        order(&mut self.model.all);
        self.arrange((0..self.all().len()).collect(), Change::Reorder);
    }

    fn reveal(&self) {
        if let Some(ix) = self.index() {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    pub fn close_menu(&mut self) {
        self.model.menu = None;
    }

    pub fn menu_height(&self) -> f32 {
        self.model.menu.as_ref().map_or(0., |m| m.offers.len() as f32 * MENU_ROW + 10. + 16.)
    }

    pub fn view<O: Owner<Row = R, Target = T>>(&self, name: &'static str, icon: &'static str, empty: &str, cx: &mut Context<O>) -> AnyElement {
        if let Some(text) = self.model.empty(empty) {
            if text.is_empty() {
                return div().into_any_element();
            }
            let icon = if self.read_error().is_some() { "triangle-alert" } else { icon };
            return chrome::message(icon, text.to_owned(), cx).into_any_element();
        }
        let owner = cx.weak_entity();
        let list = uniform_list(name, self.model.len(), move |range, _, cx| owner.update(cx, |this, cx| range.map(|ix| this.draw(ix, cx)).collect()).unwrap_or_default())
            .track_scroll(&self.scroll)
            .size_full();
        div().size_full().py(px(chrome::LIST_PAD)).child(list).into_any_element()
    }

    /// The menu, over everything: a click elsewhere only closes it.
    pub fn menu_layer<O: Owner<Row = R, Target = T>>(&self, cx: &mut Context<O>) -> Option<AnyElement> {
        let menu = self.model.menu.as_ref()?;
        let theme = cx.theme();
        let (muted, accent) = (theme.muted_foreground, theme.accent);
        let entries: Vec<_> = menu
            .offers
            .iter()
            .enumerate()
            .map(|(n, offer)| {
                h_flex()
                    .id(("menu", n))
                    .h(px(MENU_ROW))
                    .px_2()
                    .gap_2()
                    .rounded(px(6.))
                    .when(menu.on == Some(n), |d| d.bg(accent))
                    .hover(move |s| s.bg(accent))
                    .child(crate::icons::icon(crate::icons::bundled(&offer.meta.icon)).size(px(15.)).text_color(muted))
                    .child(div().flex_1().child(offer.label().to_string()))
                    .children(keys::hint(&offer.meta.id).map(|k| div().text_xs().text_color(muted).child(k)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.choose_offer(n, window, cx)))
                    .into_any_element()
            })
            .collect();
        let list = v_flex()
            .w(px(MENU_W))
            .p_1()
            .text_sm()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded(px(8.))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(entries);
        let close = |this: &mut O, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<O>| {
            this.list().close_menu();
            cx.notify();
            cx.stop_propagation();
        };
        Some(
            deferred(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, cx.listener(close))
                    .on_mouse_down(MouseButton::Right, cx.listener(close))
                    .child(anchored().position(self.at).snap_to_window_with_margin(px(8.)).child(list)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

/// Hooks for the things that belong to a feature. A menu carries the target
/// as drawn, so a command can be checked against the current row on use.
pub trait Owner: Sized + 'static {
    type Row: 'static;
    type Target: 'static;

    fn list(&mut self) -> &mut List<Self::Row, Self::Target>;
    fn query_changed(&mut self, cleared: bool, window: &mut Window, cx: &mut Context<Self>);
    fn row(&self, ix: usize, row: Stateful<Div>, cx: &mut Context<Self>) -> AnyElement;
    fn selected(&mut self, _cx: &mut Context<Self>) {}
    fn clicked(&mut self, ev: &ClickEvent, window: &mut Window, cx: &mut Context<Self>);

    fn menu(&self) -> Option<(Self::Target, Vec<Offer>)> {
        None
    }
    fn pick(&mut self, _target: Self::Target, _shown: &Offer, _window: &mut Window, _cx: &mut Context<Self>) {}

    fn draw(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let list = self.list();
        let Some(id) = list.model.cursor.rows().get(ix).cloned() else { return div().into_any_element() };
        let right = id.clone();
        let row = chrome::row(list.index() == Some(ix), cx)
            .id(ix)
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                if this.select(&id, cx) {
                    this.clicked(ev, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    this.open_menu(&right, ev.position, cx);
                    cx.stop_propagation();
                }),
            );
        // As wide as the list, whatever is in it.
        div().w_full().child(self.row(ix, row, cx)).into_any_element()
    }

    fn select(&mut self, id: &String, cx: &mut Context<Self>) -> bool {
        if !self.list().model.cursor.select(id) {
            return false;
        }
        self.list().reveal();
        self.selected(cx);
        cx.notify();
        true
    }

    /// After feature shortcuts and recall. A popup handles Escape in the
    /// dialog itself instead of clearing the query.
    fn navigate(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if key == "escape" {
            if self.list().input.read(cx).value().is_empty() {
                crate::spotlight::hide();
            } else {
                self.list().input.update(cx, |s, cx| s.set_value("", window, cx));
                self.query_changed(true, window, cx);
            }
        } else if let Some(moved) = self.list().model.navigate(key) {
            if moved {
                self.list().reveal();
                self.selected(cx);
                cx.notify();
            }
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn open_menu(&mut self, id: &String, at: Point<Pixels>, cx: &mut Context<Self>) {
        if self.select(id, cx) {
            if let Some((target, offers)) = self.menu() {
                self.list().model.open_menu(target, offers);
                self.list().at = at;
            }
        }
    }

    fn choose_offer(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.list().model.menu.take() else { return };
        cx.notify();
        if let Some(shown) = menu.offers.get(n) {
            self.pick(menu.target, shown, window, cx);
        }
    }

    /// Before shortcuts. An unrelated key dismisses the popup and continues
    /// through the normal command or text-input path.
    fn menu_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = &mut self.list().model.menu else { return false };
        match ks.key.as_str() {
            "up" | "down" => menu.step(ks.key == "down"),
            "enter" if picks_entry(ks) => {
                if let Some(n) = menu.on {
                    self.choose_offer(n, window, cx);
                }
            }
            "escape" => self.list().close_menu(),
            _ => {
                self.list().close_menu();
                cx.notify();
                return false;
            }
        }
        cx.notify();
        cx.stop_propagation();
        true
    }
}

/// Whether a key does what the open menu's entry says: Enter alone. Ctrl+Enter
/// and Ctrl+Shift+Enter have commands of their own.
fn picks_entry(ks: &Keystroke) -> bool {
    ks.key == "enter" && !ks.modifiers.modified()
}

/// Preview tools are a subset of the same offers as the row menu.
pub fn toolbar<T: Clone + 'static, O: Owner<Target = T>>(target: &T, offers: Vec<Offer>, omit: &[&str], appearance: impl Fn(&Offer) -> (bool, &str), cx: &mut Context<O>) -> Div {
    let theme = cx.theme();
    let (accent, muted) = (theme.primary, theme.muted_foreground);
    let tools = offers.into_iter().filter(|o| !omit.contains(&o.meta.id.as_str())).map(|offer| {
        let (on, sign) = appearance(&offer);
        let tip = SharedString::from(keys::tip(offer.label(), &offer.meta.id));
        let target = target.clone();
        div()
            .id(SharedString::from(offer.meta.id.clone()))
            .p_1p5()
            .rounded(px(6.))
            .when(on, |d| d.bg(accent.opacity(0.18)))
            .hover(|s| s.bg(accent.opacity(0.12)))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(crate::icons::icon(sign).size(px(16.)).text_color(if on { accent } else { muted }))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.pick(target.clone(), &offer, window, cx)))
    });
    h_flex().gap_1().flex_shrink_0().children(tools)
}

#[cfg(test)]
mod tests {
    use super::picks_entry;

    #[test]
    fn only_enter_alone_picks_a_menu_s_entry() {
        let picks = |key: &'static str| picks_entry(&gpui_kit::Keystroke::parse(key).unwrap());
        assert!(picks("enter"));
        for key in ["ctrl-enter", "ctrl-shift-enter", "shift-enter", "alt-enter", "down"] {
            assert!(!picks(key), "{key}");
        }
    }
}
