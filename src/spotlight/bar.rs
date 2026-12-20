//! The bar's window: the query box and the result list. It only wires the
//! layers together: `engine` (sources + ranker) finds and orders, `views`
//! draw.

use super::bias;
use super::engine;
use crate::bindings::{self, Binding, Recorded, Where};
use crate::settings::{describe, Hotkey};
use super::item::Item;
use super::keys::{self, Command};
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
/// Group name of a result row, so its buttons can show on hover.
const ROW_GROUP: &str = "result-row";

/// The folder a result's "favorite folder" means: a folder itself, or a
/// file's parent. None for things that aren't files.
fn folder_of(item: &Item) -> Option<String> {
    let hit = item.data::<super::sources::everything::FileHit>()?;
    let dir = if hit.is_dir { Some(hit.path.as_path()) } else { hit.path.parent() };
    dir.map(|d| d.display().to_string())
}

struct Bar {
    input: Entity<InputState>,
    ranker: Arc<dyn Ranker>,
    views: Views,
    items: Vec<Item>,
    errors: Vec<String>,
    selected: usize,
    /// The user moved the selection (keys, click, a row's button) since the
    /// query last changed. Until then it stays on the top result as later
    /// results merge in; after, it follows the item they picked.
    moved: bool,
    /// The expanded item's id.
    expanded: Option<String>,
    /// The query the shown results are for.
    shown_for: String,
    /// Some sources haven't answered yet.
    pending: bool,
    /// Results for the query in the box, waiting for the slower sources.
    held: Option<engine::Outcome>,
    /// Enter was pressed before the results for the query were shown.
    enter: Option<Activation>,
    cancel: Arc<AtomicBool>,
    _search: Option<Task<()>>,
    scroll: ScrollHandle,
    /// Typing a nickname for this item; the query to go back to.
    naming: Option<(Item, String)>,
    /// Recording a shortcut for this item. The keys go to `focus`
    /// (the window), not the query box.
    recording: Option<Item>,
    focus: FocusHandle,
    /// The shortcuts, read again whenever the bar shows.
    bindings: Vec<Binding>,
    /// A line about what just happened (a shortcut set or moved).
    notice: Option<String>,
    /// Going through recent searches with Up and Down, as in a shell.
    browsing: Option<Recall>,
    /// Where browsing was left without typing since: Up goes on from there.
    left: Option<Recall>,
    /// Where the mouse was last seen over a result.
    pointer: Option<Point<Pixels>>,
    _subs: Vec<Subscription>,
}

/// A recent search in the box, recalled with Up.
#[derive(Clone)]
struct Recall {
    /// Its place among the recent searches, newest 0.
    at: usize,
    text: String,
    /// What was in the box before; Down past the newest brings it back.
    draft: String,
}

impl Bar {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search apps, files and folders"));
        let bar = cx.weak_entity();
        let own = window.window_handle();
        let subs = vec![
            // Before the key bindings of gpui-kit's widgets, which would take
            // some of ours (Tab moves the focus).
            cx.intercept_keystrokes(move |ev, window, cx| {
                // The clipboard history's window is in this process too.
                if window.window_handle() == own {
                    let _ = bar.update(cx, |this, cx| this.on_key(&ev.keystroke, window, cx));
                }
            }),
            cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::Change = ev {
                    if this.naming.is_some() {
                        cx.notify(); // typing a nickname, not a search
                    } else {
                        // Typed: browsing ends, and next time starts from the newest.
                        let value = this.query(cx);
                        if [&this.browsing, &this.left].iter().any(|r| r.as_ref().is_some_and(|r| r.text != value)) {
                            (this.browsing, this.left) = (None, None);
                        }
                        this.query_changed(window, cx);
                    }
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                (this.browsing, this.left) = (None, None);
                if window.is_window_active() {
                    this.read_shortcuts();
                    this.input.update(cx, |s, cx| {
                        s.focus(window, cx);
                        s.select_all(window, cx);
                    });
                } else {
                    // Clicked away or opened something: get out of the way.
                    this.expanded = None;
                    this.notice = None;
                    this.enter = None;
                    this.finish_recording(None, false, window, cx);
                    if let Some((_, query)) = this.naming.take() {
                        this.input.update(cx, |s, cx| s.set_value(query, window, cx));
                    }
                    super::hide();
                    this.fit(window);
                }
            }),
        ];
        input.update(cx, |s, cx| s.focus(window, cx));
        let mut bar = Bar {
            input,
            ranker: Arc::new(Relevance),
            views: super::views::standard(),
            items: Vec::new(),
            errors: Vec::new(),
            selected: 0,
            moved: false,
            expanded: None,
            shown_for: String::new(),
            pending: false,
            held: None,
            enter: None,
            cancel: Arc::new(AtomicBool::new(false)),
            _search: None,
            scroll: ScrollHandle::new(),
            naming: None,
            recording: None,
            focus: cx.focus_handle(),
            bindings: Vec::new(),
            notice: None,
            browsing: None,
            left: None,
            pointer: None,
            _subs: subs,
        };
        bar.read_shortcuts();
        bar
    }

    fn read_shortcuts(&mut self) {
        self.bindings = super::read_shortcuts();
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Up and Down while browsing recent searches, or Up on the first result
    /// to start. Whether the key was taken.
    fn browse(&mut self, up: bool, ctrl: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(mut r) = self.browsing.clone() else {
            if !up || ctrl || self.selected > 0 {
                return false;
            }
            let recent = super::recent::list();
            let r = match self.left.take() {
                Some(r) if r.at + 1 < recent.len() => Recall { at: r.at + 1, text: recent[r.at + 1].clone(), draft: r.draft },
                Some(r) => r, // the oldest already
                None => match recent.first() {
                    Some(text) => Recall { at: 0, text: text.clone(), draft: self.query(cx) },
                    None => return false,
                },
            };
            self.recall(r, window, cx);
            return true;
        };
        if ctrl {
            // Down into the results.
            if !up {
                self.left = self.browsing.take();
            }
            return !up;
        }
        let recent = super::recent::list();
        if up {
            match recent.get(r.at + 1) {
                Some(text) => (r.at, r.text) = (r.at + 1, text.clone()),
                None => return true,
            }
        } else if r.at == 0 || recent.is_empty() {
            // Past the newest: what was typed.
            self.browsing = None;
            self.set_query(r.draft, window, cx);
            return true;
        } else {
            r.at = (r.at - 1).min(recent.len() - 1);
            r.text = recent[r.at].clone();
        }
        self.recall(r, window, cx);
        true
    }

    fn recall(&mut self, r: Recall, window: &mut Window, cx: &mut Context<Self>) {
        let text = r.text.clone();
        self.browsing = Some(r);
        self.set_query(text, window, cx);
    }

    fn set_query(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.set_value(text, window, cx));
        self.query_changed(window, cx);
    }

    /// The mouse went over a result: it's about the results now.
    fn stop_browsing(&mut self) {
        if let Some(r) = self.browsing.take() {
            self.left = Some(r);
        }
    }

    fn query_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Stop the search in flight; its results would be stale.
        self.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.held = None;
        self.enter = None;
        let text = self.query(cx);
        if text != self.shown_for {
            self.moved = false;
            self.notice = None;
        }
        if text.trim().is_empty() {
            self._search = None;
            self.show(text, engine::Outcome { items: Vec::new(), errors: Vec::new() }, false, window, cx);
            return;
        }
        let ranker = self.ranker.clone();
        self._search = Some(cx.spawn_in(window, async move |this, cx| {
            let sources = super::sources::all(&crate::settings::load());
            let mut search = engine::Search::new(sources, text.clone(), LIMIT, cancel, cx.background_executor().clone());
            while let Some(p) = search.next().await {
                if !p.show && !p.quick {
                    continue;
                }
                let outcome = engine::merge(&text, search.answers.iter().flatten(), ranker.as_ref(), LIMIT);
                let q = text.clone();
                let _ = this.update_in(cx, |this, window, cx| this.arrived(q, outcome, p, window, cx));
            }
        }));
    }

    /// Results came in: shows them, or holds them until the slower sources
    /// answer. Enter pressed meanwhile opens the top one once it's certain.
    fn arrived(&mut self, query: String, outcome: engine::Outcome, p: engine::Progress, window: &mut Window, cx: &mut Context<Self>) {
        if query != self.query(cx) {
            return;
        }
        if p.replaces(&outcome) {
            self.held = None;
            self.show(query, outcome, !p.done, window, cx);
            if p.done || engine::sure(&self.shown_for, &self.items) {
                if let Some(how) = self.enter.take() {
                    self.activate(how, window, cx);
                }
            }
        } else {
            self.held = Some(outcome);
            self.open_held(window, cx);
        }
    }

    /// Opens the top held result if Enter was pressed and it's plainly what
    /// was typed.
    fn open_held(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if !self.held.as_ref().is_some_and(|o| engine::sure(&query, &o.items)) {
            return;
        }
        let Some(how) = self.enter.take() else { return };
        if let Some(outcome) = self.held.take() {
            self.show(query, outcome, true, window, cx);
            self.activate(how, window, cx);
        }
    }

    /// Enter: the rows shown may still be for the query before this one, so
    /// then it waits for the right ones.
    fn enter(&mut self, how: Activation, window: &mut Window, cx: &mut Context<Self>) {
        if self.query(cx) == self.shown_for {
            self.activate(how, window, cx);
        } else {
            self.enter = Some(how);
            self.open_held(window, cx);
        }
    }

    fn show(&mut self, query: String, outcome: engine::Outcome, pending: bool, window: &mut Window, cx: &mut Context<Self>) {
        // A newer query may have finished first.
        if query != self.query(cx) {
            return;
        }
        for e in &outcome.errors {
            crate::log!("spotlight: {e}");
        }
        // Later results for the same query: keep the selection on the item
        // the user moved to; otherwise the top result stays selected.
        let keep = (self.moved && query == self.shown_for).then(|| self.items.get(self.selected).map(|i| i.id.clone())).flatten();
        if query != self.shown_for {
            self.moved = false; // it was in the rows this replaces
        }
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
        let rows = self.items.len() + self.errors.len() + self.notice.is_some() as usize + self.no_results() as usize;
        if rows == 0 {
            return 0.;
        }
        let detail = self.expanded_item().map_or(0., |it| f32::from(self.views.get(it.kind).detail_height()));
        rows.min(MAX_ROWS) as f32 * ROW_H + detail + LIST_PAD * 2.
    }

    fn no_results(&self) -> bool {
        self.items.is_empty() && self.errors.is_empty() && self.notice.is_none() && !self.pending && !self.shown_for.trim().is_empty()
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
        self.moved = true;
        self.enter = None;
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
                super::recent::remember(&self.shown_for);
                (self.browsing, self.left) = (None, None);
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

    /// Orders the shown results again (after the bias changed), keeping the
    /// selection on the same item.
    fn rerank(&mut self, cx: &mut Context<Self>) {
        let keep = self.items.get(self.selected).map(|i| i.id.clone());
        self.ranker.rank(&self.shown_for, &mut self.items);
        self.selected = keep.and_then(|id| self.items.iter().position(|i| i.id == id)).unwrap_or(0);
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn bias_action(&mut self, ix: usize, action: Command, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(ix).cloned() else { return };
        self.selected = ix;
        self.moved = true;
        let saved = bias::Saved { source: item.source.to_string(), id: item.id.clone(), title: item.title.clone() };
        let done = match action {
            Command::Pin => bias::update(|b| b.toggle_pin(saved)),
            Command::Bury => bias::update(|b| b.toggle_buried(saved)),
            Command::FavoriteFolder => match folder_of(&item) {
                Some(f) => bias::update(|b| b.toggle_favorite_folder(&f)),
                None => Err(format!("{} isn't in a folder.", item.title)),
            },
            Command::ResetRank => {
                super::history::reset(&item.id);
                Ok(())
            }
            Command::Shortcut => {
                self.start_recording(item, window, cx);
                return;
            }
            Command::Nickname => {
                // The query box takes the nickname; Enter saves, Esc cancels.
                let query = self.query(cx);
                let current = bias::current().nicks_of(&item.id).next().unwrap_or_default().to_string();
                self.naming = Some((item, query));
                self.input.update(cx, |s, cx| {
                    s.set_value(current, window, cx);
                    s.focus(window, cx);
                    s.select_all(window, cx);
                });
                cx.notify();
                return;
            }
            // Not about the bias.
            _ => return,
        };
        match done {
            Ok(()) => {
                self.errors.clear();
                self.fit(window);
                self.rerank(cx);
            }
            Err(e) => self.show_error(e, window, cx),
        }
    }

    /// Starts recording a shortcut for `item`: the next key combination is
    /// its shortcut. The tray's shortcuts pause meanwhile, so it reaches us.
    fn start_recording(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        // Only items the tray can find again by id can be opened by a shortcut.
        let sources = super::sources::all(&crate::settings::load());
        if !sources.iter().find(|s| s.name() == item.source).is_some_and(|s| s.resolve(&item.id).is_some()) {
            return self.show_error(format!("{} can't have a shortcut.", item.title), window, cx);
        }
        self.recording = Some(item);
        self.errors.clear();
        self.notice = None;
        window.focus(&self.focus, cx);
        crate::tell_tray(crate::WM_PAUSE_HOTKEYS, crate::PAUSE_FOR_BAR);
        self.fit(window);
        cx.notify();
    }

    /// Ends recording. `change`: set the item's shortcut to `hotkey`, or
    /// remove it (None). A combination another item had moves to this one.
    fn finish_recording(&mut self, hotkey: Option<Hotkey>, change: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.recording.take() else { return };
        if change {
            if let Some(h) = hotkey {
                if let Err(e) = bindings::check_free(h) {
                    self.recording = Some(item); // try another combination
                    return self.show_error(e, window, cx);
                }
            }
            let mut s = crate::settings::load();
            let saved = bias::Saved { source: item.source.to_string(), id: item.id.clone(), title: item.title.clone() };
            let bound = match hotkey {
                Some(h) => s.bind(h, saved),
                None => {
                    s.unbind(&saved);
                    Ok(None)
                }
            };
            match bound.and_then(|taken| crate::settings::save(&s).map(|()| taken).map_err(|e| format!("Saving the shortcut failed: {e}"))) {
                Ok(taken) => {
                    self.errors.clear();
                    self.notice = Some(match (hotkey, taken) {
                        (Some(h), Some(old)) => format!("{} now opens {} (it was {}'s).", describe(h), item.title, old.title),
                        (Some(h), None) => format!("{} now opens {}.", describe(h), item.title),
                        (None, _) => format!("{} has no shortcut now.", item.title),
                    });
                    self.read_shortcuts();
                    crate::tell_tray(crate::WM_RELOAD_SETTINGS, 0);
                }
                Err(e) => self.errors = vec![e],
            }
        }
        // After the reload, so the tray registers the new set.
        crate::tell_tray(crate::WM_PAUSE_HOTKEYS, 0);
        self.input.update(cx, |s, cx| s.focus(window, cx));
        self.fit(window);
        cx.notify();
    }

    fn show_error(&mut self, e: String, window: &mut Window, cx: &mut Context<Self>) {
        crate::log!("spotlight: {e}");
        self.errors = vec![e];
        self.fit(window);
        cx.notify();
    }

    /// Ends nickname typing: saves it (if `save`) and brings the query back.
    fn finish_naming(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((item, query)) = self.naming.take() else { return };
        let mut result = Ok(());
        if save {
            let nick = self.query(cx);
            let saved = bias::Saved { source: item.source.to_string(), id: item.id.clone(), title: item.title.clone() };
            let mut named = Ok(());
            let saving = bias::update(|b| {
                if nick.trim().is_empty() {
                    // An empty name removes the item's nicknames.
                    b.nicks.retain(|n| n.item.id != saved.id);
                } else {
                    named = b.set_nick(&nick, saved);
                }
            });
            result = saving.and(named);
        }
        self.input.update(cx, |s, cx| s.set_value(query, window, cx));
        match result {
            Ok(()) => self.rerank(cx),
            Err(e) => self.show_error(e, window, cx),
        }
    }

    /// Does what one of the bar's shortcuts is for, to the selected result.
    fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Open => self.enter(Activation::Open, window, cx),
            Command::Reveal => self.enter(Activation::Reveal, window, cx),
            Command::Admin => self.enter(Activation::Admin, window, cx),
            Command::Details => self.toggle_expanded(window, cx),
            _ if self.items.is_empty() => {}
            _ => self.bias_action(self.selected, command, window, cx),
        }
    }

    fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ks.modifiers;
        if self.recording.is_some() {
            cx.stop_propagation();
            match bindings::record(&ks.key, m.control, m.alt, m.shift, m.platform, Where::Anywhere) {
                Recorded::Wait => {}
                Recorded::Cancel => self.finish_recording(None, false, window, cx),
                Recorded::Clear => self.finish_recording(None, true, window, cx),
                Recorded::Set(h) => self.finish_recording(Some(h), true, window, cx),
                Recorded::Refused(why) => self.show_error(why.into(), window, cx),
            }
            return;
        }
        if self.naming.is_some() {
            match ks.key.as_str() {
                "enter" => self.finish_naming(true, window, cx),
                "escape" => self.finish_naming(false, window, cx),
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        let command = bindings::pressed(&ks.key, m.control, m.alt, m.shift, m.platform).and_then(|h| keys::pressed(keys::SEARCH, h));
        if let Some(command) = command {
            self.run(command, window, cx);
            cx.stop_propagation();
            return;
        }
        if matches!(ks.key.as_str(), "up" | "down") && !m.alt && !m.shift && self.browse(ks.key == "up", m.control, window, cx) {
            cx.stop_propagation();
            return;
        }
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
            "escape" => {
                (self.browsing, self.left) = (None, None);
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

    /// Buttons for what the user can say about an item (nickname, pin,
    /// shortcut, favorite folder, push down, reset rank), shown on the selected row and
    /// on the row under the mouse. Elsewhere only the ones that are on stay
    /// visible, as marks. Hidden buttons keep their space, so hovering or
    /// selecting a row doesn't shift its title.
    fn bias_controls(&self, ix: usize, item: &Item, b: &bias::Bias, selected: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let pinned = b.pin_index(&item.id).is_some();
        let buried = b.is_buried(&item.id);
        let nicks: Vec<String> = b.nicks_of(&item.id).map(str::to_string).collect();
        let fav_folder = folder_of(item).map(|f| b.is_favorite_folder(&f));
        let picked = super::history::total(&item.id) > 0;
        let bound = bindings::of(&self.bindings, &item.id).map(|b| b.hotkey);
        let tag_bg = cx.theme().secondary;
        let mut row = h_flex().gap_1().items_center().flex_shrink_0();
        for n in nicks.iter().take(2) {
            row = row.child(div().px_1p5().rounded(px(4.)).bg(tag_bg).text_xs().text_color(muted).child(n.clone()));
        }
        if let Some(h) = bound {
            row = row.child(div().px_1p5().rounded(px(4.)).bg(tag_bg).text_xs().text_color(muted).child(describe(h)));
        }
        // `mark`: stays visible when the row is neither selected nor hovered.
        // `on` (pinned, favored, pushed down) draws in the accent colour, so
        // it reads at a glance on any row, selected or not.
        let accent = cx.theme().primary;
        let button = |id: &'static str, icon: &'static str, on: bool, mark: bool, what: &'static str, action: Command, cx: &mut Context<Self>| {
            let tip = SharedString::from(keys::hint(action).map_or(what.to_string(), |keys| format!("{what} ({keys})")));
            div()
                .id((id, ix))
                .p_1()
                .rounded(px(4.))
                .when(on, |d| d.bg(accent.opacity(0.18)))
                .hover(|s| s.bg(gpui_kit::black().opacity(0.12)))
                .when(!selected && !mark, |d| d.opacity(0.).group_hover(ROW_GROUP, |s| s.opacity(1.)))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .child(super::views::icon(icon).size(px(14.)).text_color(if on { accent } else { muted }))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.bias_action(ix, action, window, cx);
                    cx.stop_propagation();
                }))
        };
        row = row
            .child(button("nick", "tag", !nicks.is_empty(), false, "Nickname", Command::Nickname, cx))
            .child(button("pin", "pin", pinned, pinned, if pinned { "Unpin" } else { "Pin to the top" }, Command::Pin, cx))
            .child(button(
                "shortcut",
                "keyboard",
                bound.is_some(),
                bound.is_some(),
                if bound.is_some() { "Change or remove its shortcut" } else { "Set a shortcut" },
                Command::Shortcut,
                cx,
            ));
        if let Some(fav) = fav_folder {
            row = row.child(button("folder", "folder-heart", fav, fav, if fav { "Stop favoring its folder" } else { "Favor its folder" }, Command::FavoriteFolder, cx));
        }
        row = row.child(button("bury", "arrow-down", buried, buried, if buried { "Stop pushing down" } else { "Push to the back" }, Command::Bury, cx));
        if picked {
            row = row.child(button("reset", "rotate-ccw", false, false, "Reset its rank", Command::ResetRank, cx));
        }
        row
    }

    fn render_row(&self, ix: usize, item: &Item, b: &bias::Bias, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let controls = self.bias_controls(ix, item, b, ix == self.selected, cx);
        let theme = cx.theme();
        let view = self.views.get(item.kind);
        let selected = ix == self.selected;
        let expandable = view.detail_height() > px(0.);
        let expanded = self.expanded.as_deref() == Some(&item.id);
        let detail = if expanded { view.detail(item, cx) } else { None };
        let (sel_bg, hover_bg, muted) = (theme.accent, theme.accent.opacity(0.5), theme.muted_foreground);
        v_flex()
            .id(ix)
            .group(ROW_GROUP)
            .mx(px(LIST_PAD))
            .rounded(px(8.))
            .when(selected, |d| d.bg(sel_bg))
            .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, _| {
                // Only if it moved: Windows says so, too, when the bar resizes under it.
                if this.pointer.replace(ev.position).is_some_and(|p| p != ev.position) {
                    this.stop_browsing();
                }
            }))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.select(ix, cx);
                let m = ev.modifiers();
                if m.control {
                    // As Ctrl+Enter and Ctrl+Shift+Enter.
                    this.activate(if m.shift { Activation::Admin } else { Activation::Reveal }, window, cx);
                } else if ev.click_count() >= 2 {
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
                    .child(controls)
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
        let b = bias::current();
        let rows: Vec<_> = self.items.iter().enumerate().map(|(ix, item)| self.render_row(ix, item, &b, cx).into_any_element()).collect();
        let naming = self.naming.as_ref().map(|(item, _)| item.title.clone());
        let recording = self.recording.as_ref().map(|item| item.title.clone());
        let messages: Vec<_> = self
            .errors
            .iter()
            .map(|e| self.message_row("triangle-alert", e.clone(), cx).into_any_element())
            .chain(self.notice.iter().map(|n| self.message_row("keyboard", n.clone(), cx).into_any_element()))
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
            .track_focus(&self.focus)
            .child(
                h_flex()
                    .h(px(BAR_H))
                    .flex_shrink_0()
                    .px_4()
                    .gap_3()
                    .items_center()
                    .child(
                        super::views::icon(if recording.is_some() {
                            "keyboard"
                        } else if naming.is_some() {
                            "tag"
                        } else {
                            "search"
                        })
                        .size(px(20.))
                        .text_color(theme.muted_foreground),
                    )
                    .when_some(recording.clone(), |d, title| {
                        d.child(div().flex_shrink_0().max_w(px(260.)).truncate().px_2().py_0p5().rounded(px(6.)).bg(theme.primary.opacity(0.18)).text_sm().child(format!("Shortcut for {title}")))
                    })
                    .when_some(naming.clone(), |d, title| {
                        d.child(div().flex_shrink_0().max_w(px(260.)).truncate().px_2().py_0p5().rounded(px(6.)).bg(theme.secondary).text_sm().child(format!("Nickname for {title}")))
                    })
                    .child(Input::new(&self.input).appearance(false).large().flex_1())
                    .when(naming.is_some(), |d| d.child(div().flex_shrink_0().text_xs().text_color(theme.muted_foreground).child("Enter saves · Esc cancels")))
                    .when(recording.is_some(), |d| {
                        d.child(div().flex_shrink_0().text_xs().text_color(theme.muted_foreground).child("Press the keys · Backspace removes · Esc cancels"))
                    }),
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

/// `drawer.exe --spotlight [--show | --show-clipboard]`: runs the bar, and
/// the clipboard history's window, until the tray closes it.
pub fn run(show: bool, show_clipboard: bool) {
    if !super::find().is_null() {
        return; // already running
    }
    // Read the installed apps now, so they're ready by the first search.
    super::sources::apps::prewarm();
    application().with_assets(crate::icons::Assets).run(move |cx| {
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
            let bar = cx.new(|cx| Bar::new(window, cx));
            // A window opened hidden is created at Windows' default size
            // (CW_USEDEFAULT, most of the screen wide); GPUI only applies the
            // bounds asked for above when it activates the window itself. We
            // show it with our own SetWindowPos (`super::show`), which keeps
            // the size, so size it now or the first show comes up wide.
            bar.read(cx).fit(window);
            bar
        })
        .detach_and_log_err(cx);
        crate::clipboard::window::create(show_clipboard, cx);
        if show || show_clipboard {
            // Place it once the window exists.
            // Waiting without blocking: the windows are made on this thread.
            cx.spawn(async move |cx| {
                for _ in 0..300 {
                    let h = if show { super::find() } else { crate::clipboard::find() };
                    if !h.is_null() {
                        super::show(h);
                        break;
                    }
                    cx.background_executor().timer(Duration::from_millis(10)).await;
                }
            })
            .detach();
        }
    });
}
