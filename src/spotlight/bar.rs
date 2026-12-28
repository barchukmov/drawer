//! The search window's Search mode: the query box and, under it, the
//! results; the window is only as tall as they need. A selected text or image
//! file is previewed beside them (`preview`). It only wires the layers together: `engine`
//! (sources + ranker) finds and orders, `views` draw, `chrome` frames.

use super::bias::{self, Bias};
use super::chrome::{self, FOOTER_H, HEADER_H, LIST_PAD, ROW_H};
use super::engine;
use super::preview::{self, Content, Preview};
use super::watch::Watch;
use super::sources::everything::FileHit;
use crate::base::notices::Problem;
use crate::core::commands::{Act, After, Meta, Offer};
use crate::core::refs::Place;
use crate::core::registry::{self, Registry};
use crate::base::messages::{mark_recording, to_tray, Recorder, ToTray, NOT_APPLIED, STILL_PAUSED};
use crate::bindings::{self, Binding, Recorded, Where};
use crate::jobs::record_pick;
use crate::settings::{describe, Hotkey};
use super::item::Item;
use super::keys;
use super::names::NameBox;
use super::offers::{self, name_box, saved, saved_now, still_there, Target};
use super::rank::{Ranker, Relevance};
use super::source::{Source, ADMIN, REVEAL};
use super::sources::actions::OPEN;
use super::view::Views;
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme as _,
    input::{InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const LIMIT: usize = 50;
pub(crate) const WIDTH: f32 = 680.;
/// A selection is looked at after this long, so the panel doesn't come and go
/// while typing or passing over results.
const SETTLE: Duration = Duration::from_millis(120);
/// Rows shown before the list scrolls.
const MAX_ROWS: usize = 8;
const MENU_W: f32 = 240.;
const MENU_ROW: f32 = 30.;
/// Group name of a result row, so its buttons can show on hover.
const ROW_GROUP: &str = "result-row";

/// The window's height with `rows` results (or "No results") under the query
/// box, and the bottom line if it has something to say.
pub(crate) fn height(rows: usize, footer: bool) -> f32 {
    let mut h = HEADER_H + 2.; // the frame's border
    if rows > 0 {
        h += 1. + rows.min(MAX_ROWS) as f32 * ROW_H + LIST_PAD * 2.;
    }
    if footer {
        h += 1. + FOOTER_H;
    }
    h
}

/// The files a result is dragged out as; none if it isn't any.
fn dragged(item: &Item) -> Vec<std::path::PathBuf> {
    match item.data::<FileHit>() {
        Some(hit) => vec![hit.path.clone()],
        None if item.source == crate::saved_texts::SOURCE => crate::saved_texts::files(&item.id),
        None => Vec::new(),
    }
}

/// A row's menu, while it's open.
struct Menu {
    /// The item it's about, and the bias its entries are named after.
    target: Target,
    offers: Vec<Offer>,
    at: Point<Pixels>,
    /// The entry the arrow keys are on.
    on: Option<usize>,
}

/// A nickname being typed.
struct Naming {
    name: NameBox,
    /// The query to go back to.
    query: String,
}

pub(crate) struct Bar {
    input: Entity<InputState>,
    ranker: Arc<dyn Ranker>,
    views: Views,
    /// Those of the last search: they opened, and offer what can be done with,
    /// the results.
    sources: Vec<Arc<dyn Source>>,
    items: Vec<Item>,
    errors: Vec<String>,
    selected: usize,
    /// The user moved the selection (keys, click, a row's button) since the
    /// query last changed. Until then it stays on the top result as later
    /// results merge in; after, it follows the item they picked.
    moved: bool,
    /// The query the shown results are for.
    shown_for: String,
    /// Some sources haven't answered yet.
    pending: bool,
    /// Results for the query in the box, waiting for the slower sources.
    held: Option<engine::Outcome>,
    /// Enter (or another key that opens) was pressed before the results for the
    /// query were shown: its command.
    enter: Option<Arc<Meta>>,
    cancel: Arc<AtomicBool>,
    _search: Option<Task<()>>,
    /// An item is being opened on a launch thread.
    launching: bool,
    scroll: ScrollHandle,
    /// The panel beside the results, when it's open.
    preview: Option<Preview>,
    /// Plays the preview, if it's a video or sound.
    watch: Entity<Watch>,
    /// The preview's side is open: from the first preview until the window
    /// closes, whatever is selected, so the window doesn't go back and forth.
    panel: bool,
    /// The file being read for it.
    looking: Option<preview::Key>,
    _look: Option<Task<()>>,
    menu: Option<Menu>,
    naming: Option<Naming>,
    /// The bias the rows are drawn with. Read when they come or it changes, never
    /// while drawing: that may read the file.
    shown: Arc<Bias>,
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
    /// The item the mouse went to last (its id), if the selection hasn't
    /// moved since: the preview is of this one.
    hovered: Option<String>,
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
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search apps, files and folders"));
        let subs = vec![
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
        ];
        input.update(cx, |s, cx| s.focus(window, cx));
        let mut bar = Bar {
            input,
            ranker: Arc::new(Relevance),
            views: super::views::standard(),
            sources: Vec::new(),
            items: Vec::new(),
            errors: Vec::new(),
            selected: 0,
            moved: false,
            shown_for: String::new(),
            pending: false,
            held: None,
            enter: None,
            cancel: Arc::new(AtomicBool::new(false)),
            _search: None,
            launching: false,
            scroll: ScrollHandle::new(),
            preview: None,
            watch: cx.new(|_| Watch::new(false)),
            panel: false,
            looking: None,
            _look: None,
            menu: None,
            naming: None,
            shown: bias::current(),
            recording: None,
            focus: cx.focus_handle(),
            bindings: Vec::new(),
            notice: None,
            browsing: None,
            left: None,
            pointer: None,
            hovered: None,
            _subs: subs,
        };
        bar.read_shortcuts();
        bar
    }

    /// The window opened in this mode, or switched to it.
    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.browsing, self.left) = (None, None);
        (self.pointer, self.hovered) = (None, None);
        self.read_shortcuts();
        self.input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.shown = bias::current(); // Settings may have changed it
        self.look(true, cx); // it may have been edited since
        // So may the results: a saved item was renamed in Settings, say.
        self.query_changed(window, cx);
        cx.notify();
    }

    /// The window closed, or switched to the other mode.
    pub(crate) fn closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = false;
        self.hovered = None;
        (self.looking, self._look) = (None, None);
        self.set_preview(None, cx);
        cx.notify(); // narrow again, preview or not
        (self.browsing, self.left) = (None, None);
        self.launching = false;
        self.menu = None;
        self.notice = None;
        self.enter = None;
        self.finish_recording(None, false, window, cx);
        self.errors.retain(|e| e != STILL_PAUSED); // not by the next time it opens
        if let Some(Naming { query, .. }) = self.naming.take() {
            self.input.update(cx, |s, cx| s.set_value(query, window, cx));
        }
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
            self.show(text, engine::Outcome { items: Vec::new(), errors: Vec::new() }, false, cx);
            return;
        }
        let ranker = self.ranker.clone();
        self._search = Some(cx.spawn_in(window, async move |this, cx| {
            let sources = super::sources::all(&crate::settings::load());
            let _ = this.update(cx, |this, _| this.sources = sources.clone());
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
            self.show(query, outcome, !p.done, cx);
            if p.done || engine::sure(&self.shown_for, &self.items) {
                if let Some(command) = self.enter.take() {
                    self.act(&command, window, cx);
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
        let Some(command) = self.enter.take() else { return };
        if let Some(outcome) = self.held.take() {
            self.show(query, outcome, true, cx);
            self.act(&command, window, cx);
        }
    }

    /// Enter: the rows shown may still be for the query before this one, so
    /// then it waits for the right ones.
    fn enter(&mut self, command: Arc<Meta>, window: &mut Window, cx: &mut Context<Self>) {
        if self.query(cx) == self.shown_for {
            self.act(&command, window, cx);
        } else {
            self.enter = Some(command);
            self.open_held(window, cx);
        }
    }

    fn show(&mut self, query: String, outcome: engine::Outcome, pending: bool, cx: &mut Context<Self>) {
        // A newer query may have finished first.
        if query != self.query(cx) {
            return;
        }
        if !outcome.errors.is_empty() {
            crate::log!("spotlight: {} search errors", outcome.errors.len());
        }
        // Later results for the same query: keep the selection on the item
        // the user moved to; otherwise the top result stays selected.
        let keep = (self.moved && query == self.shown_for).then(|| self.items.get(self.selected).map(|i| i.id.clone())).flatten();
        if query != self.shown_for {
            self.moved = false; // it was in the rows this replaces
            self.hovered = None;
        }
        self.items = outcome.items;
        self.shown = bias::current(); // they're ordered by it
        self.errors = outcome.errors.iter().map(|e| crate::base::redact::text(e)).collect();
        self.shown_for = query;
        self.pending = pending;
        if self.menu.as_ref().is_some_and(|m| !self.items.iter().any(|i| i.id == m.target.item.id)) {
            self.menu = None;
        }
        self.selected = keep.and_then(|id| self.items.iter().position(|i| i.id == id)).unwrap_or(0);
        self.scroll.scroll_to_item(self.selected);
        self.look(false, cx);
        cx.notify();
    }

    /// The mouse moved over a row.
    fn hover(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.menu.is_none() && self.hovered.as_deref() != Some(id) {
            self.hovered = Some(id.into());
            self.look(false, cx);
        }
    }

    /// The item to preview: the one the mouse is on, else the selected one.
    fn looked_at(&self) -> Option<&Item> {
        let hovered = self.hovered.as_ref().and_then(|id| self.items.iter().find(|i| i.id == *id));
        hovered.or_else(|| self.items.get(self.selected))
    }

    /// What's looked at may have changed: opens, changes or closes the preview.
    /// `again`: also if it's of this file already.
    fn look(&mut self, again: bool, cx: &mut Context<Self>) {
        let hit = self.looked_at().and_then(|i| i.data::<FileHit>()).filter(|h| preview::could(h));
        let Some((key, size)) = hit.map(|h| (preview::key(h), h.size)) else {
            self.looking = None;
            self._look = None;
            if self.items.is_empty() {
                self.set_preview(None, cx);
            } else if self.preview.is_some() {
                self._look = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SETTLE).await;
                    let _ = this.update(cx, |this, cx| this.set_preview(None, cx));
                }));
            }
            return;
        };
        if self.looking.as_ref() == Some(&key) {
            return;
        }
        if !again && self.preview.as_ref().is_some_and(|p| p.key == key) {
            self.looking = None;
            self._look = None;
            return;
        }
        self.looking = Some(key.clone());
        let open = self.panel;
        let passing = self.hovered.is_some(); // the mouse, over rows on its way
        let svg = cx.svg_renderer();
        self._look = Some(cx.spawn(async move |this, cx| {
            if !open || passing {
                cx.background_executor().timer(SETTLE).await;
            }
            let load = Box::pin(preview::load(key.0.clone(), svg));
            // The file before it stays meanwhile, unless this one is slow.
            let slow = cx.background_executor().timer(Duration::from_millis(250));
            let content = match futures::future::select(load, slow).await {
                futures::future::Either::Left((content, _)) => content,
                futures::future::Either::Right((_, load)) => {
                    if open {
                        let waiting = Preview { key: key.clone(), size, content: Content::Loading };
                        let _ = this.update(cx, |this, cx| this.set_preview(Some(waiting), cx));
                    }
                    load.await
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.looking = None;
                this.set_preview(content.map(|content| Preview { key, size, content }), cx);
            });
        }));
    }

    fn set_preview(&mut self, preview: Option<Preview>, cx: &mut Context<Self>) {
        if self.preview.is_none() && preview.is_none() {
            return;
        }
        self.panel |= preview.is_some();
        match &preview {
            Some(Preview { key, content: Content::Media(still), .. }) => self.watch.update(cx, |w, cx| w.show(key.0.clone(), still.clone(), true, cx)),
            _ => self.watch.update(cx, |w, cx| w.clear(cx)),
        }
        if let Some(Preview { content: Content::Picture(old), .. }) = std::mem::replace(&mut self.preview, preview) {
            cx.drop_image(old, None); // its texture, too
        }
        cx.notify();
    }

    fn no_results(&self) -> bool {
        self.items.is_empty() && self.errors.is_empty() && self.notice.is_none() && !self.pending && !self.shown_for.trim().is_empty()
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        self.selected = ix.min(self.items.len() - 1);
        self.moved = true;
        self.hovered = None;
        self.enter = None;
        self.scroll.scroll_to_item(self.selected);
        self.look(false, cx);
        cx.notify();
    }

    /// What can be done with it now.
    fn offers(&self, target: &Target) -> Vec<Offer> {
        offers_of(registry::shared(), &self.sources, target, &self.shown_for)
    }

    /// A key, or a click that stands for one: does this to the selected result,
    /// as it's shown.
    fn act(&mut self, command: &Meta, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(self.selected).cloned() else { return };
        let target = Target::new(item, self.shown.clone());
        let offer = keys::by_key(&self.offers(&target), command);
        self.perform(offer, target, window, cx);
    }

    /// As the key of this command would.
    fn click(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = keys::meta(id) {
            self.act(&command, window, cx);
        }
    }

    /// Does it, or says why it can't be done.
    fn perform(&mut self, offer: Result<Offer, Problem>, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let Offer { meta, act, .. } = match offer {
            Ok(offer) => offer,
            Err(e) => return self.show_error(e.text, cx),
        };
        match act {
            Act::Host => self.host(&meta.id, target, window, cx),
            _ if self.launching => {} // Enter again while the first is still opening
            // This window's other modes: no need to ask the tray.
            Act::Switch(mode) => {
                record_pick(&self.shown_for, &target.item.id);
                super::shell::switch_to(mode, window, cx);
            }
            Act::Work(work) => {
                self.launching = true;
                let session = super::session();
                let (query, item) = (self.shown_for.clone(), saved(&target.item));
                let id = item.id.clone();
                let done = keys::work(&meta, Arc::new(move || {
                    still_there(&item, saved_now)?;
                    work()
                }));
                cx.spawn_in(window, async move |this, cx| {
                    let result = done.await;
                    if counts(&result) {
                        // Also if the session has ended: it's still this query's.
                        record_pick(&query, &id);
                    }
                    if session.is_current() {
                        let _ = this.update(cx, |this, cx| this.worked(&query, result, cx));
                    }
                })
                .detach();
            }
        }
    }

    fn worked(&mut self, query: &str, result: Result<After, Problem>, cx: &mut Context<Self>) {
        self.launching = false;
        if self.query(cx) != query {
            return; // The user is already typing another search.
        }
        match next(result) {
            Next::Hide => {
                (self.browsing, self.left) = (None, None);
                super::hide();
            }
            Next::Refresh => self.changed(cx),
            Next::Stay => {}
            Next::Say(why) => {
                crate::log!("spotlight: a result's command failed");
                self.show_error(why, cx);
            }
        }
    }

    /// What's known of the results is another: a pin, a nickname, a rank.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.errors.clear();
        // The same keys again undo it, even before it's drawn.
        self.shown = bias::current();
        self.rerank(cx);
    }

    /// Orders the shown results again (after the bias changed), keeping the
    /// selection on the same item.
    fn rerank(&mut self, cx: &mut Context<Self>) {
        let keep = self.items.get(self.selected).map(|i| i.id.clone());
        self.ranker.rank(&self.shown_for, &mut self.items);
        self.selected = keep.and_then(|id| self.items.iter().position(|i| i.id == id)).unwrap_or(0);
        self.scroll.scroll_to_item(self.selected);
        self.look(false, cx);
        cx.notify();
    }

    /// What needs this window, or is done at once ([`Act::Host`]).
    fn host(&mut self, id: &str, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let item = saved(&target.item);
        if let Some(ix) = self.items.iter().position(|i| i.id == item.id) {
            self.select(ix, cx);
        }
        if let Err(e) = still_there(&item, saved_now) {
            crate::log!("spotlight: a saved item isn't there any more");
            return self.show_error(e, cx);
        }
        let done = match id {
            offers::CONVERT => {
                if let Some(h) = target.item.data::<FileHit>() {
                    super::shell::convert_file(h.path.clone(), window, cx);
                }
                return;
            }
            offers::SHORTCUT => return self.start_recording(target.item, window, cx),
            offers::NICKNAME => return self.start_naming(&target.item, window, cx),
            offers::RESET => super::history::reset(&item.id),
            // Asked again in the edit: nothing renamed it before then either.
            _ => bias::try_update(|b| {
                still_there(&item, saved_now)?;
                offers::flip(b, id, &target)
            }),
        };
        match done {
            Ok(()) => self.changed(cx),
            Err(e) => {
                crate::log!("spotlight: a change to a result's place failed");
                self.show_error(e, cx);
            }
        }
    }

    /// The query box takes the nickname; Enter saves, Esc cancels.
    fn start_naming(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        // From the file: the box can't be empty just because the nicknames
        // couldn't be read.
        let name = match bias::load() {
            Ok(b) => name_box(item, &b),
            Err(e) => {
                crate::log!("spotlight: could not read the nicknames");
                return self.show_error(e, cx);
            }
        };
        let current = name.nick().to_string();
        self.naming = Some(Naming { name, query: self.query(cx) });
        self.input.update(cx, |s, cx| {
            s.set_value(current, window, cx);
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    /// Starts recording a shortcut for `item`: the next key combination is
    /// its shortcut. The tray's shortcuts pause meanwhile, so it reaches us.
    fn start_recording(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        // Only items the tray can find again by id can be opened by a shortcut.
        if !self.sources.iter().find(|s| s.name() == item.source).is_some_and(|s| s.resolve(&item.id).is_some()) {
            crate::log!("spotlight: not an item a shortcut can open");
            return self.show_error(format!("{} can't have a shortcut.", item.title), cx);
        }
        self.recording = Some(item);
        self.errors.clear();
        self.notice = None;
        window.focus(&self.focus, cx);
        mark_recording(super::find(), true);
        to_tray(&ToTray::PauseHotkeys(Some(Recorder::Search)));
        cx.notify();
    }

    /// Ends recording. `change`: set the item's shortcut to `hotkey`, or
    /// remove it (None). A combination another item had moves to this one.
    fn finish_recording(&mut self, hotkey: Option<Hotkey>, change: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.recording.take() else { return };
        if change {
            if let Some(h) = hotkey {
                if let Err(e) = bindings::check_free(h) {
                    crate::log!("spotlight: that shortcut is another app's");
                    self.recording = Some(item); // try another combination
                    return self.show_error(e, cx);
                }
            }
            let saved = saved(&item);
            match crate::settings::edit_confirmed(|_| false, |s| {
                still_there(&saved, || Ok(s.saved_texts.clone()))?;
                match hotkey {
                    Some(h) => s.bind(h, saved),
                    None => {
                        s.unbind(&saved);
                        Ok(None)
                    }
                }
            }) {
                Ok((_, taken, told)) => {
                    self.errors.clear();
                    self.notice = Some(match (hotkey, taken) {
                        (Some(h), Some(old)) => format!("{} now opens {} (it was {}'s).", describe(h), item.title, old.title),
                        (Some(h), None) => format!("{} now opens {}.", describe(h), item.title),
                        (None, _) => format!("{} has no shortcut now.", item.title),
                    });
                    self.read_shortcuts();
                    self.errors.extend(told.or_warn(NOT_APPLIED));
                }
                Err(e) => self.errors = vec![crate::base::redact::text(&e)],
            }
        }
        // After the reload, so the tray registers the new set.
        mark_recording(super::find(), false);
        self.errors.extend(to_tray(&ToTray::PauseHotkeys(None)).or_warn(STILL_PAUSED));
        self.input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Not logged here: it may name the item, which the log must not.
    fn show_error(&mut self, e: String, cx: &mut Context<Self>) {
        self.errors = vec![crate::base::redact::text(&e)];
        cx.notify();
    }

    /// Ends nickname typing: saves it (if `save`) and brings the query back.
    fn finish_naming(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Naming { mut name, query }) = self.naming.take() else { return };
        let (typed, item) = (self.query(cx), name.item().clone());
        let save_it = |edit: super::names::Edit| {
            bias::try_update(|b| {
                still_there(&item, saved_now)?; // it may have been renamed while typing
                edit(b)
            })
        };
        let result = if save { name.save(&typed, save_it) } else { Ok(()) };
        self.input.update(cx, |s, cx| s.set_value(query, window, cx));
        match result {
            Ok(()) => {
                self.shown = bias::current();
                self.rerank(cx);
            }
            Err(e) => {
                crate::log!("spotlight: could not save a nickname");
                self.show_error(e.to_string(), cx);
            }
        }
    }

    /// One of the bar's keys was pressed: those that open wait for the results.
    fn run(&mut self, command: Arc<Meta>, window: &mut Window, cx: &mut Context<Self>) {
        if [OPEN, REVEAL, ADMIN].contains(&command.id.as_str()) {
            self.enter(command, window, cx);
        } else {
            self.act(&command, window, cx);
        }
    }

    pub(crate) fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ks.modifiers;
        if self.recording.is_some() {
            cx.stop_propagation();
            match bindings::record(&ks.key, m.control, m.alt, m.shift, m.platform, Where::Anywhere) {
                Recorded::Wait => {}
                Recorded::Cancel => self.finish_recording(None, false, window, cx),
                Recorded::Clear => self.finish_recording(None, true, window, cx),
                Recorded::Set(h) => self.finish_recording(Some(h), true, window, cx),
                Recorded::Refused(why) => {
                    crate::log!("spotlight: shortcut refused");
                    self.show_error(why.into(), cx);
                }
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
        if let Some(menu) = &mut self.menu {
            let n = menu.offers.len();
            match ks.key.as_str() {
                "down" => menu.on = Some(menu.on.map_or(0, |i| (i + 1) % n)),
                "up" => menu.on = Some(menu.on.map_or(n - 1, |i| (i + n - 1) % n)),
                // With Ctrl or Shift it's a key like any other, below.
                "enter" if picks_entry(ks) => {
                    if let Some(i) = menu.on {
                        self.pick(i, window, cx);
                    }
                }
                "escape" => self.menu = None,
                _ => {
                    // Its key, or typing on.
                    self.close_menu(cx);
                    return self.on_key(ks, window, cx);
                }
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let command = bindings::pressed(&ks.key, m.control, m.alt, m.shift, m.platform).and_then(|h| keys::pressed(Place::Search, h));
        if let Some(command) = command {
            match command {
                Ok(command) => self.run(command.meta, window, cx),
                Err(missing) => self.show_error(missing.text, cx),
            }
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
                self.select(self.selected + chrome::PAGE, cx);
                true
            }
            "pageup" => {
                self.select(self.selected.saturating_sub(chrome::PAGE), cx);
                true
            }
            // Tab would take the focus out of the query box.
            "tab" => true,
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

    fn open_menu(&mut self, ix: usize, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.select(ix, cx);
        let Some(item) = self.items.get(ix).cloned() else { return };
        // As it's drawn: the pin's button beside it says the same.
        let target = Target::new(item, self.shown.clone());
        let offers = self.offers(&target);
        self.menu = (!offers.is_empty()).then_some(Menu { target, offers, at, on: None });
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    /// Does what the menu's entry `n` says, to the item it was opened for.
    fn pick(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Menu { target, offers, .. }) = self.menu.take() else { return };
        cx.notify();
        let Some(shown) = offers.get(n) else { return };
        let now = self.now(&target);
        let offer = chosen(now.as_ref().map(|t| self.offers(t)), &target, shown);
        self.perform(offer, now.unwrap_or(target), window, cx);
    }

    /// The same result as it is by now, with what the user saw of it.
    fn now(&self, target: &Target) -> Option<Target> {
        let item = self.items.iter().find(|i| i.id == target.item.id && i.source == target.item.source)?;
        Some(Target { item: item.clone(), ..target.clone() })
    }

    /// The menu, over everything: a click elsewhere only closes it.
    fn menu_layer(&self, menu: &Menu, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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
                    .child(super::views::icon(crate::icons::bundled(&offer.meta.icon)).size(px(15.)).text_color(muted))
                    .child(div().flex_1().child(offer.label().to_string()))
                    .children(keys::hint(&offer.meta.id).map(|k| div().text_xs().text_color(muted).child(k)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.pick(n, window, cx)))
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
        let close = |this: &mut Self, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>| {
            this.close_menu(cx);
            cx.stop_propagation();
        };
        deferred(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(close))
                .on_mouse_down(MouseButton::Right, cx.listener(close))
                .child(anchored().position(menu.at).snap_to_window_with_margin(px(8.)).child(list)),
        )
        .with_priority(1)
    }

    /// At the end of a row: its shortcut if it has one, the pin, and the menu
    /// with the rest. The buttons show on the selected row and on the one
    /// under the mouse; elsewhere only the pin of a pinned item. Hidden ones
    /// keep their space, so a row's title doesn't shift.
    fn bias_controls(&self, ix: usize, item: &Item, b: &Bias, selected: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().primary;
        let pinned = b.pin_index(&item.id).is_some();
        let bound = bindings::of(&self.bindings, &item.id).map(|b| b.hotkey);
        let button = |id: &'static str, icon: &'static str, on: bool, tip: String| {
            let tip = SharedString::from(tip);
            div()
                .id((id, ix))
                .p_1()
                .rounded(px(4.))
                .hover(|s| s.bg(gpui_kit::black().opacity(0.12)))
                .when(!selected && !on, |d| d.opacity(0.).group_hover(ROW_GROUP, |s| s.opacity(1.)))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .child(super::views::icon(icon).size(px(15.)).text_color(if on { accent } else { muted }))
        };
        h_flex()
            .gap_1()
            .items_center()
            .flex_shrink_0()
            .children(bound.map(|h| div().px_1p5().rounded(px(4.)).bg(cx.theme().secondary).text_xs().text_color(muted).child(describe(h))))
            .children(offers::pin_label(item, b).map(|label| {
                button("pin", "pin", pinned, keys::tip(label, offers::PIN)).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.select(ix, cx);
                    this.click(offers::PIN, window, cx);
                    cx.stop_propagation();
                }))
            }))
            .child(button("more", "ellipsis", false, "More".into()).on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                this.open_menu(ix, ev.position(), cx);
                cx.stop_propagation();
            })))
    }

    fn render_row(&self, ix: usize, item: &Item, b: &Bias, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let selected = ix == self.selected;
        let controls = self.bias_controls(ix, item, b, selected, cx);
        let content = self.views.get(item.kind).row(item, cx);
        let id = item.id.clone();
        chrome::row(selected, cx)
            .id(ix)
            .group(ROW_GROUP)
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                // Only if it moved: Windows says so, too, when the window changes under it.
                if this.pointer.replace(ev.position).is_some_and(|p| p != ev.position) {
                    this.stop_browsing();
                    this.hover(&id, cx);
                }
            }))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                if ev.click_count() > 1 {
                    return; // a double-click opens once, too
                }
                this.select(ix, cx);
                let m = ev.modifiers();
                // As Ctrl+Enter and Ctrl+Shift+Enter.
                let command = match (m.control, m.shift) {
                    (true, true) => ADMIN,
                    (true, false) => REVEAL,
                    _ => OPEN,
                };
                this.click(command, window, cx);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                // The query box keeps the focus: after a cancelled drag, typing goes on.
                window.prevent_default();
                let Some(item) = this.items.get(ix).cloned() else { return };
                let this = cx.weak_entity();
                crate::drag::press(ev.position, move || dragged(&item), move |e, cx| {
                    crate::log!("spotlight: could not drag a result");
                    let _ = this.update(cx, |this, cx| this.show_error(e, cx));
                });
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                this.open_menu(ix, ev.position, cx);
                cx.stop_propagation();
            }))
            .child(content)
            .child(controls)
    }

    /// Rows under the query box: the results, else "No results", else none.
    fn rows(&self) -> usize {
        if self.no_results() { 1 } else { self.items.len() }
    }

    /// Whether the bottom line shows: under results for their keys, or when
    /// there's something to say or a name or shortcut being given.
    fn has_footer(&self) -> bool {
        !self.items.is_empty() || !self.errors.is_empty() || self.notice.is_some() || self.naming.is_some() || self.recording.is_some()
    }

    /// The window's size for what's shown. With a preview it's always as tall
    /// as it gets, so going through files doesn't change it.
    pub(crate) fn size(&self) -> (f32, f32) {
        if self.panel {
            return (chrome::WIDTH, chrome::HEIGHT); // as the histories
        }
        // An open menu has to fit: it can't leave the window.
        let menu = self.menu.as_ref().map_or(0., |m| m.offers.len() as f32 * MENU_ROW + 10. + 16.);
        (WIDTH, height(self.rows(), self.has_footer()).max(menu))
    }

    fn preview_panel(&self, p: &Preview, cx: &App) -> impl IntoElement + use<> {
        use super::views::{ago, icon, size_text};
        let muted = cx.theme().muted_foreground;
        let path = &p.key.0;
        let body = div().id(SharedString::from(path.display().to_string())).flex_1().min_h_0().p_3().text_xs();
        let body = match &p.content {
            Content::Loading => body.flex().items_center().justify_center().child(icon("file").size(px(32.)).text_color(muted)),
            Content::Media(_) => body.child(self.watch.clone()),
            Content::Picture(image) => {
                body.flex().items_center().justify_center().child(img(image.clone()).max_w_full().max_h_full().object_fit(ObjectFit::ScaleDown))
            }
            Content::Text(text) => body.overflow_y_scroll().child(div().w_full().font_family("Consolas").child(text.clone())),
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let details = matches!(p.content, Content::Media(_)).then(|| self.watch.read(cx).info().map(|i| i.line())).flatten().unwrap_or_default();
        let about = [p.size.map(size_text), p.key.1.map(ago)].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        v_flex()
            .size_full()
            .min_w_0()
            // Typing goes on in the query box after a click here.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(body)
            .child(v_flex().px_3().py_2().min_w_0().text_xs().child(div().truncate().child(name)).when(!details.is_empty(), |d| d.child(div().truncate().text_color(muted).child(details))).child(div().truncate().text_color(muted).child(about)))
    }

    /// The footer: what went wrong or happened, else what the keys do.
    fn footer(&self, cx: &App) -> Div {
        use super::views::key_hint;
        let say = |text: &'static str| h_flex().child(text);
        let hints: Vec<Div> = if self.naming.is_some() {
            vec![say("Enter saves · Esc cancels")]
        } else if self.recording.is_some() {
            vec![say("Press the keys · Backspace removes · Esc cancels")]
        } else if self.items.is_empty() {
            vec![]
        } else {
            // Only what this result has.
            let offers = self.items.get(self.selected).map_or(Vec::new(), |i| self.offers(&Target::new(i.clone(), self.shown.clone())));
            [(OPEN, "Open"), (REVEAL, "Show in folder"), (ADMIN, "As admin"), (offers::PIN, "Pin"), (offers::NICKNAME, "Nickname")]
                .into_iter()
                .filter(|(id, _)| offers.iter().any(|o| o.meta.id == *id))
                .filter_map(|(c, what)| key_hint(c, what, cx))
                .collect()
        };
        let said = if self.errors.is_empty() { self.notice.as_deref().map(crate::base::redact::text) } else { Some(self.errors.join(" · ")) };
        chrome::footer(said.as_deref(), hints, cx)
    }
}

impl Render for Bar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let b = self.shown.clone();
        let rows: Vec<_> = self.items.iter().enumerate().map(|(ix, item)| self.render_row(ix, item, &b, cx).into_any_element()).collect();
        let empty = self.no_results().then(|| chrome::message("search", "No results", cx));
        let list = (self.panel || self.rows() > 0).then(|| div().id("results").size_full().py(px(LIST_PAD)).overflow_y_scroll().track_scroll(&self.scroll).children(empty).children(rows));
        let footer = self.has_footer().then(|| self.footer(cx));
        let menu = self.menu.as_ref().map(|m| self.menu_layer(m, cx));
        let theme = cx.theme();
        let chip = |text: String, bg: Hsla| div().flex_shrink_0().max_w(px(220.)).truncate().px_2().py_0p5().rounded(px(6.)).bg(bg).text_sm().child(text).into_any_element();
        let (icon, extras) = match (&self.recording, &self.naming) {
            (Some(item), _) => ("keyboard", vec![chip(format!("Shortcut for {}", item.title), theme.primary.opacity(0.18))]),
            (None, Some(Naming { name, .. })) => ("tag", vec![chip(format!("Nickname for {}", name.item().title), theme.secondary)]),
            _ => ("search", vec![]),
        };
        chrome::frame(cx)
            .track_focus(&self.focus)
            .child(chrome::header(icon, &self.input, extras, cx))
            .when_some(list, |d, list| {
                let side = match &self.preview {
                    Some(p) => Some(self.preview_panel(p, cx).into_any_element()),
                    // Nothing to preview: what it is, at least.
                    None => self.looked_at().map(|i| h_flex().size_full().p_8().items_center().child(self.views.get(i.kind).row(i, cx)).into_any_element()),
                };
                d.child(chrome::line(cx)).child(if self.panel { chrome::body(list.into_any_element(), side, cx) } else { div().flex_1().min_h_0().child(list) })
            })
            .when_some(footer, |d, footer| d.child(chrome::line(cx)).child(footer))
            .children(menu)
    }
}

/// Whether a key does what the open menu's entry says: Enter alone. Ctrl+Enter
/// and Ctrl+Shift+Enter have commands of their own.
fn picks_entry(ks: &Keystroke) -> bool {
    ks.key == "enter" && !ks.modifiers.modified()
}

/// What can be done with a result, by its source and by the bar.
fn offers_of(commands: &Registry, sources: &[Arc<dyn Source>], target: &Target, query: &str) -> Vec<Offer> {
    let source = sources.iter().find(|s| s.name() == target.item.source);
    offers::offers(commands, source.map(|s| &**s), target, query)
}

/// What a menu's entry does. `now`: the offers of its result, None if that's
/// not among the results any more.
fn chosen(now: Option<Vec<Offer>>, target: &Target, shown: &Offer) -> Result<Offer, Problem> {
    keys::by_label(&now.ok_or_else(|| format!("{} isn't in the results any more.", target.item.title))?, shown)
}

/// Whether it was a pick: only if it opened something. Of what the tray only
/// took on ([`After::Hide`]), the tray counts it once it opened.
fn counts(result: &Result<After, Problem>) -> bool {
    *result == Ok(After::Opened)
}

/// What the bar does once a command is done.
#[derive(Debug, PartialEq)]
enum Next {
    Hide,
    Refresh,
    Stay,
    Say(String),
}

/// A declined prompt leaves the bar as it was, with no error to display.
fn next(result: Result<After, Problem>) -> Next {
    match result {
        Ok(After::Opened | After::Hide) => Next::Hide,
        Ok(After::Changed) => Next::Refresh,
        Ok(After::Stay) => Next::Stay,
        Err(e) => Next::Say(e.text),
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{chosen, counts, dragged, height, next, offers_of, picks_entry, After, Bias, FileHit, Item, Next, Registry, Source, Target, FOOTER_H, HEADER_H, LIST_PAD, ROW_H};
    use crate::spotlight::sources::texts::Texts;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// Declined, failed, or only taken on by the tray, it's no pick; only a
    /// failure has something to say.
    #[test]
    fn only_opened_items_count_as_picks_and_only_failures_show_errors() {
        for (result, pick, then) in [
            (Ok(After::Opened), true, Next::Hide),
            (Ok(After::Hide), false, Next::Hide),
            (Ok(After::Stay), false, Next::Stay),
            (Ok(After::Changed), false, Next::Refresh),
            (Err("failed".into()), false, Next::Say("failed".into())),
        ] {
            assert_eq!((counts(&result), next(result.clone())), (pick, then), "{result:?}");
        }
    }

    /// The offers a menu shows are the source's and the bar's, and an entry is
    /// refused once its result is gone or is another thing.
    #[test]
    fn a_menu_is_checked_again_when_picked() {
        let r: &'static Registry = Box::leak(Box::new(crate::spotlight::keys::tests::commands()));
        let texts = Texts(vec![crate::saved_texts::SavedText::plain("site", "https://a.b")], r);
        let target = |item: Item| Target::new(item, Arc::new(Bias::default()));
        let site = target(texts.resolve("text:site").unwrap());
        let sources: Vec<Arc<dyn Source>> = vec![Arc::new(texts)];
        let menu = offers_of(r, &sources, &site, "");
        let entry = |id: &str| menu.iter().find(|o| o.meta.id == id).unwrap();
        assert_eq!(menu[0].meta.id, "search:open");
        assert_eq!(chosen(Some(menu.clone()), &site, entry("search:copy-url")).unwrap().meta.id, "search:copy-url");
        // It holds another text by now.
        let plain = Texts(vec![crate::saved_texts::SavedText::plain("site", "no link")], r);
        let now = offers_of(r, &sources, &target(plain.resolve("text:site").unwrap()), "");
        assert_eq!(chosen(Some(now), &site, entry("search:copy-url")).err().unwrap().text, "\"Copy URL\" can't be done here.");
        assert_eq!(chosen(None, &site, entry("search:pin")).err().unwrap().text, "site isn't in the results any more.");
    }

    #[test]
    fn only_enter_alone_picks_a_menu_s_entry() {
        let picks = |key: &'static str| picks_entry(&gpui_kit::Keystroke::parse(key).unwrap());
        assert!(picks("enter"));
        for key in ["ctrl-enter", "ctrl-shift-enter", "shift-enter", "alt-enter", "down"] {
            assert!(!picks(key), "{key}");
        }
    }

    /// `bias::current` may look at the file, and read it.
    #[test]
    fn drawing_never_looks_at_the_bias_file() {
        let source = include_str!("bar.rs").split("mod tests {").next().unwrap();
        let body = |from: &str| source.split(from).nth(1).unwrap().split("\n    }").next().unwrap();
        for drawn in ["fn render(", "fn render_row(", "fn bias_controls(", "fn menu_layer(", "fn footer("] {
            assert!(!body(drawn).contains("bias::"), "{drawn}");
        }
    }

    #[test]
    fn files_and_folders_drag_and_the_rest_does_not() {
        let hit = |path: &str, is_dir| FileHit { path: path.into(), is_dir, size: None, modified: None };
        let item = |data| Item::new("everything", "file", "x".into(), "x".into(), String::new(), 0, data);
        assert_eq!(dragged(&item(Arc::new(hit(r"C:\a\b.txt", false)))), [PathBuf::from(r"C:\a\b.txt")]);
        assert_eq!(dragged(&item(Arc::new(hit(r"C:\a", true)))), [PathBuf::from(r"C:\a")]);
        assert!(dragged(&item(Arc::new(()))).is_empty());
    }

    #[test]
    fn the_window_is_as_tall_as_what_it_shows() {
        let bare = HEADER_H + 2.;
        assert_eq!(height(0, false), bare);
        assert_eq!(height(0, true), bare + 1. + FOOTER_H); // only an error
        assert_eq!(height(1, false), bare + 1. + ROW_H + LIST_PAD * 2.); // "No results"
        assert_eq!(height(3, true), bare + 2. + 3. * ROW_H + LIST_PAD * 2. + FOOTER_H);
        assert_eq!(height(50, true), height(8, true)); // then it scrolls
    }
}
