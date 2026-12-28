//! The search window's Search mode: the query box and, under it, the
//! results; the window is only as tall as they need. A selected text or image
//! file is previewed beside them (`preview`). It only wires the layers together:
//! `search::session` finds, orders and says when Enter opens, `edits` reads and
//! writes the user's files, `views` draw, `chrome` frames.

use super::bias::Bias;
use super::chrome::{self, FOOTER_H, HEADER_H, LIST_PAD, ROW_H};
use super::preview::{self, Content, Preview};
use super::watch::Watch;
use crate::base::notices::Problem;
use crate::core::commands::{Act, After, Meta, Offer};
use crate::core::refs::Place;
use crate::core::registry;
use crate::base::messages::{mark_recording, to_tray, Recorder, ToTray, STILL_PAUSED};
use crate::bindings::{self, Binding, Recorded, Where};
use crate::settings::{describe, Hotkey};
use super::edits::{self, Bound, NotBound, Ready};
use super::keys;
use crate::ui::list::{Change, List, Owner, Policy};
use crate::ui::searching::{bottom, Bottom, Searcher};
use super::names::NameBox;
use super::offers::{self, saved, Target};
use crate::search::item::Item;
use crate::search::rank::Ranked;
use crate::search::session::{self, Eligible, Session, Show, Step};
use crate::search::source::{ADMIN, OPEN, REVEAL};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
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

/// A shortcut being recorded.
struct Recording {
    item: Item,
    /// The keys were pressed, and it's being saved.
    saving: bool,
}

/// Ranking can start a preview too. Both tasks belong to one opening.
#[derive(Default)]
struct PreviewWork {
    opening: Option<super::shell::Session>,
    _rank: Option<Task<()>>,
    _look: Option<Task<()>>,
}

impl PreviewWork {
    fn current(&self) -> Option<super::shell::Session> {
        self.opening.as_ref().filter(|s| s.is_current()).map(|_| super::session())
    }

    fn close(&mut self) {
        *self = Self::default(); // dropping both tasks cancels them
    }
}

pub(crate) struct Bar {
    list: List<Ranked, Target>,
    /// The query, what was found for it, and an Enter pressed too early for that:
    /// its command. While a name is typed the query isn't in the box.
    session: Session<Arc<Meta>>,
    _search: Option<Task<()>>,
    errors: Vec<String>,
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
    previews: PreviewWork,
    /// A nickname is typed in the query box.
    naming: Option<NameBox>,
    /// The bias the rows are drawn with, a pin that's being saved included. It
    /// comes with them, as reading it may take the disk.
    shown: Arc<Bias>,
    /// The changes being saved: until then `shown` knows better than the file.
    saving: usize,
    /// The keys go to `focus` (the window), not the query box.
    recording: Option<Recording>,
    focus: FocusHandle,
    /// The shortcuts, read again whenever the bar shows.
    bindings: Vec<Binding>,
    /// A line about what just happened (a shortcut set or moved).
    notice: Option<String>,
    /// The recent searches, newest first, as they were when the bar opened.
    recent: Vec<String>,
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
        keys::set_current(crate::settings::get().window_bindings());
        Bar {
            list,
            session: Session::new(LIMIT, Eligible::All),
            _search: None,
            errors: Vec::new(),
            launching: false,
            preview: None,
            watch: cx.new(|_| Watch::new(false)),
            panel: false,
            looking: None,
            previews: PreviewWork::default(),
            naming: None,
            shown: Arc::default(),
            saving: 0,
            recording: None,
            focus: cx.focus_handle(),
            // The process has just read them. They're read again as it opens.
            bindings: crate::settings::get().bindings,
            notice: None,
            recent: Vec::new(),
            browsing: None,
            left: None,
            pointer: None,
        }
    }

    /// The window opened in this mode, or switched to it.
    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.previews.opening = Some(super::session());
        (self.browsing, self.left) = (None, None);
        self.pointer = None;
        self.list.hover(None);
        let read = edits::opened();
        cx.spawn(async move |this, cx| {
            let Some(read) = read.await else { return };
            let _ = this.update(cx, |this, cx| {
                (this.bindings, this.recent) = (read.bindings, read.recent);
                cx.notify();
            });
        })
        .detach();
        self.list.input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.look(true, cx); // it may have been edited since
        // So may the results, and their pins: a saved item was renamed in
        // Settings, say.
        self.search(window, cx);
        cx.notify();
    }

    /// The window closed, or switched to the other mode.
    pub(crate) fn closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.previews.close();
        self._search = None;
        self.panel = false;
        self.list.close_menu();
        self.list.hover(None);
        self.looking = None;
        self.set_preview(None, cx);
        cx.notify(); // narrow again, preview or not
        (self.browsing, self.left) = (None, None);
        self.launching = false;
        self.notice = None;
        self.session.close();
        self.stop_recording(window, cx);
        self.errors.retain(|e| e != STILL_PAUSED); // not by the next time it opens
        self.stop_naming(window, cx);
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
            let recent = &self.recent;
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
        let recent = &self.recent;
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

    /// Searches for what's in the box.
    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._search = self.find(self.query(cx), window, cx);
        if self.session.is_stale() {
            self.list.follow();
            self.notice = None;
        }
    }

    fn show(&mut self, Show { rows, fresh, bias, again }: Show, cx: &mut Context<Self>) {
        if fresh {
            self.notice = None;
        }
        self.list.results(rows, &self.session.says(), if fresh { Change::Reset(None) } else { Change::Refresh });
        self.errors.clear();
        if self.saving == 0 && !again {
            self.shown = bias;
        }
        self.previews._rank = None; // it was of other rows
        if again {
            self.rerank(cx);
        }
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
        let Some(opening) = self.previews.current() else { return };
        let hit = self.looked_at().and_then(|i| self.session.sources().preview(i)).filter(preview::could);
        let Some((key, size)) = hit.map(|h| (preview::key(&h), h.size)) else {
            self.looking = None;
            self.previews._look = None;
            if self.list.all().is_empty() {
                self.set_preview(None, cx);
            } else if self.preview.is_some() {
                self.previews._look = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SETTLE).await;
                    if opening.is_current() {
                        let _ = this.update(cx, |this, cx| this.set_preview(None, cx));
                    }
                }));
            }
            return;
        };
        if self.looking.as_ref() == Some(&key) {
            return;
        }
        if !again && self.preview.as_ref().is_some_and(|p| p.key == key) {
            self.looking = None;
            self.previews._look = None;
            return;
        }
        self.looking = Some(key.clone());
        let open = self.panel;
        let passing = self.list.hovered().is_some(); // the mouse, over rows on its way
        let svg = cx.svg_renderer();
        self.previews._look = Some(cx.spawn(async move |this, cx| {
            if !open || passing {
                cx.background_executor().timer(SETTLE).await;
            }
            if !opening.is_current() {
                return;
            }
            let load = Box::pin(preview::load(key.0.clone(), svg));
            // The file before it stays meanwhile, unless this one is slow.
            let slow = cx.background_executor().timer(Duration::from_millis(250));
            let content = match futures::future::select(load, slow).await {
                futures::future::Either::Left((content, _)) => content,
                futures::future::Either::Right((_, load)) => {
                    if open && opening.is_current() {
                        let waiting = Preview { key: key.clone(), size, content: Content::Loading };
                        let _ = this.update(cx, |this, cx| this.set_preview(Some(waiting), cx));
                    }
                    load.await
                }
            };
            if !opening.is_current() {
                return;
            }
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
        self.list.all().is_empty() && self.list.read_error().is_none() && self.errors.is_empty() && self.notice.is_none() && self.session.is_all()
    }

    fn target(&self, item: Item) -> Target {
        Target::new(item, self.shown.clone(), self.session.sources())
    }

    /// What can be done with it now.
    fn offers(&self, target: &Target) -> Vec<Offer> {
        offers::offers(registry::shared(), self.session.sources(), target, self.session.shown_for())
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
        let target = self.target(row.item);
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
                edits::picked(self.session.shown_for().into(), target.item.id);
                super::shell::switch_to(mode, window, cx);
            }
            Act::Work(work) => {
                self.launching = true;
                let opening = super::session();
                // The rows may still be for another query than the box has.
                let (typed, query, item) = (self.session.query().to_string(), self.session.shown_for().to_string(), saved(&target.item));
                let id = item.id.clone();
                let done = keys::work(&meta, edits::if_there(item, work));
                cx.spawn_in(window, async move |this, cx| {
                    let result = done.await;
                    if counts(&result) {
                        // Also if the window has closed: it's still this query's.
                        edits::picked(query, id);
                    }
                    if opening.is_current() {
                        let _ = this.update(cx, |this, cx| this.worked(&typed, result, cx));
                    }
                })
                .detach();
            }
        }
    }

    fn worked(&mut self, query: &str, result: Result<After, Problem>, cx: &mut Context<Self>) {
        self.launching = false;
        if self.session.query() != query {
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
                edits::log("spotlight: a result's command failed");
                self.show_error(why, cx);
            }
        }
    }

    /// What's known of the results is another: a pin, a nickname, a rank.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.errors.clear();
        self.session.changed();
        self.rerank(cx);
    }

    /// Orders the shown results again (after the bias changed), keeping the
    /// selection on the same item.
    fn rerank(&mut self, cx: &mut Context<Self>) {
        let Some(opening) = self.previews.current() else { return };
        let (query, rows) = (self.session.shown_for().to_string(), self.list.all().to_vec());
        let done = cx.background_executor().spawn(async move { session::ranked(&query, rows) });
        // Dropped if there are other rows before it's done.
        self.previews._rank = Some(cx.spawn(async move |this, cx| {
            let (rows, bias) = done.await;
            if !opening.is_current() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.list.reorder(|all| *all = rows);
                if this.saving == 0 {
                    this.shown = bias;
                }
                this.look(false, cx);
                cx.notify();
            });
        }));
    }

    /// What needs this window, or changes the user's files ([`Act::Host`]).
    fn host(&mut self, id: &str, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let row = target.item.id.clone();
        self.select(&row, cx);
        if id == offers::CONVERT {
            if let Some(file) = target.file {
                super::shell::convert_files(vec![file.path], window, cx);
            }
            return;
        }
        // Shown at once, and the same keys again undo it, however long the disk
        // takes. If it can't be saved, it's as the file says again.
        let mut shown = (*self.shown).clone();
        if offers::flip(&mut shown, id, &target).is_ok() {
            self.shown = Arc::new(shown);
            cx.notify();
        }
        let edits = ![offers::SHORTCUT, offers::NICKNAME].contains(&id); // these come after more keys
        self.saving += usize::from(edits);
        let (opening, typed) = (super::session(), self.session.query().to_string());
        let done = edits::host(id.to_string(), target, self.session.sources().clone());
        cx.spawn_in(window, async move |this, cx| {
            let ready = done.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving -= usize::from(edits);
                // The box is only taken over if the user still means that row.
                let same = opening.is_current() && this.session.query() == typed && this.list.current().is_some_and(|r| r.id == row);
                let free = this.naming.is_none() && this.recording.is_none();
                match ready {
                    Ok(Ready::Record(item)) if same && free => this.start_recording(item, window, cx),
                    Ok(Ready::Name(name)) if same && free => this.start_naming(name, window, cx),
                    Ok(Ready::Record(_) | Ready::Name(_)) => {}
                    Ok(Ready::Changed) => this.changed(cx),
                    Err(e) => {
                        if edits {
                            this.changed(cx); // it isn't as it was shown
                        }
                        this.show_error(e, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// The query box takes the nickname; Enter saves, Esc cancels.
    fn start_naming(&mut self, name: NameBox, window: &mut Window, cx: &mut Context<Self>) {
        let current = name.nick().to_string();
        self.session.chose(); // Enter is for the name now
        self.naming = Some(name);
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
        self.session.chose();
        self.recording = Some(Recording { item, saving: false });
        self.errors.clear();
        self.notice = None;
        window.focus(&self.focus, cx);
        mark_recording(super::find(), true);
        to_tray(&ToTray::PauseHotkeys(Some(Recorder::Search)));
        cx.notify();
    }

    /// Sets the item's shortcut to `hotkey`, or removes it (None), and ends
    /// recording once that's saved.
    fn record(&mut self, hotkey: Option<Hotkey>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = &mut self.recording else { return };
        recording.saving = true;
        let id = recording.item.id.clone();
        let opening = super::session();
        let done = edits::bind(recording.item.clone(), hotkey);
        cx.spawn_in(window, async move |this, cx| {
            let bound = done.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let waiting = this.recording.as_mut().filter(|r| opening.is_current() && r.saving && r.item.id == id);
                let Some(recording) = waiting else {
                    if let Some(message) = dismissed_binding(bound) {
                        crate::ui::notify(message, crate::ui::Kind::Error);
                    }
                    return;
                };
                match bound {
                    Err(NotBound::Taken(e)) => {
                        recording.saving = false; // try another combination
                        return this.show_error(e, cx);
                    }
                    Err(NotBound::Failed(e)) => this.errors = vec![crate::base::redact::text(&e)],
                    Ok(Bound { notice, warning, bindings }) => {
                        this.bindings = bindings;
                        this.notice = Some(notice);
                        this.errors = warning.into_iter().collect();
                    }
                }
                // After the reload, so the tray registers the new set.
                this.stop_recording(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn stop_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recording.take().is_none() {
            return;
        }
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

    /// Ends nickname typing: the query is back in the box. What was typed instead,
    /// if a name was.
    fn stop_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<(NameBox, String)> {
        let name = self.naming.take()?;
        let (typed, query) = (self.query(cx), self.session.query().to_string());
        self.list.input.update(cx, |s, cx| s.set_value(query, window, cx));
        cx.notify();
        Some((name, typed))
    }

    fn save_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, typed)) = self.stop_naming(window, cx) else { return };
        self.saving += 1;
        let done = edits::name(name, typed);
        cx.spawn(async move |this, cx| {
            let saved = done.await;
            let _ = this.update(cx, |this, cx| {
                this.saving -= 1;
                this.changed(cx);
                if let Err(e) = saved {
                    this.show_error(e, cx);
                }
            });
        })
        .detach();
    }

    /// One of the bar's keys was pressed: those that open wait for the results, if
    /// the rows are still for the query before this one.
    fn run(&mut self, command: Arc<Meta>, window: &mut Window, cx: &mut Context<Self>) {
        if [OPEN, REVEAL, ADMIN].contains(&command.id.as_str()) {
            let step = self.session.enter(command, self.list.moved());
            self.step(step, window, cx);
        } else {
            self.act(&command, window, cx);
        }
    }

    pub(crate) fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ks.modifiers;
        if let Some(recording) = &self.recording {
            cx.stop_propagation();
            if recording.saving {
                return;
            }
            match bindings::record(&ks.key, m.control, m.alt, m.shift, m.platform, Where::Anywhere) {
                Recorded::Wait => {}
                Recorded::Cancel => self.stop_recording(window, cx),
                Recorded::Clear => self.record(None, window, cx),
                Recorded::Set(h) => self.record(Some(h), window, cx),
                Recorded::Refused(why) => {
                    edits::log("spotlight: shortcut refused");
                    self.show_error(why.into(), cx);
                }
            }
            return;
        }
        if self.naming.is_some() {
            match ks.key.as_str() {
                "enter" => self.save_name(window, cx),
                "escape" => drop(self.stop_naming(window, cx)),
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
        Some(Target { item: row.item.clone(), file: self.session.sources().preview(row), ..target.clone() })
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
            return (chrome::WIDTH, chrome::HEIGHT); // as the History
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
        let hints: Vec<Div> = if self.naming.is_some() {
            vec![say("Enter saves · Esc cancels")]
        } else if self.recording.is_some() {
            vec![say("Press the keys · Backspace removes · Esc cancels")]
        } else if self.list.all().is_empty() {
            vec![]
        } else {
            // Only what this result has.
            let offers = self.list.current().map_or(Vec::new(), |i| self.offers(&self.target(i.item.clone())));
            [(OPEN, "Open"), (REVEAL, "Show in folder"), (ADMIN, "As admin"), (offers::PIN, "Pin"), (offers::NICKNAME, "Nickname")]
                .into_iter()
                .filter(|(id, _)| offers.iter().any(|o| o.meta.id == *id))
                .filter_map(|(c, what)| key_hint(c, what, cx))
                .collect()
        };
        // In a narrow bar with no results only the footer is drawn.
        let warning = if self.panel { self.list.warning() } else { self.list.read_error() };
        let said = if !self.errors.is_empty() {
            Some(self.errors.join(" · "))
        } else {
            self.notice.as_deref().map(crate::base::redact::text)
        };
        let Bottom { says, hints: keys, fix } = bottom(&self.session, said, warning.map(str::to_string), self.naming.is_some() || self.recording.is_some());
        let fix = fix.map(|fix| self.fix_button(fix, cx));
        chrome::footer(says.as_deref(), if keys { hints } else { vec![] }, cx).children(fix)
    }
}

impl Searcher for Bar {
    type Press = Arc<Meta>;

    fn session(&mut self) -> &mut Session<Arc<Meta>> {
        &mut self.session
    }

    fn step(&mut self, Step { show, act }: Step<Arc<Meta>>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(show) = show {
            self.show(show, cx);
        }
        if let Some(command) = act {
            self.act(&command, window, cx);
        }
    }

    fn mended(&mut self, result: Result<After, Problem>, window: &mut Window, cx: &mut Context<Self>) {
        match repaired(&self.session, result) {
            Ok(Some(query)) => self._search = self.find(query, window, cx),
            Ok(None) => {}
            Err(why) => self.show_error(why, cx),
        }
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
        self.session.chose();
        self.look(false, cx);
    }

    fn menu(&self) -> Option<(Target, Vec<Offer>)> {
        let target = self.target(self.list.current()?.item.clone());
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
        let content = super::views::row(item, cx);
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
                let (this, sources) = (cx.weak_entity(), this.session.sources().clone());
                crate::drag::press(ev.position, move || sources.files(&item), move |e, cx| {
                    edits::log("spotlight: could not drag a result");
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
            (Some(Recording { item, .. }), _) => ("keyboard", vec![chip(format!("Shortcut for {}", item.title), theme.primary.opacity(0.18))]),
            (None, Some(name)) => ("tag", vec![chip(format!("Nickname for {}", name.item().title), theme.secondary)]),
            _ => ("search", vec![]),
        };
        chrome::frame(cx)
            .track_focus(&self.focus)
            .child(chrome::header(icon, &self.list.input, extras, cx))
            .when_some(list, |d, list| {
                let side = match &self.preview {
                    Some(p) => Some(self.preview_panel(p, cx).into_any_element()),
                    // Nothing to preview: what it is, at least.
                    None => self.looked_at().map(|i| h_flex().size_full().p_8().items_center().child(super::views::row(i, cx)).into_any_element()),
                };
                d.child(chrome::line(cx)).child(if self.panel { chrome::body(list, side, cx) } else { div().flex_1().min_h_0().child(list) })
            })
            .when_some(footer, |d, footer| d.child(chrome::line(cx)).child(footer))
            .children(menu)
    }
}

/// Once the recorder is gone, a failure needs a toast instead of its footer.
fn dismissed_binding(bound: Result<Bound, NotBound>) -> Option<String> {
    match bound {
        Err(NotBound::Taken(e) | NotBound::Failed(e)) => Some(e),
        Ok(bound) => bound.warning,
    }
}

/// The input may be a nickname by the time the repair finishes.
fn repaired<W>(session: &Session<W>, result: Result<After, Problem>) -> Result<Option<String>, String> {
    match next(result) {
        Next::Refresh | Next::Hide => Ok(Some(session.query().to_string())),
        Next::Stay => Ok(None),
        Next::Say(why) => Err(why),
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
    use super::{chosen, counts, height, next, After, Bias, Item, Next, Target, FOOTER_H, HEADER_H, LIST_PAD, ROW_H};
    use crate::core::registry::Registry;
    use crate::saved_texts::tests::now_with;
    use crate::search::registry::Sources;
    use crate::search::source::Source;
    use crate::features::saved::search::Texts;
    use std::sync::Arc;

    #[test]
    fn a_dismissed_recorder_still_reports_failures() {
        use super::{dismissed_binding, Bound, NotBound};
        for error in [NotBound::Taken("conflict".into()), NotBound::Failed("conflict".into())] {
            assert_eq!(dismissed_binding(Err(error)).as_deref(), Some("conflict"));
        }
        let saved = |warning| Ok(Bound { notice: "set".into(), bindings: vec![], warning });
        assert_eq!(dismissed_binding(saved(Some("not applied".into()))).as_deref(), Some("not applied"));
        assert_eq!(dismissed_binding(saved(None)), None);
    }

    #[test]
    fn a_repair_refreshes_the_search_even_if_the_box_is_now_a_nickname() {
        use crate::search::session::{Eligible, Session};
        let mut session = Session::<()>::new(9, Eligible::All);
        session.search("notes".into());
        session.chose(); // the nickname editor takes the box
        for after in [After::Changed, After::Hide, After::Opened] {
            let refresh = super::repaired(&session, Ok(after)).unwrap().unwrap();
            session.search(refresh);
            assert_eq!(session.query(), "notes");
        }
        assert_eq!(super::repaired(&session, Ok(After::Stay)), Ok(None));
    }

    #[test]
    fn a_late_edit_cannot_restart_previews_while_hidden() {
        let mut work = super::PreviewWork {
            opening: Some(crate::spotlight::session()),
            _rank: Some(gpui_kit::Task::ready(())),
            _look: Some(gpui_kit::Task::ready(())),
        };
        assert!(work.current().is_some());
        work.close();
        assert!(work._rank.is_none() && work._look.is_none() && work.current().is_none());
    }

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

    #[test]
    fn synchronous_logging_stays_off_the_window_thread() {
        for source in [include_str!("bar.rs"), include_str!("../ui/searching.rs"), include_str!("../search/session.rs").split("impl Asked {").next().unwrap()] {
            let ui = source.split("mod tests {").next().unwrap();
            assert!(!ui.contains("crate::log!") && !ui.contains("crate::log::write"));
        }
    }

    /// These may wait for a disk. The rows and the pins they're drawn with come
    /// from a worker (`search::session`), and the rest from `edits`.
    #[test]
    fn the_window_s_thread_never_reads_a_file() {
        let code = |source: &'static str| source.split("mod tests {").next().unwrap();
        let bar = code(include_str!("bar.rs")).replace("use super::bias::Bias;", ""); // what a pin is, not the file
        for reads in ["bias::", "history::", "recent::", "still_there(", "is_lasting(", "resolve(", "read_shortcuts(", "load(&", "try_load(", "edit_confirmed(", "check_free(", "record_pick("] {
            assert!(!bar.contains(reads), "{reads}");
        }
        for reads in ["bias::", "is_lasting(", "resolve(", "sources::all("] {
            assert!(!code(include_str!("../settings_ui/picker.rs")).contains(reads), "{reads}");
            assert!(!code(include_str!("../ui/searching.rs")).contains(reads), "{reads}");
        }
        // Settings → Search, its ranking and the saved items' nicknames: all by `edits`.
        for page in [include_str!("../settings_ui/search.rs"), include_str!("../settings_ui/ranking.rs"), include_str!("../settings_ui/texts.rs")] {
            for reads in ["bias::current", "bias::look", "bias::load", "bias::update", "bias::try_update", "names::in_file", "names::remove", "name_in_file(", "history::reset", "history::all", "recent::", "crate::log!"] {
                assert!(!code(page).contains(reads), "{reads}");
            }
        }
        // The settings are read and saved there too, and what else a row shows is
        // looked up on a worker.
        for page in [include_str!("../settings_ui/mod.rs"), include_str!("../settings_ui/shortcuts.rs"), include_str!("../settings_ui/tools.rs"), include_str!("../settings_ui/fields.rs")] {
            for reads in ["settings::load", "try_load(", "edit_confirmed(", "settings::edit(", "startup::enabled(", "elevate::status(", "crate::log::write"] {
                assert!(!code(page).contains(reads), "{reads}");
            }
        }
        // The History reads the shortcuts on a worker, and only uses them here.
        let history = code(include_str!("../ui/history/pane.rs"));
        assert!(!history.contains("read_shortcuts(") && !history.contains("try_load(") && !history.contains("bias::"));
        assert!(history.lines().filter(|l| l.contains("load_shortcuts(")).all(|l| l.contains("background_spawn(")));
        let list = include_str!("../ui/list.rs");
        for drawn in ["fn view<", "fn draw(", "fn menu_layer<"] {
            let body = list.split(drawn).nth(1).unwrap().split("\n    }").next().unwrap();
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
