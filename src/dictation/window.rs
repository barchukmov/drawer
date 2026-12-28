//! The search window's Dictation mode: what was dictated, newest first, with
//! the selected one's cleaned-up and raw text beside the list.

use super::store::{self, Entry, State};
use super::{ask, Do};
use crate::base::notices::Problem;
use crate::core::commands::{Act, After, Meta, Offer};
use crate::core::refs::Place;
use crate::core::registry;
use crate::icons::{bundled, icon};
use crate::spotlight::chrome::{self, LIST_PAD, PAGE};
use crate::spotlight::keys::{self, key, Asks, Can, Row};
use crate::spotlight::views::{ago, key_hint};
use crate::{actions, bindings};
use futures::channel::oneshot;
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme as _,
    input::{InputEvent, InputState},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// Of a text, only so much is drawn in the preview.
const SHOWN_CHARS: usize = 20_000;

/// What the list shows, by place in `all`: what has every word of the query,
/// in the cleaned-up text, the raw one or the program's name.
fn matching(all: &[Entry], query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let has = |e: &Entry| {
        if words.is_empty() {
            return true;
        }
        let all = format!("{}\n{}\n{}", e.text, e.raw, e.app).to_lowercase();
        words.iter().all(|w| all.contains(w))
    };
    (0..all.len()).filter(|&i| has(&all[i])).collect()
}

/// The cleaned-up text, or the raw one if there's none. Empty if neither.
fn best(e: &Entry) -> &str {
    if e.text.trim().is_empty() { e.raw.trim() } else { e.text.trim() }
}

/// An entry's name in the list, and whether it's its own words (else it's
/// drawn muted).
fn title(e: &Entry) -> (String, bool) {
    match best(e).lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(line) => (line.chars().take(200).collect(), true),
        None if e.state == State::Working => ("Transcribing…".into(), false),
        None if e.state == State::Cancelled => ("Cancelled".into(), false),
        None => ("No text".into(), false),
    }
}

/// A recording's length, as 0:42 or 1:02:03.
fn length(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

fn words(text: &str) -> String {
    let n = text.split_whitespace().count();
    format!("{n} word{}", if n == 1 { "" } else { "s" })
}

/// One text of the preview, and what its copy button asks for.
#[derive(Debug, PartialEq)]
struct Section<'a> {
    label: &'static str,
    text: &'a str,
    copy: Do,
}

/// The texts to show, and what to say about them.
fn sections(e: &Entry) -> (Vec<Section<'_>>, Option<String>) {
    let (text, raw) = (e.text.trim(), e.raw.trim());
    let mut shown = Vec::new();
    if !text.is_empty() {
        shown.push(Section { label: "Corrected", text, copy: Do::Copy });
    }
    // The same twice says nothing: once is enough.
    let same = !text.is_empty() && text == raw;
    if !raw.is_empty() && !same {
        shown.push(Section { label: "Raw", text: raw, copy: Do::CopyRaw });
    }
    let note = match &e.state {
        State::Working => Some("Transcribing…".into()),
        State::Failed(why) => Some(crate::base::redact::text(why)),
        State::Cancelled => Some("Cancelled".into()),
        State::Done if same => Some("Nothing to correct".into()),
        State::Done if shown.is_empty() => Some("No text".into()),
        State::Done => None,
    };
    (shown, note)
}

/// What the commands are for: the selected dictation.
pub struct Target {
    entry: Entry,
    /// Its recording is.
    playing: bool,
}

impl Target {
    fn asks(&self, what: Do, then: After) -> Can {
        let id = self.entry.id.clone();
        Can::work(move || {
            ask(what, &id)?;
            Ok(then)
        })
    }

    /// Whether it's still being made into text: the tray refuses changes to it.
    fn working(&self) -> bool {
        self.entry.state == State::Working
    }
}

const COPY: &str = "dictation:copy";
const COPY_RAW: &str = "dictation:copy-raw";
const AGAIN: &str = "dictation:again";
const PLAY: &str = "dictation:play";
const REMOVE: &str = "dictation:remove";

/// The window goes after a copy: the text is wanted in the one below it.
pub static ROWS: [Row<Target>; 5] = [
    Row {
        id: COPY,
        title: "Copy",
        subtitle: "The corrected text, or the raw one if there's none",
        keywords: "use again",
        icon: "copy",
        key: key(0, VK_RETURN),
        late: false,
        offer: |t| (!best(&t.entry).is_empty()).then(|| t.asks(Do::Copy, After::Hide)),
    },
    Row {
        id: COPY_RAW,
        title: "Copy the raw text",
        subtitle: "As it was heard, before it was corrected",
        keywords: "original uncorrected",
        icon: "file-text",
        key: key(MOD_SHIFT, VK_RETURN),
        late: false,
        offer: |t| (!t.entry.raw.trim().is_empty()).then(|| t.asks(Do::CopyRaw, After::Hide)),
    },
    Row {
        id: PLAY,
        title: "Play the recording",
        subtitle: "Or stop it",
        keywords: "listen hear sound audio stop",
        icon: "play",
        key: key(MOD_CONTROL, VK_P),
        late: false,
        offer: |t| Some(if t.playing { Can::host().called("Stop") } else { Can::host() }),
    },
    Row {
        id: AGAIN,
        title: "Transcribe again",
        subtitle: "From the recording",
        keywords: "retry redo repeat",
        icon: "refresh-cw",
        key: key(MOD_CONTROL, VK_R),
        late: false,
        offer: |t| (!t.working()).then(|| t.asks(Do::Again, After::Changed)),
    },
    Row {
        id: REMOVE,
        title: "Remove",
        subtitle: "The text and its recording",
        keywords: "delete forget",
        icon: "x",
        key: key(0, VK_DELETE),
        late: false,
        offer: |t| (!t.working()).then(|| t.asks(Do::Remove, After::Changed)),
    },
];

/// All that's offered here but Play asks the tray.
static ASKS: Asks = Asks::new();

fn offers(t: &Target) -> Vec<Offer> {
    keys::offers(registry::shared(), &ROWS, t)
}

/// What a button does, shown when the dictation was as it was. `now`: what's
/// offered for that one, None if it's gone.
fn chosen(now: Option<Vec<Offer>>, shown: &Offer) -> Result<Offer, Problem> {
    keys::by_label(&now.ok_or("That dictation is gone.")?, shown)
}

fn when(e: &Entry) -> Option<SystemTime> {
    (e.time > 0).then(|| UNIX_EPOCH + Duration::from_secs(e.time))
}

/// A file to play, or none to stop; and who waits to hear how it went.
type Order = (Option<PathBuf>, Option<oneshot::Sender<Result<(), String>>>);

/// The one thread that plays: opening a file may block, and a stop must not
/// get ahead of the play before it.
fn sound() -> &'static mpsc::Sender<Order> {
    static SOUND: OnceLock<mpsc::Sender<Order>> = OnceLock::new();
    SOUND.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Order>();
        std::thread::spawn(move || {
            for (file, done) in rx {
                let result = play_now(file);
                if let Some(done) = done {
                    let _ = done.send(result);
                }
            }
        });
        tx
    })
}

/// Starts `file` and returns while it plays; none stops what's playing.
fn play_now(file: Option<PathBuf>) -> Result<(), String> {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    let Some(file) = file else {
        unsafe { PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0) };
        return Ok(());
    };
    // Asked first: playing in the background, it may not say.
    if !file.is_file() {
        return Err("The recording is gone.".into());
    }
    let name = crate::platform::wide(&file);
    if unsafe { PlaySoundW(name.as_ptr(), std::ptr::null_mut(), SND_FILENAME | SND_ASYNC | SND_NODEFAULT) } == 0 {
        return Err("The recording couldn't be played.".into());
    }
    Ok(())
}

pub(crate) struct Dictation {
    input: Entity<InputState>,
    all: Rc<Vec<Entry>>,
    shown: Vec<usize>,
    /// The selected entry's id.
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    error: Option<String>,
    /// What a small copy button last did (the entry's id, the command's), to
    /// show that it did.
    copied: Option<(String, String)>,
    /// The id of the recording playing, and the wait for its end.
    playing: Option<(String, Task<()>)>,
    /// The `dictate` shortcut, for the empty list.
    dictate_keys: Option<String>,
    /// Only the latest read counts, and only while this mode shows.
    _read: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl Dictation {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search what you dictated"));
        let subs = vec![
            cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    this.selected = None;
                    this.arrange(cx);
                }
            }),
        ];
        Dictation { input, all: Rc::default(), shown: Vec::new(), selected: None, scroll: UniformListScrollHandle::new(), error: None, copied: None, playing: None, dictate_keys: None, _read: None, _subs: subs }
    }

    /// The window closed, or switched to another mode.
    pub(crate) fn closed(&mut self) {
        self._read = None;
        self.stop();
    }

    /// Starts over each time: everything, with the newest selected.
    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shortcuts = crate::spotlight::read_shortcuts();
        self.dictate_keys = bindings::of(&shortcuts, actions::DICTATE).map(|b| crate::settings::describe(b.hotkey));
        self.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.error = None;
        self.copied = None;
        self.selected = None;
        // Here and now, so the first frame isn't an empty list.
        self.loaded(store::read(&store::dir()), cx);
    }

    /// The list may be another one than what's shown: the tray changed it, or
    /// found it changed.
    pub(crate) fn changed(&mut self, cx: &mut Context<Self>) {
        self._read = Some(cx.spawn(async move |this, cx| {
            let list = cx.background_executor().spawn(async { store::read(&store::dir()) }).await;
            let _ = this.update(cx, |this, cx| this.loaded(list, cx));
        }));
    }

    fn loaded(&mut self, list: Result<Vec<Entry>, String>, cx: &mut Context<Self>) {
        match list {
            Ok(all) => {
                // Where the selection was, before the list it's found in changes.
                let was = self.at();
                self.all = Rc::new(all);
                if self.playing.as_ref().is_some_and(|(id, _)| !self.all.iter().any(|e| &e.id == id)) {
                    self.stop();
                }
                self.place(was, cx);
            }
            Err(e) => self.fail(e, cx),
        }
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        let was = self.at();
        self.place(was, cx);
    }

    /// Lists what matches. If the selection is gone (removed, filtered out),
    /// selects the one now at its place `was`.
    fn place(&mut self, was: Option<usize>, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_string();
        self.shown = matching(&self.all, &query);
        let there = self.selected.as_ref().is_some_and(|id| self.shown.iter().any(|&i| &self.all[i].id == id));
        if !there {
            let ix = was.unwrap_or(0).min(self.shown.len().saturating_sub(1));
            self.selected = self.shown.get(ix).map(|&i| self.all[i].id.clone());
        }
        self.scroll_to_selected();
        cx.notify();
    }

    /// The selection's place in the list.
    fn at(&self) -> Option<usize> {
        let id = self.selected.as_ref()?;
        self.shown.iter().position(|&i| self.all.get(i).is_some_and(|e| &e.id == id))
    }

    fn current(&self) -> Option<&Entry> {
        let id = self.selected.as_ref()?;
        self.all.iter().find(|e| &e.id == id)
    }

    fn scroll_to_selected(&self) {
        if let Some(ix) = self.at() {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(&i) = self.shown.get(ix.min(self.shown.len().saturating_sub(1))) else { return };
        self.selected = Some(self.all[i].id.clone());
        self.error = None;
        self.copied = None;
        self.scroll_to_selected();
        cx.notify();
    }

    fn target(&self, entry: Entry) -> Target {
        let playing = self.playing.as_ref().is_some_and(|(id, _)| id == &entry.id);
        Target { entry, playing }
    }

    /// A key, or a click that stands for one: does this to the selected entry.
    fn run(&mut self, command: &Meta, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.current().cloned() else { return };
        let target = self.target(e);
        self.perform(keys::by_key(&offers(&target), command), target, false, window, cx);
    }

    /// A button of this entry. `stays`: the window does, after a copy.
    fn press_tool(&mut self, id: &str, shown: &Offer, stays: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
        let Some(now) = self.all.iter().find(|e| e.id == id).cloned() else {
            return self.perform(chosen(None, shown), Target { entry: Entry::default(), playing: false }, stays, window, cx);
        };
        let target = self.target(now);
        self.perform(chosen(Some(offers(&target)), shown), target, stays, window, cx);
    }

    /// Does it, or says why it can't be done.
    fn perform(&mut self, offer: Result<Offer, Problem>, target: Target, stays: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Offer { meta, act, .. } = match offer {
            Ok(offer) => offer,
            Err(e) => return self.fail(e.text, cx),
        };
        let work = match act {
            Act::Host if meta.id == PLAY => return self.play(&target.entry, cx),
            Act::Host => return self.fail("The dictations can't do that.".into(), cx),
            Act::Switch(mode) => return crate::spotlight::shell::switch_to(mode, window, cx),
            Act::Work(work) => work,
        };
        self.input.update(cx, |s, cx| s.focus(window, cx));
        if meta.id == REMOVE && target.playing {
            self.stop(); // the file can't go while it's being played
            cx.notify();
        }
        let session = crate::spotlight::session();
        let done = ASKS.work(&meta, work);
        cx.spawn(async move |this, cx| {
            let result = done.await;
            if !session.is_current() {
                return;
            }
            let _ = this.update(cx, |this, cx| match result {
                Ok(After::Opened | After::Hide) if !stays => hide(),
                Ok(_) => {
                    this.error = None;
                    if stays {
                        this.copied = Some((target.entry.id, meta.id.clone()));
                    }
                    cx.notify(); // of a change, the tray says so (`changed`)
                }
                Err(e) => this.fail(e.text, cx),
            });
        })
        .detach();
    }

    /// Plays the entry's recording, or stops it if it's the one playing.
    fn play(&mut self, e: &Entry, cx: &mut Context<Self>) {
        cx.notify();
        if self.playing.as_ref().is_some_and(|(id, _)| id == &e.id) {
            return self.stop();
        }
        self.error = None;
        let (done, started) = oneshot::channel();
        let _ = sound().send((Some(store::recording(&store::dir(), &e.id)), Some(done)));
        // Nothing says when it ends, but the entry says how long it is.
        let lasts = Duration::from_millis(e.ms + 200);
        let wait = cx.spawn(async move |this, cx| {
            let started = started.await.unwrap_or_else(|_| Err("The recording couldn't be played.".into()));
            if started.is_ok() {
                cx.background_executor().timer(lasts).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.playing = None;
                if let Err(e) = started {
                    this.fail(e, cx);
                }
                cx.notify();
            });
        });
        self.playing = Some((e.id.clone(), wait));
    }

    fn stop(&mut self) {
        if self.playing.take().is_some() {
            let _ = sound().send((None, None));
        }
    }

    fn fail(&mut self, e: String, cx: &mut Context<Self>) {
        crate::log!("dictation window request failed");
        self.error = Some(crate::base::redact::text(&e));
        cx.notify();
    }

    pub(crate) fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ks.modifiers;
        let typed = !self.input.read(cx).value().is_empty();
        // In a query, Delete alone edits it.
        let edits = typed && ks.key == "delete" && !m.modified();
        let command = bindings::pressed(&ks.key, m.control, m.alt, m.shift, m.platform).and_then(|h| keys::pressed(Place::Dictation, h));
        if let Some(command) = command.filter(|_| !edits) {
            match command {
                Ok(command) => self.run(&command.meta, window, cx),
                Err(missing) => self.fail(missing.text, cx),
            }
            cx.stop_propagation();
            return;
        }
        let at = self.at().unwrap_or(0);
        match ks.key.as_str() {
            "down" => self.select(at + 1, cx),
            "up" => self.select(at.saturating_sub(1), cx),
            "pagedown" => self.select(at + PAGE, cx),
            "pageup" => self.select(at.saturating_sub(PAGE), cx),
            // As in the bar: the first Esc clears, the next one closes.
            "escape" if typed => self.input.update(cx, |s, cx| s.set_value("", window, cx)),
            "escape" => hide(),
            _ => return,
        }
        if ks.key == "escape" && typed {
            self.arrange(cx); // set_value doesn't say it changed
        }
        cx.stop_propagation();
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = self.shown.get(ix).and_then(|&i| self.all.get(i)) else { return div().into_any_element() };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let selected = self.selected.as_ref() == Some(&e.id);
        let below = [e.app.clone(), when(e).map(ago).unwrap_or_default(), length(e.ms)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let (name, own) = title(e);
        let sign = if matches!(e.state, State::Failed(_)) { "triangle-alert" } else { "mic" };
        let lead = div().size(px(32.)).flex_shrink_0().flex().items_center().justify_center().rounded(px(5.)).bg(theme.muted).child(icon(sign).size(px(16.)).text_color(muted));
        chrome::row(selected, cx)
            .id(ix)
            .child(lead)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().when(!own, |d| d.text_color(muted)).child(name))
                    .child(div().text_xs().truncate().text_color(muted).child(below)),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.select(ix, cx);
                if ev.click_count() >= 2 {
                    if let Some(copy) = keys::meta(COPY) {
                        this.run(&copy, window, cx);
                    }
                } else {
                    this.input.update(cx, |s, cx| s.focus(window, cx));
                }
            }))
            .into_any_element()
    }

    /// A labelled text with its own copy button.
    fn section(&self, id: &str, s: &Section, offers: &[Offer], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (accent, muted) = (theme.primary, theme.muted_foreground);
        let command = if s.copy == Do::CopyRaw { COPY_RAW } else { COPY };
        let done = self.copied.as_ref().is_some_and(|(of, w)| of == id && w == command);
        let button = offers.iter().find(|o| o.meta.id == command).map(|offer| {
            let name = offer.label();
            let tip = SharedString::from(keys::hint(command).map_or(name.to_string(), |keys| format!("{name} ({keys} closes too)")));
            let (offer, id) = (offer.clone(), id.to_string());
            div()
                .id(s.label)
                .p_1()
                .rounded(px(6.))
                .hover(|s| s.bg(accent.opacity(0.12)))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(icon(if done { "check" } else { "copy" }).size(px(14.)).text_color(muted))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.press_tool(&id, &offer, true, window, cx)))
        });
        v_flex()
            .w_full()
            .gap_1()
            .child(h_flex().gap_2().items_center().child(div().flex_1().text_xs().text_color(muted).child(s.label)).children(button))
            .child(div().w_full().child(s.text.chars().take(SHOWN_CHARS).collect::<String>()))
    }

    fn preview(&self, e: &Entry, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (texts, note) = sections(e);
        let target = self.target(e.clone());
        let offers = offers(&target);
        let mut body = div().id(SharedString::from(e.id.clone())).flex_1().min_h_0().p_3().text_sm().overflow_y_scroll();
        let mut column = v_flex().w_full().gap_4();
        if let Some(note) = note {
            column = column.child(div().w_full().text_xs().text_color(cx.theme().muted_foreground).child(note));
        }
        for s in &texts {
            column = column.child(self.section(&e.id, s, &offers, cx));
        }
        body = body.child(column);
        let about = if best(e).is_empty() { length(e.ms) } else { format!("{} · {}", length(e.ms), words(best(e))) };
        // The texts have the copy buttons.
        let tools: Vec<_> = offers.into_iter().filter(|o| ![COPY, COPY_RAW].contains(&o.meta.id.as_str())).map(|o| tool(&target, o, cx)).collect();
        let tools = h_flex().gap_1().flex_shrink_0().children(tools);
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
                        .child(div().truncate().child(e.app.clone()))
                        .child(div().truncate().text_color(cx.theme().muted_foreground).child(about)),
                )
                .child(tools),
        )
    }
}

/// A button for something this dictation has; its keys show on hover.
fn tool(t: &Target, offer: Offer, cx: &mut Context<Dictation>) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let (accent, muted) = (theme.primary, theme.muted_foreground);
    let on = t.playing && offer.meta.id == PLAY;
    let tip = SharedString::from(keys::tip(offer.label(), &offer.meta.id));
    let sign = icon(if on { "square" } else { bundled(&offer.meta.icon) });
    let id = t.entry.id.clone();
    div()
        .id(SharedString::from(offer.meta.id.clone()))
        .p_1p5()
        .rounded(px(6.))
        .when(on, |d| d.bg(accent.opacity(0.18)))
        .hover(|s| s.bg(accent.opacity(0.12)))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(sign.size(px(16.)).text_color(if on { accent } else { muted }))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.press_tool(&id, &offer, false, window, cx)))
}

fn hide() {
    crate::spotlight::hide();
}

impl Render for Dictation {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = match (self.shown.is_empty(), self.all.is_empty()) {
            (false, _) => None,
            (_, true) => Some(match &self.dictate_keys {
                Some(keys) => format!("Nothing dictated yet. Press {keys} to dictate."),
                None => "Nothing dictated yet".into(),
            }),
            _ => Some("No matches".into()),
        };
        let preview = self.current().cloned().filter(|_| empty.is_none()).map(|e| self.preview(&e, cx).into_any_element());
        let this = cx.entity().downgrade();
        let list = uniform_list("dictations", self.shown.len(), move |range, _, cx| {
            let rows = this.update(cx, |this, cx| range.map(|ix| this.row(ix, cx)).collect());
            rows.unwrap_or_default()
        })
        .track_scroll(&self.scroll)
        .size_full();
        // Only what the selected one has.
        let target = self.current().cloned().filter(|_| !self.shown.is_empty()).map(|e| self.target(e));
        let offers = target.as_ref().map_or(Vec::new(), offers);
        let play = if target.is_some_and(|t| t.playing) { "Stop" } else { "Play" };
        let hints = [(COPY, "Copy"), (COPY_RAW, "Copy raw"), (AGAIN, "Transcribe again"), (PLAY, play), (REMOVE, "Remove")];
        let hints = hints.into_iter().filter(|(id, _)| offers.iter().any(|o| o.meta.id == *id));
        let hints: Vec<_> = hints.filter_map(|(c, what)| key_hint(c, what, cx)).collect();
        let list = match empty {
            Some(text) => chrome::message("mic", text, cx).into_any_element(),
            None => div().size_full().py(px(LIST_PAD)).child(list).into_any_element(),
        };
        chrome::frame(cx)
            .child(chrome::header("mic", &self.input, vec![], cx))
            .child(chrome::line(cx))
            .child(chrome::body(list, preview, cx))
            .child(chrome::line(cx))
            .child(chrome::footer(self.error.as_deref(), hints, cx))
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{chosen, length, matching, sections, title, words, Do, Entry, State, Target, ROWS};
    use crate::core::commands::Offer;
    use crate::core::refs::Place;
    use crate::spotlight::keys::{self, tests::{commands, ids, keys_agree}};

    fn entry(raw: &str, text: &str, app: &str, state: State) -> Entry {
        Entry { raw: raw.into(), text: text.into(), app: app.into(), state, ..Entry::default() }
    }

    #[test]
    fn finds_by_words_in_either_text_or_app() {
        let all = [
            entry("um hello שלום", "Hello שלום.", "Zed", State::Done),
            entry("send the file", "", "Google Chrome", State::Done),
        ];
        assert_eq!(matching(&all, ""), [0, 1]);
        assert_eq!(matching(&all, "HELLO um zed"), [0]);
        assert_eq!(matching(&all, "שלום. chrome"), [] as [usize; 0]);
        assert_eq!(matching(&all, "file chrome"), [1]);
    }

    fn offered(entry: &Entry, playing: bool) -> Vec<Offer> {
        keys::offers(&commands(), &ROWS, &Target { entry: entry.clone(), playing })
    }

    #[test]
    fn what_can_be_done_with_each_dictation() {
        let r = commands();
        let all = vec!["copy", "copy-raw", "play", "again", "remove"];
        for (what, e, has) in [
            ("done", entry("um yes", "Yes.", "", State::Done), all.clone()),
            ("not corrected", entry("yes", " ", "", State::Done), all.clone()),
            ("failed with a text", entry("yes", "", "", State::Failed("No key.".into())), all),
            ("failed", entry("", "", "", State::Failed("No model.".into())), vec!["play", "again", "remove"]),
            ("empty", entry(" ", "\n", "", State::Done), vec!["play", "again", "remove"]),
            ("cancelled", entry("", "", "", State::Cancelled), vec!["play", "again", "remove"]),
            ("working", entry("", "", "", State::Working), vec!["play"]),
            ("working again", entry("um yes", "Yes.", "", State::Working), vec!["copy", "copy-raw", "play"]),
        ] {
            let offers = offered(&e, false);
            keys_agree(&r, Place::Dictation, &offers);
            assert_eq!(ids(&offers).iter().map(|id| id.strip_prefix("dictation:").unwrap()).collect::<Vec<_>>(), has, "{what}");
        }
        let play = |playing| offered(&entry("a", "", "", State::Done), playing).into_iter().find(|o| o.meta.id == "dictation:play").unwrap().label().to_string();
        assert_eq!((play(false), play(true)), ("Play the recording".into(), "Stop".into()));
    }

    #[test]
    fn a_button_of_a_dictation_that_changed_or_went_is_refused() {
        let done = entry("a", "", "", State::Done);
        let again = offered(&done, false).into_iter().find(|o| o.meta.id == "dictation:again").unwrap();
        assert!(chosen(Some(offered(&done, false)), &again).is_ok());
        let working = offered(&Entry { state: State::Working, ..done }, false);
        assert_eq!(chosen(Some(working), &again).err().unwrap().text, "\"Transcribe again\" can't be done here.");
        assert_eq!(chosen(None, &again).err().unwrap().text, "That dictation is gone.");
    }

    #[test]
    fn titles() {
        assert_eq!(title(&entry("raw", "\n  Clean.\nmore", "", State::Done)), ("Clean.".into(), true));
        assert_eq!(title(&entry("raw words", " ", "", State::Working)), ("raw words".into(), true));
        assert_eq!(title(&entry("", "", "", State::Working)), ("Transcribing…".into(), false));
        assert_eq!(title(&entry("", "", "", State::Failed("no".into()))), ("No text".into(), false));
        assert_eq!(title(&entry("", "", "", State::Cancelled)), ("Cancelled".into(), false));
    }

    #[test]
    fn lengths_and_word_counts() {
        assert_eq!([0, 42_000, 61_499, 61_500, 3_723_000].map(length), ["0:00", "0:42", "1:01", "1:02", "1:02:03"]);
        assert_eq!([words(""), words("one"), words(" two\nwords ")], ["0 words", "1 word", "2 words"]);
    }

    #[test]
    fn what_the_preview_shows() {
        let shown = |raw, text, state| {
            let e = entry(raw, text, "", state);
            let (texts, note) = sections(&e);
            (texts.iter().map(|s| (s.label, s.copy)).collect::<Vec<_>>(), note)
        };
        let both = vec![("Corrected", Do::Copy), ("Raw", Do::CopyRaw)];
        let raw = vec![("Raw", Do::CopyRaw)];
        assert_eq!(shown("um yes", "Yes.", State::Done), (both, None));
        assert_eq!(shown("Yes.", "Yes. ", State::Done), (vec![("Corrected", Do::Copy)], Some("Nothing to correct".into())));
        assert_eq!(shown("yes", "", State::Done), (raw.clone(), None));
        assert_eq!(shown("yes", "", State::Failed("No key.".into())), (raw, Some("No key.".into())));
        assert_eq!(shown("", "", State::Working), (vec![], Some("Transcribing…".into())));
        assert_eq!(shown("", "", State::Cancelled), (vec![], Some("Cancelled".into())));
    }
}
