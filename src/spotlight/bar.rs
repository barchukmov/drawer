//! The search window's Search mode: the query box and, under it, the
//! results; the window is only as tall as they need. A selected text or image
//! file is previewed beside them (`preview`). It only wires the layers together: `engine`
//! (sources + ranker) finds and orders, `views` draw, `chrome` frames.

use crate::platform::shell::LaunchOutcome;
use super::bias::{self, Bias};
use super::chrome::{self, FOOTER_H, HEADER_H, LIST_PAD, ROW_H};
use super::engine;
use super::preview::{self, Content, Preview};
use super::watch::Watch;
use super::sources::everything::FileHit;
use crate::core::commands::{Global, How};
use crate::core::registry;
use crate::base::messages::{mark_recording, to_tray, Recorder, ToTray, NOT_APPLIED, STILL_PAUSED};
use crate::bindings::{self, Binding, Recorded, Where};
use crate::jobs::{record_open, record_pick};
use crate::settings::{describe, Hotkey};
use super::item::Item;
use super::keys::{self, Command};
use super::rank::{Ranker, Relevance};
use super::source::Activation;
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

/// The folder a result's "favorite folder" means: a folder itself, or a
/// file's parent. None for things that aren't files.
fn folder_of(item: &Item) -> Option<String> {
    let hit = item.data::<super::sources::everything::FileHit>()?;
    let dir = if hit.is_dir { Some(hit.path.as_path()) } else { hit.path.parent() };
    dir.map(|d| d.display().to_string())
}

fn saved(item: &Item) -> bias::Saved {
    bias::Saved { source: item.source.to_string(), id: item.id.clone(), title: item.title.clone() }
}

/// Pins it, pushes it down or favors its folder, or undoes that: the opposite
/// of what the user saw (`shown`), which the file (`b`) may not say.
fn flip(b: &mut Bias, action: Command, item: &Item, shown: &Bias) {
    match action {
        Command::Pin => b.set_pinned(saved(item), shown.pin_index(&item.id).is_none()),
        Command::Bury => b.set_buried(saved(item), !shown.is_buried(&item.id)),
        Command::FavoriteFolder => {
            if let Some(f) = folder_of(item) {
                b.set_favorite_folder(&f, !shown.is_favorite_folder(&f));
            }
        }
        _ => {}
    }
}

/// Enter in the nickname box. Empty, it removes the nicknames the item had when
/// the box opened (`seen`), not any that came since.
fn name(b: &mut Bias, item: &Item, typed: &str, seen: &[String]) -> Result<(), String> {
    if !typed.trim().is_empty() {
        return b.set_nick(typed, saved(item));
    }
    b.nicks.retain(|n| n.item.id != item.id || !seen.contains(&n.nick));
    Ok(())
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
    /// The item it's about.
    id: String,
    /// What each entry does, its icon and its name.
    entries: Vec<(Command, &'static str, &'static str)>,
    at: Point<Pixels>,
    /// The entry the arrow keys are on.
    on: Option<usize>,
    /// The bias its entries are named after.
    shown: Arc<Bias>,
}

/// A nickname being typed.
struct Naming {
    item: Item,
    /// The query to go back to.
    query: String,
    /// The item's nicknames when the box opened, the first of them in it.
    seen: Vec<String>,
}

pub(crate) struct Bar {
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
    /// The bias the rows were last drawn with.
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
        self.look(true, cx); // it may have been edited since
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
            self.show(query, outcome, true, cx);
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
        self.errors = outcome.errors.iter().map(|e| crate::base::redact::text(e)).collect();
        self.shown_for = query;
        self.pending = pending;
        if self.menu.as_ref().is_some_and(|m| !self.items.iter().any(|i| i.id == m.id)) {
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

    /// Opens the selected item on a launch thread (see `jobs::launch_then`),
    /// then hides the bar, or shows why it didn't open.
    fn activate(&mut self, how: Activation, window: &mut Window, cx: &mut Context<Self>) {
        if self.launching {
            return; // Enter again while the first is still opening
        }
        let Some(item) = self.items.get(self.selected).cloned() else { return };
        // The histories are this window's other modes: no need to ask the tray.
        // Only Enter runs a command; its source says so of the other keys.
        let action = registry::shared().find(&item.id).and_then(|c| c.global()).filter(|_| how == Activation::Open);
        let mode = action.as_ref().and_then(|a| super::sources::actions::mode_of(&a.meta.id));
        if let Some(mode) = mode {
            record_pick(&self.shown_for, &item.id);
            return super::shell::switch_to(mode, window, cx);
        }
        let sources = super::sources::all(&crate::settings::load());
        let Some(src) = sources.iter().find(|s| s.name() == item.source).cloned() else { return };
        self.launching = true;
        let session = super::session();
        let (query, id) = (self.shown_for.clone(), item.id.clone());
        let (launch, typed) = (tray_launch(action), query.clone());
        let counts_itself = launch.is_none();
        let done = crate::jobs::launch_then("search result".into(), move || match launch {
            Some(a) => crate::actions::ask_tray(&a.meta, Some(&typed)).into(),
            None => src.activate(&item, how),
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = crate::jobs::launched(done.await);
            if counts_itself {
                // Also if the session has ended: it's still this query's.
                record_open(&r, || record_pick(&query, &id));
            }
            if session.is_current() {
                let _ = this.update(cx, |this, cx| this.launched(&query, r, cx));
            }
        })
        .detach();
    }

    fn launched(&mut self, query: &str, outcome: LaunchOutcome, cx: &mut Context<Self>) {
        let Some(result) = finish_launch(&mut self.launching, outcome) else { return };
        if self.query(cx) != query {
            return; // The user is already typing another search.
        }
        match result {
            Ok(()) => {
                (self.browsing, self.left) = (None, None);
                super::hide();
            }
            Err(e) => {
                crate::log!("spotlight: could not open a result");
                self.show_error(e, cx);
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
        self.look(false, cx);
        cx.notify();
    }

    /// `shown`: the bias as the user saw it when choosing this.
    fn bias_action(&mut self, ix: usize, action: Command, shown: &Bias, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(ix).cloned() else { return };
        self.selected = ix;
        self.moved = true;
        self.hovered = None;
        self.look(false, cx);
        let done = match action {
            Command::FavoriteFolder if folder_of(&item).is_none() => {
                crate::log!("spotlight: no folder to favor");
                return self.show_error(format!("{} isn't in a folder.", item.title), cx);
            }
            Command::Pin | Command::Bury | Command::FavoriteFolder => bias::update(|b| flip(b, action, &item, shown)),
            Command::ResetRank => super::history::reset(&item.id),
            Command::Convert => {
                if let Some(h) = item.data::<FileHit>() {
                    super::shell::convert_file(h.path.clone(), window, cx);
                }
                return;
            }
            Command::CopyUrl => {
                use crate::clipboard::{ask, Do};
                match super::links::url_of(&item) {
                    // The tray copies it, as it does everything. A saved item may
                    // hold a key, so that stays out of the clipboard history too.
                    Some(url) => {
                        let saved = item.source == crate::saved_texts::SOURCE;
                        let asked = if saved { ask(Do::CopySaved, crate::saved_texts::name_of(&item.id).unwrap_or_default()) } else { ask(Do::CopyUrl, &url) };
                        match asked {
                            Ok(()) => super::hide(),
                            Err(e) => {
                                crate::log!("spotlight: could not copy a URL");
                                self.show_error(e, cx);
                            }
                        }
                    }
                    None => {
                        crate::log!("spotlight: no URL to copy");
                        self.show_error(format!("{} has no URL.", item.title), cx);
                    }
                }
                return;
            }
            Command::Shortcut => {
                self.start_recording(item, window, cx);
                return;
            }
            Command::Nickname => {
                // The query box takes the nickname; Enter saves, Esc cancels.
                // From the file: the box can't be empty just because the
                // nicknames couldn't be read.
                let seen: Vec<String> = match bias::load() {
                    Ok(b) => b.nicks_of(&item.id).map(String::from).collect(),
                    Err(e) => {
                        crate::log!("spotlight: could not read the nicknames");
                        return self.show_error(e, cx);
                    }
                };
                let current = seen.first().cloned().unwrap_or_default();
                self.naming = Some(Naming { item, query: self.query(cx), seen });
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
                // The same keys again undo it, even before it's drawn.
                self.shown = bias::current();
                self.rerank(cx);
            }
            Err(e) => {
                crate::log!("spotlight: {action:?} failed");
                self.show_error(e, cx);
            }
        }
    }

    /// Starts recording a shortcut for `item`: the next key combination is
    /// its shortcut. The tray's shortcuts pause meanwhile, so it reaches us.
    fn start_recording(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        // Only items the tray can find again by id can be opened by a shortcut.
        let sources = super::sources::all(&crate::settings::load());
        if !sources.iter().find(|s| s.name() == item.source).is_some_and(|s| s.resolve(&item.id).is_some()) {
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
            match crate::settings::edit_confirmed(|_| false, |s| match hotkey {
                Some(h) => s.bind(h, saved),
                None => {
                    s.unbind(&saved);
                    Ok(None)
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
        let Some(Naming { item, query, seen }) = self.naming.take() else { return };
        let mut result = Ok(());
        if save {
            let typed = self.query(cx);
            let mut named = Ok(());
            let saving = bias::update(|b| named = name(b, &item, &typed, &seen));
            result = saving.and(named);
        }
        self.input.update(cx, |s, cx| s.set_value(query, window, cx));
        match result {
            Ok(()) => self.rerank(cx),
            Err(e) => {
                crate::log!("spotlight: could not save a nickname");
                self.show_error(e, cx);
            }
        }
    }

    /// Does what one of the bar's shortcuts is for, to the selected result.
    fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Open => self.enter(Activation::Open, window, cx),
            Command::Reveal => self.enter(Activation::Reveal, window, cx),
            Command::Admin => self.enter(Activation::Admin, window, cx),
            _ if self.items.is_empty() => {}
            _ => self.bias_action(self.selected, command, &self.shown.clone(), window, cx),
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
            let n = menu.entries.len();
            match ks.key.as_str() {
                "down" => menu.on = Some(menu.on.map_or(0, |i| (i + 1) % n)),
                "up" => menu.on = Some(menu.on.map_or(n - 1, |i| (i + n - 1) % n)),
                "enter" => {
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

    /// What can be said about an item, but for pinning, which has a button of
    /// its own: the row's menu.
    fn menu_entries(item: &Item, b: &Bias) -> Vec<(Command, &'static str, &'static str)> {
        let mut all = Vec::new();
        if item.data::<FileHit>().is_some_and(|h| !h.is_dir && super::convert::takes(&h.path)) {
            all.push((Command::Convert, "refresh-cw", "Convert"));
        }
        if super::links::url_of(item).is_some() {
            all.push((Command::CopyUrl, "link", "Copy URL"));
        }
        all.extend([
            (Command::Nickname, "tag", if b.nicks_of(&item.id).next().is_some() { "Change nickname" } else { "Give a nickname" }),
            (Command::Shortcut, "keyboard", "Set a shortcut"),
        ]);
        if let Some(f) = folder_of(item) {
            all.push((Command::FavoriteFolder, "folder-heart", if b.is_favorite_folder(&f) { "Stop favoring its folder" } else { "Favor its folder" }));
        }
        all.push((Command::Bury, "arrow-down", if b.is_buried(&item.id) { "Stop pushing down" } else { "Push to the back" }));
        if super::history::total(&item.id) > 0 {
            all.push((Command::ResetRank, "rotate-ccw", "Reset its rank"));
        }
        all
    }

    fn open_menu(&mut self, ix: usize, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.select(ix, cx);
        let Some(item) = self.items.get(ix) else { return };
        let shown = bias::current();
        self.menu = Some(Menu { id: item.id.clone(), entries: Self::menu_entries(item, &shown), at, on: None, shown });
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    /// Does what the menu's entry `n` says, to the item it was opened for.
    fn pick(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else { return };
        cx.notify();
        let ix = self.items.iter().position(|i| i.id == menu.id);
        if let (Some(ix), Some(entry)) = (ix, menu.entries.get(n)) {
            self.bias_action(ix, entry.0, &menu.shown, window, cx);
        }
    }

    /// The menu, over everything: a click elsewhere only closes it.
    fn menu_layer(&self, menu: &Menu, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (muted, accent) = (theme.muted_foreground, theme.accent);
        let entries: Vec<_> = menu
            .entries
            .iter()
            .enumerate()
            .map(|(n, &(command, icon, what))| {
                h_flex()
                    .id(("menu", n))
                    .h(px(MENU_ROW))
                    .px_2()
                    .gap_2()
                    .rounded(px(6.))
                    .when(menu.on == Some(n), |d| d.bg(accent))
                    .hover(move |s| s.bg(accent))
                    .child(super::views::icon(icon).size(px(15.)).text_color(muted))
                    .child(div().flex_1().child(what))
                    .children(keys::hint(command).map(|k| div().text_xs().text_color(muted).child(k)))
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
        let button = |id: &'static str, icon: &'static str, on: bool, what: &'static str, command: Option<Command>| {
            let tip = SharedString::from(command.and_then(keys::hint).map_or(what.to_string(), |keys| format!("{what} ({keys})")));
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
            .child(button("pin", "pin", pinned, if pinned { "Unpin" } else { "Pin to the top" }, Some(Command::Pin)).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.bias_action(ix, Command::Pin, &this.shown.clone(), window, cx);
                cx.stop_propagation();
            })))
            .child(button("more", "ellipsis", false, "More", None).on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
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
                if m.control {
                    // As Ctrl+Enter and Ctrl+Shift+Enter.
                    this.activate(if m.shift { Activation::Admin } else { Activation::Reveal }, window, cx);
                } else {
                    this.activate(Activation::Open, window, cx);
                }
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
        let menu = self.menu.as_ref().map_or(0., |m| m.entries.len() as f32 * MENU_ROW + 10. + 16.);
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
            [(Command::Open, "Open"), (Command::Reveal, "Show in folder"), (Command::Admin, "As admin"), (Command::Pin, "Pin"), (Command::Nickname, "Nickname")]
                .into_iter()
                .filter_map(|(c, what)| key_hint(c, what, cx))
                .collect()
        };
        let said = if self.errors.is_empty() { self.notice.as_deref().map(crate::base::redact::text) } else { Some(self.errors.join(" · ")) };
        chrome::footer(said.as_deref(), hints, cx)
    }
}

impl Render for Bar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let b = bias::current();
        self.shown = b.clone();
        let rows: Vec<_> = self.items.iter().enumerate().map(|(ix, item)| self.render_row(ix, item, &b, cx).into_any_element()).collect();
        let empty = self.no_results().then(|| chrome::message("search", "No results", cx));
        let list = (self.panel || self.rows() > 0).then(|| div().id("results").size_full().py(px(LIST_PAD)).overflow_y_scroll().track_scroll(&self.scroll).children(empty).children(rows));
        let footer = self.has_footer().then(|| self.footer(cx));
        let menu = self.menu.as_ref().map(|m| self.menu_layer(m, cx));
        let theme = cx.theme();
        let chip = |text: String, bg: Hsla| div().flex_shrink_0().max_w(px(220.)).truncate().px_2().py_0p5().rounded(px(6.)).bg(bg).text_sm().child(text).into_any_element();
        let (icon, extras) = match (&self.recording, &self.naming) {
            (Some(item), _) => ("keyboard", vec![chip(format!("Shortcut for {}", item.title), theme.primary.opacity(0.18))]),
            (None, Some(Naming { item, .. })) => ("tag", vec![chip(format!("Nickname for {}", item.title), theme.secondary)]),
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

/// The action, if the tray launches something for it. All the bar hears is
/// that the tray took it, maybe before a UAC prompt is even up, so the tray
/// counts the pick.
fn tray_launch(action: Option<Global>) -> Option<Global> {
    action.filter(|a| a.how == How::Launch)
}

/// A declined prompt leaves the bar as it was, with no error to display.
fn finish_launch(launching: &mut bool, outcome: LaunchOutcome) -> Option<Result<(), String>> {
    *launching = false;
    match outcome {
        LaunchOutcome::Opened => Some(Ok(())),
        LaunchOutcome::Declined => None,
        LaunchOutcome::Failed(e) => Some(Err(e)),
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{dragged, flip, height, name, saved, Bias, Command, FileHit, Item, FOOTER_H, HEADER_H, LIST_PAD, ROW_H};
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn declined_launch_clears_busy_without_a_pick_recent_search_or_notice() {
        use super::{finish_launch, record_open, LaunchOutcome};
        let done = crate::jobs::launch_then("test".into(), || LaunchOutcome::Declined);
        let outcome = crate::jobs::launched(futures::executor::block_on(done));
        let (mut history, mut recent) = (0, 0);
        record_open(&outcome, || {
            history += 1;
            recent += 1;
        });
        let mut launching = true;
        assert_eq!(finish_launch(&mut launching, outcome), None);
        assert!(!launching);
        assert_eq!((history, recent), (0, 0));
    }

    #[test]
    fn only_opened_items_count_as_picks_and_only_failures_show_errors() {
        use super::{finish_launch, record_open, LaunchOutcome};
        let mut picks = 0;
        let mut launching = true;
        record_open(&LaunchOutcome::Opened, || picks += 1);
        assert_eq!(finish_launch(&mut launching, LaunchOutcome::Opened), Some(Ok(())));
        assert!(!launching);
        launching = true;
        let failure = LaunchOutcome::Failed("failed".into());
        record_open(&failure, || picks += 1);
        assert_eq!(finish_launch(&mut launching, failure), Some(Err("failed".into())));
        assert!(!launching);
        assert_eq!(picks, 1);
    }

    /// "The tray took it" isn't "it opened".
    #[test]
    fn the_tray_counts_the_launches_it_does() {
        use super::tray_launch;
        let r = crate::core::registry::Registry::default();
        crate::register_commands(&r);
        let find = |id: &str| r.find(&format!("action:{id}")).unwrap().global();
        for id in ["terminal", "7zip", "zed", "zoom-room"] {
            assert_eq!(tray_launch(find(id)).map(|a| a.meta.id.clone()), Some(format!("action:{id}")));
        }
        for id in ["layout-swap", "ocr", "dictate", "settings"] {
            assert!(tray_launch(find(id)).is_none(), "{id}");
        }
        assert!(tray_launch(None).is_none()); // an app, a file
    }

    #[test]
    fn files_and_folders_drag_and_the_rest_does_not() {
        let hit = |path: &str, is_dir| FileHit { path: path.into(), is_dir, size: None, modified: None };
        let item = |data| Item::new("everything", "file", "x".into(), "x".into(), String::new(), 0, data);
        assert_eq!(dragged(&item(Arc::new(hit(r"C:\a\b.txt", false)))), [PathBuf::from(r"C:\a\b.txt")]);
        assert_eq!(dragged(&item(Arc::new(hit(r"C:\a", true)))), [PathBuf::from(r"C:\a")]);
        assert!(dragged(&item(Arc::new(()))).is_empty());
    }

    fn file(path: &str) -> Item {
        Item::new("everything", "file", path.into(), "x".into(), String::new(), 0, Arc::new(FileHit { path: path.into(), is_dir: false, size: None, modified: None }))
    }

    /// The button says "Pin to the top", so it never unpins; the same for the
    /// others, and the other way around.
    #[test]
    fn an_action_does_what_its_label_said() {
        let item = file(r"C:\a\b.txt");
        let blank = Bias::default(); // as after a failed read
        for action in [Command::Pin, Command::Bury, Command::FavoriteFolder] {
            let mut done = Bias::default();
            done.set_pinned(saved(&file(r"C:\other")), true);
            let undone = done.clone();
            flip(&mut done, action, &item, &blank);
            assert_ne!(done, undone, "{action:?}");
            let mut b = done.clone();
            flip(&mut b, action, &item, &blank); // it's so already
            assert_eq!(b, done, "{action:?}");
            flip(&mut b, action, &item, &done);
            assert_eq!(b, undone, "{action:?}");
            flip(&mut b, action, &item, &done); // undone already
            assert_eq!(b, undone, "{action:?}");
        }
    }

    #[test]
    fn an_empty_nickname_removes_only_those_that_were_seen() {
        let (item, other) = (file(r"C:\a"), file(r"C:\b"));
        let mut b = Bias::default();
        name(&mut b, &item, "one", &[]).unwrap();
        name(&mut b, &other, "two", &[]).unwrap();
        name(&mut b, &item, " ", &[]).unwrap();
        assert_eq!(b.nicks.len(), 2);
        // While the box was open with "one" and "two", Settings gave "two" to
        // the other item and added "three".
        let seen = ["one".to_string(), "two".to_string()];
        name(&mut b, &item, "three", &seen).unwrap();
        name(&mut b, &item, " ", &seen).unwrap();
        assert!(b.nicks_of(&item.id).eq(["three"]) && b.nicks_of(&other.id).eq(["two"]));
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
