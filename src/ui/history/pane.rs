//! The search window's History mode: what was copied and what was dictated,
//! newest first, with the selected one shown beside the list. It asks the tray
//! for anything that changes a list or the clipboard.
//!
//! No file is read on this thread. The window opens on the rows it had, and
//! both lists are read again meanwhile; a key for the selected row waits until
//! then ([`Opening`]), so that Enter never copies what was the newest before.

use super::commands::{self, Chosen, Now, Step};
use super::playback::{Playback, Started};
use super::{copies, filtered, matching, opened, said, Entry, Filter, Opening, Part, Row, Snapshot, Source, FILTERS};
use crate::actions;
use crate::base::messages::{to_tray, Mode, SendResult, ToTray};
use crate::base::notices::Problem;
use crate::base::refs::CLIPBOARD;
use crate::clipboard::store as clips;
use crate::core::commands::{After, Meta, Offer};
use crate::core::content::Body;
use crate::core::refs::Place;
use crate::core::registry;
use crate::core::steps;
use crate::core::text::Kept;
use crate::dictation::store as dictations;
use crate::features::saved;
use crate::icons::{bundled, icon};
use crate::saved_texts::{self, store::{free_name, Name, What}};
use crate::settings;
use crate::spotlight::shell::{self, Pane};
use crate::spotlight::views::key_hint;
use crate::spotlight::{chrome, keys, session};
use crate::ui::list::{self, Change, List, Owner, Policy};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub(crate) struct History {
    /// A menu goes by the row as it was drawn.
    list: List<Row, Row>,
    snapshot: Snapshot,
    filter: Filter,
    opening: Opening,
    error: Option<String>,
    naming: Option<Naming>,
    playback: Playback,
    /// What a small copy button last did (the row's id, the command's), to show
    /// that it did.
    copied: Option<(String, String)>,
    /// The `dictate` shortcut, for when there are no dictations.
    dictate_keys: Option<String>,
    /// Only the latest read of a list counts, so a new one takes its place.
    reads: [Option<Task<()>>; 2],
    _keys: Option<Task<()>>,
    /// The wait for the end of what's playing.
    _plays: Option<Task<()>>,
}

/// A copy being saved: the query box takes its name.
struct Naming {
    copy: Arc<clips::Entry>,
    /// What was in the box before.
    query: String,
    /// Asked to be saved, which isn't done yet.
    saving: bool,
}

impl History {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            list: List::new(Policy::Stay, Row::id, "Search the history", window, cx),
            snapshot: Snapshot::default(),
            filter: Filter::All,
            opening: Opening::default(),
            error: None,
            naming: None,
            playback: Playback::new(),
            copied: None,
            dictate_keys: None,
            reads: [None, None],
            _keys: None,
            _plays: None,
        }
    }

    pub(crate) fn filter(&self) -> Filter {
        self.filter
    }

    /// What the first frame shows as it opens for `mode`: the rows it had, all
    /// anew.
    pub(crate) fn start(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.opening = Opening::begun();
        self.naming = None;
        self.error = None;
        self.copied = None;
        self.filter = Filter::of(mode);
        self.list.clear(window, cx);
        self.show(opened(), cx);
    }

    /// The tray changed this list, or found it changed.
    pub(crate) fn changed(&mut self, of: Source, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening.reads_news() {
            self.read(of, window, cx);
        }
    }

    fn read(&mut self, of: Source, window: &mut Window, cx: &mut Context<Self>) {
        type Take = Box<dyn FnOnce(&mut Snapshot) + Send>;
        let list = cx.background_spawn(async move {
            match of {
                Source::Clipboard => {
                    let list = told(clips::read(&clips::dir()));
                    Box::new(move |s: &mut Snapshot| s.copies(list)) as Take
                }
                Source::Dictation => {
                    let list = told(dictations::read(&dictations::dir()));
                    Box::new(move |s: &mut Snapshot| s.dictations(list)) as Take
                }
            }
        });
        self.reads[of as usize] = Some(cx.spawn_in(window, async move |this, cx| {
            let take = list.await;
            let _ = this.update_in(cx, |this, window, cx| {
                take(&mut this.snapshot);
                this.came(Part::List(of), window, cx);
            });
        }));
    }

    /// Something that was read, and taken already.
    fn came(&mut self, part: Part, window: &mut Window, cx: &mut Context<Self>) {
        let change = self.opening.change(self.list.moved());
        self.opening.came(part);
        if !self.opening.is_shown() {
            return;
        }
        if self.playback.playing().is_some_and(|id| !self.snapshot.has(id)) {
            self.stop();
        }
        if part != Part::Keys {
            self.show(change, cx);
        }
        if let Some(held) = self.opening.release() {
            match self.command_of(&held.key, cx) {
                Some(Ok(command)) if held.may(&command.id, self.list.current()) => self.run(&command, window, cx),
                Some(Err(missing)) => self.show_error(missing.text, cx),
                _ => {}
            }
        }
        cx.notify();
    }

    fn query(&self, cx: &App) -> String {
        match &self.naming {
            Some(n) => n.query.clone(),
            None => self.list.query(cx),
        }
    }

    /// Shows both lists as they were last read.
    fn show(&mut self, change: Change, cx: &mut Context<Self>) {
        let query = self.query(cx);
        self.list.read(Ok(self.snapshot.rows()), change, |all| matching(all, self.filter, &query));
        if let Some(why) = self.snapshot.problem() {
            self.list.warn(&why);
        }
        cx.notify();
    }

    fn arrange(&mut self, change: Change, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let visible = matching(self.list.all(), self.filter, &query);
        self.list.arrange(visible, change);
        cx.notify();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        let change = filtered(self.list.current());
        self.filter = filter;
        self.opening.forget();
        self.arrange(change, cx);
    }

    /// The query box takes a name for the copy; Enter saves, Esc cancels.
    fn start_naming(&mut self, copy: Arc<clips::Entry>, window: &mut Window, cx: &mut Context<Self>) {
        let name = match copy.content.body {
            Body::Image(_) => "Image".to_string(),
            Body::Files(_) => copy.content.title(),
            Body::Text(_) => String::new(),
        };
        let query = self.query(cx);
        self.opening.forget();
        self.naming = Some(Naming { copy: copy.clone(), query, saving: false });
        self.error = None;
        self.suggest(name.clone(), window, cx);
        cx.notify();
        if name.is_empty() {
            return;
        }
        // Another one may have that name. Only to begin with: it's checked as
        // it's saved.
        let free = cx.background_spawn({
            let name = name.clone();
            async move { free_name(&saved_texts::now().unwrap_or_default().items, &name) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let free = free.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let untouched = this.names(&copy) && this.list.query(cx) == name;
                if untouched && free != name {
                    this.suggest(free, window, cx);
                }
            });
        })
        .detach();
    }

    /// Whether it's still this one that gets a name, and isn't being saved.
    fn names(&self, copy: &Arc<clips::Entry>) -> bool {
        self.naming.as_ref().is_some_and(|n| Arc::ptr_eq(&n.copy, copy) && !n.saving)
    }

    /// Puts a name in the box, to type over.
    fn suggest(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.list.input.update(cx, |s, cx| {
            s.set_value(name, window, cx);
            s.focus(window, cx);
            s.select_all(window, cx);
        });
    }

    fn stop_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(n) = self.naming.take() {
            self.list.input.update(cx, |s, cx| s.set_value(n.query, window, cx));
            self.arrange(Change::Refresh, cx);
        }
    }

    /// The name stays in its box until the copy is saved under it. If it isn't,
    /// and the window has closed by then, the tray says so.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.list.query(cx);
        let Some(n) = self.naming.as_mut().filter(|n| !n.saving) else { return };
        n.saving = true;
        let (copy, session) = (n.copy.clone(), session());
        let asked = saved::change({
            let copy = copy.clone();
            move |s| s.save(Name::Typed(typed), What::Entry(&copy, &clips::dir())).outcome.whole()
        });
        let done = cx.background_spawn(async move { asked.wait() });
        cx.spawn_in(window, async move |this, cx| {
            let (result, listed) = done.await;
            let _ = this.update_in(cx, |this, window, cx| {
                crate::settings_ui::saved_changed(listed, cx);
                // Unless the user gave up on it, or saves another one by now.
                let naming = this.naming.as_mut().filter(|n| n.saving && Arc::ptr_eq(&n.copy, &copy));
                match (result, naming) {
                    (Ok(_), Some(_)) => {
                        this.error = None;
                        this.stop_naming(window, cx);
                    }
                    (Ok(_), None) => {}
                    (Err(why), naming) => {
                        if let Some(n) = naming {
                            n.saving = false;
                        }
                        let why = failed("saving an item", why);
                        match unsaved(why, session.is_current() && this.opening.is_shown()) {
                            Ok(why) => this.show_error(why, cx),
                            // Not on this thread: the tray may take a while to answer.
                            Err(toast) => cx.background_spawn(async move { tell(&toast) }).detach(),
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// A key, or a click that stands for one: does this to the selected row.
    fn run(&mut self, command: &Meta, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = settings::get();
        let now = Now { cfg: &cfg, playing: self.playback.playing() };
        let step = commands::by_key(registry::shared(), self.list.current(), command, now).and_then(|c| step(c, now));
        self.perform(step, false, window, cx);
    }

    /// A button or a menu's entry, drawn when the row was `was`. `stays`: the
    /// window does, after a copy.
    pub(super) fn press(&mut self, was: &Row, shown: &Offer, stays: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.opening.forget();
        self.list.focus(window, cx);
        let cfg = settings::get();
        let now = Now { cfg: &cfg, playing: self.playback.playing() };
        let step = commands::by_label(registry::shared(), self.list.all(), was, shown, now).and_then(|c| step(c, now));
        self.perform(step, stays, window, cx);
    }

    /// Does it, or says why it can't be done.
    fn perform(&mut self, step: Result<(Option<String>, Step), Problem>, stays: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (row, step) = match step {
            Ok(step) => step,
            Err(e) => return self.show_error(e.text, cx),
        };
        let (meta, work, silence) = match step {
            Step::NextFilter => return self.set_filter(self.filter.next(), cx),
            Step::Name(copy) => return self.start_naming(copy, window, cx),
            Step::Play(e) => return self.play(&e, cx),
            Step::Switch(mode) => return shell::switch_to(mode, window, cx),
            Step::Begin { meta, work, silence } => (meta, work, silence),
        };
        self.list.focus(window, cx);
        if silence {
            self.stop();
            cx.notify();
        }
        let session = session();
        let done = commands::begin(&meta, work);
        cx.spawn(async move |this, cx| {
            let result = done.await;
            if !session.is_current() {
                return;
            }
            let _ = this.update(cx, |this, cx| match result {
                Ok(After::Opened | After::Hide) if !stays => crate::spotlight::hide(),
                // Of a change, the tray says so (`changed`).
                Ok(_) => {
                    this.error = None;
                    if let Some(row) = row.filter(|_| stays) {
                        this.copied = Some((row, meta.id.clone()));
                    }
                    cx.notify();
                }
                // Not logged: it may name the copied file or link.
                Err(e) => this.show_error(e.text, cx),
            });
        })
        .detach();
    }

    /// Plays the dictation's recording, or stops it if it's the one playing.
    fn play(&mut self, e: &dictations::Entry, cx: &mut Context<Self>) {
        cx.notify();
        let file = dictations::recording(&dictations::dir(), &e.id);
        let Some(Started { turn, heard }) = self.playback.toggle(&Source::Dictation.row_id(&e.id), file) else { return };
        self.error = None;
        let lasts = Duration::from_millis(e.ms + 200);
        self._plays = Some(cx.spawn(async move |this, cx| {
            let heard = heard.await.unwrap_or_else(|_| Err("The recording couldn't be played.".into()));
            if heard.is_ok() {
                cx.background_executor().timer(lasts).await;
            }
            let _ = this.update(cx, |this, cx| {
                if let (true, Err(why)) = (this.playback.ended(turn), heard) {
                    this.show_error(why, cx);
                }
                cx.notify();
            });
        }));
    }

    fn stop(&mut self) {
        self.playback.stop();
        self._plays = None;
    }

    fn show_error(&mut self, why: String, cx: &mut Context<Self>) {
        self.error = Some(crate::base::redact::text(&why));
        cx.notify();
    }

    /// Whether these keys are for a command on either kind of row, and not for
    /// one of the window's.
    fn is_for_a_row(&self, ks: &Keystroke, cx: &App) -> bool {
        let look = |place| self.list.binding(place, ks, cx);
        let of_a_row = || self.copies_row(ks, cx) || [Place::Clipboard, Place::Dictation].into_iter().any(|p| look(p).is_some());
        commands::pressed(None, look).is_none() && of_a_row()
    }

    /// Ctrl+C, unless there's text selected in the query to copy.
    fn copies_row(&self, ks: &Keystroke, cx: &App) -> bool {
        let m = &ks.modifiers;
        ks.key == "c" && m.control && !m.alt && !m.shift && !m.platform && self.list.input.read(cx).selected_value().is_empty()
    }

    /// What these keys are for on the selected row, if it's anything.
    fn command_of(&self, ks: &Keystroke, cx: &App) -> Option<Result<Arc<Meta>, Problem>> {
        let row = self.list.current();
        let command = commands::pressed(row, |place| self.list.binding(place, ks, cx));
        // Ctrl+C copies the row, unless it's bound to something else.
        command.or_else(|| row.filter(|_| self.copies_row(ks, cx)).and_then(|r| keys::meta(commands::copy(r))).map(Ok))
    }

    /// Does what these keys are for, if it's anything.
    fn command_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.command_of(ks, cx) {
            Some(Ok(command)) => self.run(&command, window, cx),
            Some(Err(missing)) => self.show_error(missing.text, cx),
            None => return false,
        }
        true
    }

    fn offers(&self, row: &Row) -> Vec<Offer> {
        commands::offers(registry::shared(), Some(row), Now { cfg: &settings::get(), playing: self.playback.playing() })
    }

    /// The mouse went down on this row, maybe to drag its files.
    fn drags(row: &Row, cx: &mut Context<Self>) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        let files: Vec<PathBuf> = match &row.entry {
            Entry::Copy(e) => e.content.files(),
            Entry::Dictation(_) => Vec::new(),
        };
        let (files, this) = (Rc::new(files), cx.weak_entity());
        move |ev, window, _| {
            window.prevent_default(); // the query box keeps the focus
            let (files, this) = (files.clone(), this.clone());
            crate::drag::press(ev.position, move || files.to_vec(), move |why, cx| {
                let _ = this.update(cx, |this, cx| this.show_error(failed("dragging files", why), cx));
            });
        }
    }

    fn preview(&self, row: &Row, offers: Vec<Offer>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let body = div().id(SharedString::from(row.id().clone())).flex_1().min_h_0().p_3().text_sm();
        let (body, from, about) = match &row.entry {
            Entry::Copy(e) => (copies::preview(e, body, cx).on_mouse_down(MouseButton::Left, Self::drags(row, cx)), copies::from(&e.content.origin), copies::about(e)),
            Entry::Dictation(e) => {
                let copied = self.copied.as_ref().filter(|(of, _)| of == row.id()).map(|(_, command)| command.as_str());
                (said::preview(row, e, &offers, copied, body, cx), e.app.clone(), said::about(e))
            }
        };
        let (kept, plays) = (row.kept(), self.playback.playing() == Some(row.id().as_str()));
        // Copying has the row and Enter, or a button at each text.
        let omit = [copies::COPY, copies::COPY_PLAIN, copies::NEXT_TYPE, said::COPY, said::COPY_RAW];
        let tools = list::toolbar(row, offers, &omit, |o| match o.meta.id.as_str() {
            copies::PIN | said::KEEP => (kept, bundled(&o.meta.icon)),
            said::PLAY if plays => (true, "square"),
            copies::OPEN if o.label() == "Show in folder" => (false, "folder"),
            _ => (false, bundled(&o.meta.icon)),
        }, cx);
        v_flex().size_full().min_w_0().child(body).child(
            h_flex()
                .px_3()
                .py_2()
                .gap_2()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .child(div().truncate().child(from))
                        .child(div().truncate().text_color(cx.theme().muted_foreground).child(about)),
                )
                .child(tools),
        )
    }

    fn filters(&self, cx: &mut Context<Self>) -> Div {
        let filters = FILTERS.map(|(f, name)| {
            let on = f == self.filter;
            let theme = cx.theme();
            div()
                .id(name)
                .px_2p5()
                .py_1()
                .rounded(px(6.))
                .text_xs()
                .when(on, |d| d.bg(theme.accent).text_color(theme.accent_foreground))
                .when(!on, |d| d.text_color(theme.muted_foreground).hover(|s| s.bg(theme.accent.opacity(0.5))))
                .child(name)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_filter(f, cx);
                    this.list.focus(window, cx);
                }))
        });
        h_flex().flex_shrink_0().gap_1().px_3().py_2().children(filters)
    }
}

impl Pane for History {
    /// Starts over each time: what `mode` is for, with the newest selected.
    fn opened(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.start(mode, window, cx);
        for list in self.opening.show() {
            self.read(list, window, cx);
        }
        let since = settings::turn();
        let keys = cx.background_spawn(async { crate::spotlight::load_shortcuts() });
        self._keys = Some(cx.spawn_in(window, async move |this, cx| {
            let read = keys.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let shortcuts = crate::spotlight::use_shortcuts(since, read);
                this.dictate_keys = crate::bindings::of(&shortcuts, actions::DICTATE).map(|b| settings::describe(b.hotkey));
                this.came(Part::Keys, window, cx);
            });
        }));
    }

    fn closed(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.opening.hide();
        self.naming = None;
        self.list.close_menu();
        self.stop();
    }

    fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        self.opening.forget(); // it's about this one now
        if self.naming.is_some() {
            match ks.key.as_str() {
                "enter" => self.save(window, cx),
                "escape" => self.stop_naming(window, cx),
                "tab" => {}
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        if self.menu_key(ks, window, cx) {
            return;
        }
        if self.opening.waits(self.list.moved()) && self.is_for_a_row(ks, cx) {
            self.opening.hold(ks.clone(), self.list.current());
            cx.stop_propagation();
            return;
        }
        if self.command_key(ks, window, cx) {
            cx.stop_propagation();
            return;
        }
        self.navigate(&ks.key, window, cx);
    }

    fn size(&self) -> (f32, f32) {
        (chrome::WIDTH, chrome::HEIGHT)
    }
}

/// Logs that a list couldn't be read. Not why: that's for the user.
fn told<T>(list: Result<T, String>) -> Result<T, String> {
    list.map_err(|why| failed("reading a list", why))
}

/// The row it's done to, and what it takes.
fn step(chosen: Chosen, now: Now) -> Result<(Option<String>, Step), Problem> {
    let row = chosen.row.as_ref().map(|r| r.id().clone());
    Ok((row, chosen.step(now)?))
}

/// An error, to show. It may name a saved item or a copied file, so the log
/// gets only what it was that failed.
fn failed(what: &str, why: String) -> String {
    crate::log!("history window: {what} failed");
    why
}

/// That a copy wasn't saved: to show in the window, if it's still the one the
/// user asked in (`seen`), or else for the tray to say.
fn unsaved(why: String, seen: bool) -> Result<String, ToTray> {
    if seen { Ok(why) } else { Err(ToTray::tell(&format!("The copy wasn't saved\n{}", crate::base::redact::text(&why)))) }
}

fn tell(toast: &ToTray) {
    if to_tray(toast) != SendResult::Accepted {
        crate::log!("history window: the tray didn't take what to say");
    }
}

/// What the keys do on this row, for the bottom line: only what's offered.
fn hints(offers: &[Offer]) -> Vec<(String, String)> {
    let copy = [(copies::COPY, "Copy"), (copies::COPY_PLAIN, "Copy as plain text")];
    let other = [
        (copies::PIN, "Keep"),
        (copies::REMOVE, "Remove"),
        (said::COPY, "Copy"),
        (said::COPY_RAW, "Copy raw"),
        (said::AGAIN, "Transcribe"),
        (said::PLAY, "Play"),
        (said::KEEP, "Keep"),
        (said::REMOVE, "Remove"),
    ];
    let step = |(_, k): (_, &Kept)| {
        let id = steps::command_id(CLIPBOARD, k);
        // On a picture its label is another.
        let rest = offers.iter().find(|o| o.meta.id == id)?.label().strip_prefix(k.title)?;
        // It says so before a text leaves this PC.
        Some((id, format!("{}{}", k.short, if rest.is_empty() { "" } else { " (cloud)" })))
    };
    let hint = |(id, what): (&'static str, &'static str)| {
        let offer = offers.iter().find(|o| o.meta.id == id)?;
        let what = match (id, offer.label()) {
            (copies::PIN | said::KEEP, "Unkeep") => "Unkeep",
            (said::PLAY, "Stop") => "Stop",
            _ => what,
        };
        Some((id.to_string(), what.to_string()))
    };
    let keys = copy.into_iter().filter_map(hint).chain(steps::for_kept().filter_map(step));
    keys.chain(other.into_iter().filter_map(hint)).collect()
}

impl Owner for History {
    type Row = Row;
    type Target = Row;

    fn list(&mut self) -> &mut List<Row, Row> {
        &mut self.list
    }

    fn query_changed(&mut self, cleared: bool, _: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_none() {
            self.opening.forget();
            self.arrange(if cleared { Change::Refresh } else { opened() }, cx);
        }
    }

    fn selected(&mut self, _: &mut Context<Self>) {
        self.opening.forget();
        self.error = None;
        self.copied = None;
    }

    fn clicked(&mut self, ev: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(copy) = self.list.current().map(commands::copy) else { return };
        if let Some(command) = self.list.history_click(ev, copy, window, cx) {
            self.run(&command, window, cx);
        }
    }

    fn menu(&self) -> Option<(Row, Vec<Offer>)> {
        if self.naming.is_some() {
            return None;
        }
        let row = self.list.current()?;
        let mut offers = self.offers(row);
        offers.retain(|o| o.meta.id != copies::NEXT_TYPE);
        Some((row.clone(), offers))
    }

    fn pick(&mut self, was: Row, shown: &Offer, window: &mut Window, cx: &mut Context<Self>) {
        self.press(&was, shown, false, window, cx);
    }

    fn row(&self, ix: usize, line: Stateful<Div>, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.list.rows().get(ix) else { return div().into_any_element() };
        let muted = cx.theme().muted_foreground;
        // A title that isn't its own words is drawn muted.
        let (lead, (title, own), below) = match &row.entry {
            Entry::Copy(e) => (copies::lead(&e.content, cx), (e.content.title(), true), copies::below(e)),
            Entry::Dictation(e) => (said::lead(e, cx), said::title(e), said::below(e)),
        };
        let below = below.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        line.child(lead)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().when(!own, |d| d.text_color(muted)).child(title))
                    .child(div().text_xs().truncate().text_color(muted).child(below)),
            )
            .when(row.kept(), |d| d.child(icon("pin").size(px(14.)).text_color(muted)))
            .on_mouse_down(MouseButton::Left, Self::drags(row, cx))
            .into_any_element()
    }
}

impl Render for History {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sign = if self.filter == Filter::Dictations { "mic" } else { "clipboard-list" };
        // Until it's read, nobody knows whether there's nothing.
        let nothing = if self.opening.is_over() { self.filter.nothing(self.dictate_keys.as_deref()) } else { String::new() };
        let is_none = self.list.current().is_none() && self.list.read_error().is_none() && self.query(cx).trim().is_empty();
        let list = if is_none && !nothing.is_empty() {
            // That there are other kinds doesn't make it "No matches".
            chrome::message(sign, nothing, cx).into_any_element()
        } else {
            self.list.view("history", sign, &nothing, cx)
        };
        let offers = self.list.current().map_or(Vec::new(), |row| self.offers(row));
        let hints: Vec<_> = match &self.naming {
            Some(_) => vec![h_flex().child("Enter saves · Esc cancels")],
            None => hints(&offers).into_iter().filter_map(|(c, what)| key_hint(&c, what, cx)).collect(),
        };
        let preview = self.list.current().map(|row| self.preview(row, offers, cx).into_any_element());
        let filters = self.filters(cx);
        let theme = cx.theme();
        let (sign, extras) = match &self.naming {
            Some(n) => {
                let what = div().flex_shrink_0().max_w(px(220.)).truncate().px_2().py_0p5().rounded(px(6.)).bg(theme.secondary).text_sm().child(format!("Name for {}", n.copy.content.title()));
                ("bookmark", vec![what.into_any_element()])
            }
            None => (sign, vec![]),
        };
        let top = chrome::header(sign, &self.list.input, extras, cx);
        let bottom = chrome::footer(self.error.as_deref().or(self.list.warning()), hints, cx);
        chrome::history(top, filters, list, preview, bottom, cx).children(self.list.menu_layer(cx))
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::super::commands::{offers, Now};
    use super::super::tests::{copy, dictation};
    use super::super::Row;
    use super::{dictations, failed, hints, tell, unsaved};
    use crate::base::messages::{asked, ToTray};
    use crate::settings::{Engine, Secret, Settings};
    use crate::spotlight::keys::tests::commands;

    #[test]
    fn the_bottom_line_has_what_can_be_done() {
        let r = commands();
        let of = |row: &Row, cfg: &Settings, playing: Option<&str>| hints(&offers(&r, Some(row), Now { cfg, playing })).into_iter().map(|h| h.1).collect::<Vec<_>>().join(", ");
        let local = Settings::default();
        let cloud = Settings { engine: Engine::Cloud, gemini_key: Secret("k".into()), ..Settings::default() };
        let (text, said) = (Row::from(copy("1", 1, "hi")), Row::from(dictation("1", 1, "Hi.")));
        assert_eq!(of(&text, &local, None), "Copy, Copy as plain text, Copy cleaned, Copy shouted, Keep, Remove");
        assert_eq!(of(&text, &cloud, None), "Copy, Copy as plain text, Copy cleaned (cloud), Copy shouted, Keep, Remove");
        let mut kept = copy("1", 1, "https://a.b");
        kept.pinned = true;
        assert_eq!(of(&kept.into(), &local, None), "Copy, Copy as plain text, Unkeep, Remove");
        assert_eq!(of(&said, &local, None), "Copy, Copy raw, Transcribe, Play, Keep, Remove");
        assert_eq!(of(&said, &local, Some("dictation:1")), "Copy, Copy raw, Transcribe, Stop, Keep, Remove");
        let working = dictations::Entry { state: dictations::State::Working, raw: String::new(), ..dictation("1", 1, "") };
        assert_eq!(of(&working.into(), &local, None), "Play, Keep");
        let kept = dictations::Entry { kept: true, ..dictation("1", 1, "Hi.") };
        assert_eq!(of(&kept.into(), &local, None), "Copy, Copy raw, Transcribe, Play, Unkeep, Remove");
    }

    /// Enter on a name, and a click elsewhere before it was saved.
    #[test]
    fn a_copy_that_was_not_saved_is_heard_of_though_the_window_closed() {
        asked();
        let why = || "There's an item called “Quiet” already.".to_string();
        assert_eq!(unsaved(why(), true), Ok(why()));
        assert_eq!(asked(), []);
        tell(&unsaved(why(), false).unwrap_err());
        let [ToTray::Tell(said)] = &asked()[..] else { panic!() };
        assert_eq!(said.split_once('\n'), Some(("The copy wasn't saved", why().as_str())));
    }

    #[test]
    fn errors_are_shown_but_their_text_is_not_logged() {
        crate::log::init();
        let what = format!("test {}", std::process::id());
        let changed = format!("Quiet item {} has changed.", std::process::id());
        let gone = format!(r"C:\Quiet folder {}\a.txt is gone.", std::process::id());
        for why in [changed, gone] {
            assert_eq!(failed(&what, why.clone()), why);
        }
        let log = std::env::current_exe().unwrap().with_file_name("drawer.log");
        let log = String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
        assert!(log.contains(&format!("history window: {what} failed")));
        assert!(!log.contains("Quiet item") && !log.contains("Quiet folder"));
    }
}
