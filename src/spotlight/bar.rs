//! The search window's Search mode: the query box and, under it, the
//! results; the window is only as tall as they need. A selected text or image
//! file is previewed beside them (`preview`). It only wires the layers together: `engine`
//! (sources + ranker) finds and orders, `views` draw, `chrome` frames.

use super::bias::{self, Bias};
use super::chrome::{self, FOOTER_H, HEADER_H, LIST_PAD, ROW_H};
use super::preview::{self, Content, Preview};
use super::watch::Watch;
use crate::base::notices::Problem;
use crate::core::commands::{Act, After, Meta, Offer};
use crate::core::refs::Place;
use crate::core::registry;
use crate::base::messages::{mark_recording, to_tray, Recorder, ToTray, NOT_APPLIED, STILL_PAUSED};
use crate::bindings::{self, Binding, Recorded, Where};
use crate::jobs::record_pick;
use crate::settings::{describe, Hotkey};
use super::keys;
use crate::ui::list::{Change, List, Owner, Policy};
use super::names::NameBox;
use super::offers::{self, name_box, saved, Target};
use crate::features::saved::still_there;
use crate::saved_texts::now as saved_now;
use crate::search::engine;
use crate::search::item::Item;
use crate::search::rank::{Ranked, Ranker, Relevance};
use crate::search::registry::Sources;
use crate::search::source::{ADMIN, OPEN, REVEAL};
use super::view::Views;
use gpui_kit::component::button::Button;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Sizable as _};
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

/// A nickname being typed.
struct Naming {
    name: NameBox,
    /// The query to go back to.
    query: String,
}

pub(crate) struct Bar {
    list: List<Ranked, Target>,
    ranker: Arc<dyn Ranker>,
    views: Views,
    /// Those of the last search: they opened, and offer what can be done with,
    /// the results.
    sources: Sources,
    errors: Vec<String>,
    /// What would help a source that couldn't answer, as a button.
    fix: Option<Offer>,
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
        let list = List::new(Policy::Follow, |i: &Ranked| &i.id, "Search apps, files and folders", window, cx);
        list.focus(window, cx);
        let mut bar = Bar {
            list,
            ranker: Arc::new(Relevance),
            views: super::views::standard(),
            sources: Sources::default(),
            errors: Vec::new(),
            fix: None,
            shown_for: String::new(),
            pending: false,
            held: None,
            enter: None,
            cancel: Arc::new(AtomicBool::new(false)),
            _search: None,
            launching: false,
            preview: None,
            watch: cx.new(|_| Watch::new(false)),
            panel: false,
            looking: None,
            _look: None,
            naming: None,
            shown: bias::current(),
            recording: None,
            focus: cx.focus_handle(),
            bindings: Vec::new(),
            notice: None,
            browsing: None,
            left: None,
            pointer: None,
        };
        bar.read_shortcuts();
        bar
    }

    /// The window opened in this mode, or switched to it.
    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.browsing, self.left) = (None, None);
        self.pointer = None;
        self.list.hover(None);
        self.read_shortcuts();
        self.list.input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.shown = bias::current(); // Settings may have changed it
        self.look(true, cx); // it may have been edited since
        // So may the results: a saved item was renamed in Settings, say.
        self.search(window, cx);
        cx.notify();
    }

    /// The window closed, or switched to the other mode.
    pub(crate) fn closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = false;
        self.list.close_menu();
        self.list.hover(None);
        (self.looking, self._look) = (None, None);
        self.set_preview(None, cx);
        cx.notify(); // narrow again, preview or not
        (self.browsing, self.left) = (None, None);
        self.launching = false;
        self.notice = None;
        self.enter = None;
        self.finish_recording(None, false, window, cx);
        self.errors.retain(|e| e != STILL_PAUSED); // not by the next time it opens
        if let Some(Naming { query, .. }) = self.naming.take() {
            self.list.input.update(cx, |s, cx| s.set_value(query, window, cx));
        }
    }

    fn read_shortcuts(&mut self) {
        self.bindings = super::read_shortcuts();
    }

    fn query(&self, cx: &App) -> String {
        self.list.query(cx)
    }

    /// Up and Down while browsing recent searches, or Up on the first result
    /// to start. Whether the key was taken.
    fn browse(&mut self, up: bool, ctrl: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(mut r) = self.browsing.clone() else {
            if !up || ctrl || self.list.index().unwrap_or(0) > 0 {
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
        self.list.input.update(cx, |s, cx| s.set_value(text, window, cx));
        self.search(window, cx);
    }

    /// The mouse went over a result: it's about the results now.
    fn stop_browsing(&mut self) {
        if let Some(r) = self.browsing.take() {
            self.left = Some(r);
        }
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Stop the search in flight; its results would be stale.
        self.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.held = None;
        self.enter = None;
        let text = self.query(cx);
        if text != self.shown_for {
            self.list.follow();
            self.notice = None;
        }
        if text.trim().is_empty() {
            self._search = None;
            self.show(text, engine::Outcome::empty(), false, cx);
            return;
        }
        let ranker = self.ranker.clone();
        self._search = Some(cx.spawn_in(window, async move |this, cx| {
            // The saved items and the settings are read afresh.
            let sources = cx.background_executor().spawn(async { super::sources::all(&crate::settings::load()) }).await;
            let _ = this.update(cx, |this, _| this.sources = sources.clone());
            let mut search = engine::Search::new(sources.clone(), text.clone(), engine::candidates(LIMIT), cancel, cx.background_executor().clone());
            while let Some(p) = search.next().await {
                if !p.show && !p.quick {
                    continue;
                }
                let outcome = engine::merge(&text, search.answers.iter().flatten(), &sources, ranker.as_ref(), LIMIT, |_| true);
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
            if p.done || engine::sure(self.list.all()) {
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
        if !self.held.as_ref().is_some_and(|o| engine::sure(&o.items)) {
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
        let errors = outcome.says();
        self.fix = outcome.fix().cloned();
        let change = if query == self.shown_for { Change::Refresh } else { Change::Reset(None) };
        self.list.results(outcome.items, &errors, change);
        self.shown = bias::current(); // they're ordered by it
        self.errors.clear();
        self.shown_for = query;
        self.pending = pending;
        self.look(false, cx);
        cx.notify();
    }

    /// The item to preview: the one the mouse is on, else the selected one.
    fn looked_at(&self) -> Option<&Ranked> {
        self.list.hovered().and_then(|id| self.list.rows().find(id)).or_else(|| self.list.current())
    }

    /// What's looked at may have changed: opens, changes or closes the preview.
    /// `again`: also if it's of this file already.
    fn look(&mut self, again: bool, cx: &mut Context<Self>) {
        let hit = self.looked_at().and_then(|i| self.sources.preview(i)).filter(preview::could);
        let Some((key, size)) = hit.map(|h| (preview::key(&h), h.size)) else {
            self.looking = None;
            self._look = None;
            if self.list.all().is_empty() {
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
        let passing = self.list.hovered().is_some(); // the mouse, over rows on its way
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
        self.list.all().is_empty() && self.list.read_error().is_none() && self.errors.is_empty() && self.notice.is_none() && !self.pending && !self.shown_for.trim().is_empty()
    }

    /// What can be done with it now.
    fn offers(&self, target: &Target) -> Vec<Offer> {
        offers::offers(registry::shared(), &self.sources, target, &self.shown_for)
    }

    /// A key, or a click that stands for one: does this to the selected result,
    /// as it's shown.
    fn act(&mut self, command: &Meta, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.list.current().cloned() else {
            if command.id == OPEN {
                self.mend(window, cx);
            }
            return;
        };
        let target = Target::new(row.item, self.shown.clone(), &self.sources);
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

    /// Does what would help the source that couldn't answer (start its program,
    /// say), and then searches again. The results that are there stay in use.
    fn mend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list.focus(window, cx);
        let Some(fix) = self.fix.take() else { return };
        let Act::Work(work) = fix.act.clone() else { return };
        self.errors.clear();
        self.notice = Some("One moment…".into());
        cx.notify();
        let (done, session) = (keys::work(&fix.meta, work), super::session());
        cx.spawn_in(window, async move |this, cx| {
            let result = done.await;
            if !session.is_current() {
                return; // it searches when it opens
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.notice = None;
                match next(result) {
                    Next::Refresh | Next::Hide => return this.search(window, cx),
                    Next::Stay => {}
                    Next::Say(why) => this.show_error(why, cx),
                }
                this.fix = Some(fix); // to try again
                cx.notify();
            });
        })
        .detach();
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
        self.list.reorder(|items| self.ranker.rank(&self.shown_for, items));
        self.look(false, cx);
        cx.notify();
    }

    /// What needs this window, or is done at once ([`Act::Host`]).
    fn host(&mut self, id: &str, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let item = saved(&target.item);
        self.select(&item.id, cx);
        if let Err(e) = still_there(&item, saved_now) {
            crate::log!("spotlight: a saved item isn't there any more");
            return self.show_error(e, cx);
        }
        let done = match id {
            offers::CONVERT => {
                if let Some(file) = target.file {
                    super::shell::convert_file(file.path, window, cx);
                }
                return;
            }
            offers::SHORTCUT => return self.start_recording(target.item, window, cx),
            offers::NICKNAME => return self.start_naming(&target.item, window, cx),
            offers::RESET => super::history::reset(&item.id),
            // Asked again in the edit: nothing removed it before then either.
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
        self.list.input.update(cx, |s, cx| {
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
        if !self.sources.is_lasting(&item) {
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
                still_there(&saved, saved_now)?;
                match hotkey {
                    Some(h) => s.bind(h, saved),
                    None => {
                        s.unbind(&saved);
                        Ok(Vec::new())
                    }
                }
            }) {
                Ok((_, taken, told)) => {
                    self.errors.clear();
                    self.notice = Some(match hotkey {
                        Some(h) if !taken.is_empty() => format!("{} now opens {} (it was for {}).", describe(h), item.title, crate::settings::titles(&taken)),
                        Some(h) => format!("{} now opens {}.", describe(h), item.title),
                        None => format!("{} has no shortcut now.", item.title),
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
        self.list.input.update(cx, |s, cx| s.focus(window, cx));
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
                still_there(&item, saved_now)?; // it may have been removed while typing
                edit(b)
            })
        };
        let result = if save { name.save(&typed, save_it) } else { Ok(()) };
        self.list.input.update(cx, |s, cx| s.set_value(query, window, cx));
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
        if self.menu_key(ks, window, cx) {
            return;
        }
        if let Some(command) = self.list.binding(Place::Search, ks, cx) {
            match command {
                Ok(command) => self.run(command, window, cx),
                Err(missing) => self.show_error(missing.text, cx),
            }
            cx.stop_propagation();
            return;
        }
        if matches!(ks.key.as_str(), "up" | "down") && !m.alt && !m.shift && self.browse(ks.key == "up", m.control, window, cx) {
            cx.stop_propagation();
            return;
        }
        if ks.key == "tab" {
            cx.stop_propagation(); // Keep focus in the query.
            return;
        }
        if ks.key == "escape" {
            (self.browsing, self.left) = (None, None);
        }
        self.navigate(&ks.key, window, cx);
    }

    /// The same result as it is by now, with what the user saw of it.
    fn now(&self, target: &Target) -> Option<Target> {
        let row = self.list.all().iter().find(|i| i.id == target.item.id && i.source == target.item.source)?;
        Some(Target { item: row.item.clone(), file: self.sources.preview(row), ..target.clone() })
    }

    /// At the end of a row: its shortcut if it has one, the pin, and the menu
    /// with the rest. The buttons show on the selected row and on the one
    /// under the mouse; elsewhere only the pin of a pinned item. Hidden ones
    /// keep their space, so a row's title doesn't shift.
    fn bias_controls(&self, ix: usize, item: &Item, b: &Bias, selected: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().primary;
        let pin_id = item.id.clone();
        let menu_id = item.id.clone();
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
            .child(button("pin", "pin", pinned, keys::tip(offers::pin_label(item, b), offers::PIN)).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.select(&pin_id, cx) {
                    this.click(offers::PIN, window, cx);
                }
                cx.stop_propagation();
            })))
            .child(button("more", "ellipsis", false, "More".into()).on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                this.open_menu(&menu_id, ev.position(), cx);
                cx.stop_propagation();
            })))
    }

    /// Rows under the query box: the results, else "No results", else none.
    fn rows(&self) -> usize {
        if self.no_results() { 1 } else { self.list.rows().len() }
    }

    /// Whether the bottom line shows: under results for their keys, or when
    /// there's something to say or a name or shortcut being given.
    fn has_footer(&self) -> bool {
        !self.list.all().is_empty() || self.list.read_error().is_some() || !self.errors.is_empty() || self.notice.is_some() || self.naming.is_some() || self.recording.is_some()
    }

    /// The window's size for what's shown. With a preview it's always as tall
    /// as it gets, so going through files doesn't change it.
    pub(crate) fn size(&self) -> (f32, f32) {
        if self.panel {
            return (chrome::WIDTH, chrome::HEIGHT); // as the histories
        }
        // An open menu has to fit: it can't leave the window.
        (WIDTH, height(self.rows(), self.has_footer()).max(self.list.menu_height()))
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
    fn footer(&self, cx: &mut Context<Self>) -> Div {
        use super::views::key_hint;
        let say = |text: &'static str| h_flex().child(text);
        let mut hints: Vec<Div> = if self.naming.is_some() {
            vec![say("Enter saves · Esc cancels")]
        } else if self.recording.is_some() {
            vec![say("Press the keys · Backspace removes · Esc cancels")]
        } else if self.list.all().is_empty() {
            vec![]
        } else {
            // Only what this result has.
            let offers = self.list.current().map_or(Vec::new(), |i| self.offers(&Target::new(i.item.clone(), self.shown.clone(), &self.sources)));
            [(OPEN, "Open"), (REVEAL, "Show in folder"), (ADMIN, "As admin"), (offers::PIN, "Pin"), (offers::NICKNAME, "Nickname")]
                .into_iter()
                .filter(|(id, _)| offers.iter().any(|o| o.meta.id == *id))
                .filter_map(|(c, what)| key_hint(c, what, cx))
                .collect()
        };
        if let Some(fix) = self.fix.as_ref().filter(|_| self.naming.is_none() && self.recording.is_none()) {
            let button = Button::new("fix").xsmall().outline().label(fix.label().to_string()).tooltip(fix.meta.subtitle.clone());
            hints.insert(0, h_flex().flex_shrink_0().child(button.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.mend(window, cx)))));
        }
        // In a narrow bar with no results only the footer is drawn.
        let warning = if self.panel { self.list.warning() } else { self.list.read_error() };
        let said = if !self.errors.is_empty() {
            Some(self.errors.join(" · "))
        } else {
            self.notice.as_deref().map(crate::base::redact::text).or_else(|| warning.map(str::to_string))
        };
        chrome::footer(said.as_deref(), hints, cx)
    }
}

impl Owner for Bar {
    type Row = Ranked;
    type Target = Target;

    fn list(&mut self) -> &mut List<Ranked, Target> {
        &mut self.list
    }

    fn query_changed(&mut self, _: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_some() {
            return cx.notify();
        }
        let value = self.query(cx);
        if [&self.browsing, &self.left].iter().any(|r| r.as_ref().is_some_and(|r| r.text != value)) {
            (self.browsing, self.left) = (None, None);
        }
        self.search(window, cx);
    }

    fn selected(&mut self, cx: &mut Context<Self>) {
        self.enter = None;
        self.look(false, cx);
    }

    fn menu(&self) -> Option<(Target, Vec<Offer>)> {
        let target = Target::new(self.list.current()?.item.clone(), self.shown.clone(), &self.sources);
        let offers = self.offers(&target);
        Some((target, offers))
    }

    fn pick(&mut self, target: Target, shown: &Offer, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.now(&target);
        let offer = chosen(now.as_ref().map(|t| self.offers(t)), &target, shown);
        self.perform(offer, now.unwrap_or(target), window, cx);
    }

    fn clicked(&mut self, ev: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.click_count() > 1 {
            return; // a double-click opens once, too
        }
        let m = ev.modifiers();
        let command = match (m.control, m.shift) {
            (true, true) => ADMIN,
            (true, false) => REVEAL,
            _ => OPEN,
        };
        self.click(command, window, cx);
    }

    fn row(&self, ix: usize, row: Stateful<Div>, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.list.rows().get(ix) else { return div().into_any_element() };
        let controls = self.bias_controls(ix, item, &self.shown, self.list.index() == Some(ix), cx);
        let content = self.views.get(item.kind).row(item, cx);
        let id = item.id.clone();
        let drag_id = id.clone();
        row.group(ROW_GROUP)
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                // Windows says the mouse moved, too, when the window changed under it.
                if this.pointer.replace(ev.position).is_some_and(|p| p != ev.position) {
                    this.stop_browsing();
                    if this.list.hover(Some(&id)) {
                        this.look(false, cx);
                    }
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                window.prevent_default(); // Keep the query focused after a cancelled drag.
                let Some(item) = this.list.rows().find(&drag_id).cloned() else { return };
                let (this, sources) = (cx.weak_entity(), this.sources.clone());
                crate::drag::press(ev.position, move || sources.files(&item), move |e, cx| {
                    crate::log!("spotlight: could not drag a result");
                    let _ = this.update(cx, |this, cx| this.show_error(e, cx));
                });
            }))
            .child(content)
            .child(controls)
            .into_any_element()
    }
}

impl Render for Bar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = (self.panel || self.rows() > 0).then(|| self.list.view("results", "search", if self.no_results() { "No results" } else { "" }, cx));
        let footer = self.has_footer().then(|| self.footer(cx));
        let menu = self.list.menu_layer(cx);
        let theme = cx.theme();
        let chip = |text: String, bg: Hsla| div().flex_shrink_0().max_w(px(220.)).truncate().px_2().py_0p5().rounded(px(6.)).bg(bg).text_sm().child(text).into_any_element();
        let (icon, extras) = match (&self.recording, &self.naming) {
            (Some(item), _) => ("keyboard", vec![chip(format!("Shortcut for {}", item.title), theme.primary.opacity(0.18))]),
            (None, Some(Naming { name, .. })) => ("tag", vec![chip(format!("Nickname for {}", name.item().title), theme.secondary)]),
            _ => ("search", vec![]),
        };
        chrome::frame(cx)
            .track_focus(&self.focus)
            .child(chrome::header(icon, &self.list.input, extras, cx))
            .when_some(list, |d, list| {
                let side = match &self.preview {
                    Some(p) => Some(self.preview_panel(p, cx).into_any_element()),
                    // Nothing to preview: what it is, at least.
                    None => self.looked_at().map(|i| h_flex().size_full().p_8().items_center().child(self.views.get(i.kind).row(i, cx)).into_any_element()),
                };
                d.child(chrome::line(cx)).child(if self.panel { chrome::body(list, side, cx) } else { div().flex_1().min_h_0().child(list) })
            })
            .when_some(footer, |d, footer| d.child(chrome::line(cx)).child(footer))
            .children(menu)
    }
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
    use super::offers::offers;
    use super::{chosen, counts, height, next, After, Bias, Item, Next, Sources, Target, FOOTER_H, HEADER_H, LIST_PAD, ROW_H};
    use crate::core::registry::Registry;
    use crate::saved_texts::tests::now_with;
    use crate::search::source::Source;
    use crate::features::saved::search::Texts;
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
        let texts = Texts::new(Ok(now_with(&[("site", "https://a.b")])), r);
        let target = |item: Item| Target::new(item, Arc::new(Bias::default()), &Sources::default());
        let site = target(texts.resolve("saved:1-1").unwrap());
        let sources = Sources::new([Arc::new(texts) as Arc<dyn Source>]);
        let menu = offers(r, &sources, &site, "");
        let entry = |id: &str| menu.iter().find(|o| o.meta.id == id).unwrap();
        assert_eq!(menu[0].meta.id, "search:open");
        assert_eq!(chosen(Some(menu.clone()), &site, entry("search:copy-url")).unwrap().meta.id, "search:copy-url");
        // It holds another text by now.
        let plain = Texts::new(Ok(now_with(&[("site", "no link")])), r);
        let now = offers(r, &sources, &target(plain.resolve("saved:1-1").unwrap()), "");
        assert_eq!(chosen(Some(now), &site, entry("search:copy-url")).err().unwrap().text, "\"Copy URL\" can't be done here.");
        assert_eq!(chosen(None, &site, entry("search:pin")).err().unwrap().text, "site isn't in the results any more.");
    }

    /// `bias::current` may look at the file, and read it.
    #[test]
    fn drawing_never_looks_at_the_bias_file() {
        let bar = include_str!("bar.rs").split("mod tests {").next().unwrap();
        let list = include_str!("../ui/list.rs");
        for (source, drawn) in [
            (bar, "fn render("), (bar, "fn row("), (bar, "fn bias_controls("), (bar, "fn footer("),
            (list, "fn view<"), (list, "fn draw("), (list, "fn menu_layer<"),
        ] {
            let body = source.split(drawn).nth(1).unwrap().split("\n    }").next().unwrap();
            assert!(!body.contains("bias::"), "{drawn}");
        }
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
