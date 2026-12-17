//! The bar's window: the query box and the result list. It only wires the
//! layers together: `engine` (sources + ranker) finds and orders, `views`
//! draw.

use super::engine;
use super::item::{Item, Query};
use futures::StreamExt as _;
use super::rank::{Ranker, Relevance};
use super::source::Activation;
use super::view::Views;
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme as _, Sizable as _, Theme,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const WIDTH: f32 = 680.;
const BAR_H: f32 = 56.;
const ROW_H: f32 = 48.;
/// Rows shown before the list scrolls.
const MAX_ROWS: usize = 8;
/// Space around the list.
const LIST_PAD: f32 = 6.;
const LIMIT: usize = 50;
/// Wait for a pause in typing before searching.
const DEBOUNCE: Duration = Duration::from_millis(60);

struct Bar {
    input: Entity<InputState>,
    ranker: Arc<dyn Ranker>,
    views: Views,
    items: Vec<Item>,
    errors: Vec<String>,
    selected: usize,
    /// The expanded item's id.
    expanded: Option<String>,
    /// The query the shown results are for.
    shown_for: String,
    /// Some sources haven't answered yet.
    pending: bool,
    cancel: Arc<AtomicBool>,
    _search: Option<Task<()>>,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl Bar {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search apps, files and folders"));
        let subs = vec![
            cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::Change = ev {
                    this.query_changed(window, cx);
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.input.update(cx, |s, cx| {
                        s.focus(window, cx);
                        s.select_all(window, cx);
                    });
                } else {
                    // Clicked away or opened something: get out of the way.
                    this.expanded = None;
                    super::hide();
                    this.fit(window);
                }
            }),
        ];
        input.update(cx, |s, cx| s.focus(window, cx));
        Bar {
            input,
            ranker: Arc::new(Relevance),
            views: super::views::standard(),
            items: Vec::new(),
            errors: Vec::new(),
            selected: 0,
            expanded: None,
            shown_for: String::new(),
            pending: false,
            cancel: Arc::new(AtomicBool::new(false)),
            _search: None,
            scroll: ScrollHandle::new(),
            _subs: subs,
        }
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn query_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Stop the search in flight; its results would be stale.
        self.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let text = self.query(cx);
        if text.trim().is_empty() {
            self._search = None;
            self.show(text, engine::Outcome { items: Vec::new(), errors: Vec::new() }, false, window, cx);
            return;
        }
        let ranker = self.ranker.clone();
        self._search = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            // Each source on its own task; show results as each one answers.
            let sources = super::sources::all(&crate::settings::load());
            // A slot per source: its quick provisional answer at first, its
            // real one once it comes.
            let mut answered: Vec<Option<Result<Vec<Item>, String>>> = sources.iter().map(|s| s.provisional(&Query { text: text.clone(), limit: LIMIT }).map(Ok)).collect();
            if answered.iter().any(Option::is_some) {
                let outcome = engine::merge(&text, answered.iter().flatten(), ranker.as_ref(), LIMIT);
                let q = text.clone();
                let _ = this.update_in(cx, |this, window, cx| this.show(q, outcome, true, window, cx));
            }
            let mut running: futures::stream::FuturesUnordered<_> = sources
                .into_iter()
                .enumerate()
                .map(|(i, src)| {
                    let (q, cancel) = (text.clone(), cancel.clone());
                    cx.background_executor().spawn(async move { (i, src.search(&Query { text: q, limit: LIMIT }, &cancel)) })
                })
                .collect();
            while let Some((i, r)) = running.next().await {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                answered[i] = Some(r);
                let outcome = engine::merge(&text, answered.iter().flatten(), ranker.as_ref(), LIMIT);
                let pending = !running.is_empty();
                let q = text.clone();
                let _ = this.update_in(cx, |this, window, cx| this.show(q, outcome, pending, window, cx));
            }
        }));
    }

    fn show(&mut self, query: String, outcome: engine::Outcome, pending: bool, window: &mut Window, cx: &mut Context<Self>) {
        // A newer query may have finished first.
        if query != self.query(cx) {
            return;
        }
        for e in &outcome.errors {
            crate::log!("spotlight: {e}");
        }
        // Keep the selection on the same item when later results arrive.
        let keep = (query == self.shown_for).then(|| self.items.get(self.selected).map(|i| i.id.clone())).flatten();
        self.items = outcome.items;
        self.errors = outcome.errors;
        self.shown_for = query;
        self.pending = pending;
        self.selected = keep.and_then(|id| self.items.iter().position(|i| i.id == id)).unwrap_or(0);
        if let Some(id) = &self.expanded {
            if !self.items.iter().any(|i| &i.id == id) {
                self.expanded = None;
            }
        }
        self.scroll.scroll_to_item(self.selected);
        self.fit(window);
        cx.notify();
    }

    /// The list's height: rows (up to MAX_ROWS), plus an open detail.
    fn list_height(&self) -> f32 {
        let rows = self.items.len() + self.errors.len() + self.no_results() as usize;
        if rows == 0 {
            return 0.;
        }
        let detail = self.expanded_item().map_or(0., |it| f32::from(self.views.get(it.kind).detail_height()));
        rows.min(MAX_ROWS) as f32 * ROW_H + detail + LIST_PAD * 2.
    }

    fn no_results(&self) -> bool {
        self.items.is_empty() && self.errors.is_empty() && !self.pending && !self.shown_for.trim().is_empty()
    }

    fn expanded_item(&self) -> Option<&Item> {
        let id = self.expanded.as_ref()?;
        self.items.iter().find(|i| &i.id == id)
    }

    /// Sizes the window to the content; the top edge stays put.
    fn fit(&self, window: &mut Window) {
        let list = self.list_height();
        let h = BAR_H + if list > 0. { 1. + list } else { 0. };
        let want = size(px(WIDTH), px(h));
        if window.bounds().size != want {
            window.resize(want);
        }
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        self.selected = ix.min(self.items.len() - 1);
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn toggle_expanded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(self.selected) else { return };
        if self.views.get(item.kind).detail_height() == px(0.) {
            return;
        }
        self.expanded = if self.expanded.as_deref() == Some(&item.id) { None } else { Some(item.id.clone()) };
        self.fit(window);
        cx.notify();
    }

    fn activate(&mut self, how: Activation, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(self.selected).cloned() else { return };
        let sources = super::sources::all(&crate::settings::load());
        let Some(src) = sources.iter().find(|s| s.name() == item.source) else { return };
        match src.activate(&item, how) {
            Ok(()) => {
                super::history::record(&self.shown_for, &item.id);
                self.expanded = None;
                self.fit(window);
                super::hide();
            }
            Err(e) => {
                crate::log!("spotlight: {e}");
                self.errors = vec![e];
                self.fit(window);
                cx.notify();
            }
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let m = &ks.modifiers;
        let handled = match ks.key.as_str() {
            "down" => {
                self.select(self.selected + 1, cx);
                true
            }
            "up" => {
                self.select(self.selected.saturating_sub(1), cx);
                true
            }
            "pagedown" => {
                self.select(self.selected + MAX_ROWS, cx);
                true
            }
            "pageup" => {
                self.select(self.selected.saturating_sub(MAX_ROWS), cx);
                true
            }
            "enter" => {
                let how = match (m.control, m.shift) {
                    (true, true) => Activation::Admin,
                    (true, false) => Activation::Reveal,
                    _ => Activation::Open,
                };
                self.activate(how, window, cx);
                true
            }
            "tab" => {
                self.toggle_expanded(window, cx);
                true
            }
            "escape" => {
                // Like Spotlight: the first Esc clears, the next one closes.
                if self.query(cx).is_empty() {
                    super::hide();
                } else {
                    self.input.update(cx, |s, cx| s.set_value("", window, cx));
                    self.query_changed(window, cx);
                }
                true
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }

    fn render_row(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let view = self.views.get(item.kind);
        let selected = ix == self.selected;
        let expandable = view.detail_height() > px(0.);
        let expanded = self.expanded.as_deref() == Some(&item.id);
        let detail = if expanded { view.detail(item, cx) } else { None };
        let (sel_bg, hover_bg, muted) = (theme.accent, theme.accent.opacity(0.5), theme.muted_foreground);
        v_flex()
            .id(ix)
            .mx(px(LIST_PAD))
            .rounded(px(8.))
            .when(selected, |d| d.bg(sel_bg))
            .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.select(ix, cx);
                if ev.click_count() >= 2 {
                    this.activate(Activation::Open, window, cx);
                }
            }))
            .child(
                h_flex()
                    .h(px(ROW_H))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .child(view.row(item, cx))
                    .when(expandable, |d| {
                        d.child(
                            div()
                                .id(("expand", ix))
                                .p_1()
                                .rounded(px(4.))
                                .hover(|s| s.bg(gpui_kit::black().opacity(0.08)))
                                .child(super::views::icon(if expanded { "chevron-down" } else { "chevron-right" }).size(px(14.)).text_color(muted))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.select(ix, cx);
                                    this.toggle_expanded(window, cx);
                                    cx.stop_propagation();
                                })),
                        )
                    }),
            )
            .when_some(detail, |d, detail| d.child(div().h(view.detail_height()).px(px(42.)).pb_3().child(detail)))
    }

    fn message_row(&self, icon: &'static str, text: String, cx: &App) -> impl IntoElement {
        h_flex()
            .h(px(ROW_H))
            .mx(px(LIST_PAD))
            .px_3()
            .gap_3()
            .items_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(super::views::icon(icon).size(px(18.)))
            .child(div().flex_1().min_w_0().line_clamp(2).child(text))
    }
}

impl Render for Bar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list_h = self.list_height();
        let rows: Vec<_> = self.items.iter().enumerate().map(|(ix, item)| self.render_row(ix, item, cx).into_any_element()).collect();
        let messages: Vec<_> = self
            .errors
            .iter()
            .map(|e| self.message_row("triangle-alert", e.clone(), cx).into_any_element())
            .chain(self.no_results().then(|| self.message_row("search", "No results".into(), cx).into_any_element()))
            .collect();
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(px(12.))
            .overflow_hidden()
            .capture_key_down(cx.listener(Self::on_key))
            .child(
                h_flex()
                    .h(px(BAR_H))
                    .flex_shrink_0()
                    .px_4()
                    .gap_3()
                    .items_center()
                    .child(super::views::icon("search").size(px(20.)).text_color(theme.muted_foreground))
                    .child(Input::new(&self.input).appearance(false).large().flex_1()),
            )
            .when(list_h > 0., |d| {
                d.child(div().h(px(1.)).flex_shrink_0().bg(theme.border)).child(
                    div()
                        .id("results")
                        .h(px(list_h))
                        .py(px(LIST_PAD))
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .children(messages)
                        .children(rows),
                )
            })
    }
}

/// `drawer.exe --spotlight [--show]`: runs the bar until the tray closes it.
pub fn run(show: bool) {
    if !super::find().is_null() {
        return; // already running
    }
    // Read the installed apps now, so they're ready by the first search.
    super::sources::apps::prewarm();
    application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        init(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(WIDTH), px(BAR_H)), cx))),
            titlebar: Some(TitlebarOptions { title: Some(super::TITLE.into()), appears_transparent: true, traffic_light_position: None }),
            kind: WindowKind::PopUp,
            focus: show,
            show,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        open_window(options, cx, move |window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
            window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
            cx.new(|cx| Bar::new(window, cx))
        })
        .detach_and_log_err(cx);
        if show {
            // Place it once the window exists.
            cx.spawn(async move |_| {
                for _ in 0..50 {
                    let h = super::find();
                    if !h.is_null() {
                        super::show(h);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
            .detach();
        }
    });
}
