//! The search window's Dictation mode: what was dictated, newest first, with
//! the selected one's cleaned-up and raw text beside the list.

use super::store::{self, Entry, State};
use super::{ask, Do};
use crate::icons::icon;
use crate::spotlight::chrome::{self, LIST_PAD, PAGE};
use crate::spotlight::control::Mode;
use crate::spotlight::keys::{self, Command};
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
        State::Failed(why) => Some(why.clone()),
        State::Done if same => Some("Nothing to correct".into()),
        State::Done if shown.is_empty() => Some("No text".into()),
        State::Done => None,
    };
    (shown, note)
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
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    let Some(file) = file else {
        unsafe { PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0) };
        return Ok(());
    };
    // Asked first: playing in the background, it may not say.
    if !file.is_file() {
        return Err("The recording is gone.".into());
    }
    let name: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    if unsafe { PlaySoundW(name.as_ptr(), std::ptr::null_mut(), SND_FILENAME | SND_ASYNC | SND_NODEFAULT) } == 0 {
        return Err("The recording couldn't be played.".into());
    }
    Ok(())
}

pub(crate) struct Dictation {
    input: Entity<InputState>,
    all: Rc<Vec<Entry>>,
    /// The list file's time when `all` was read.
    read_at: Option<SystemTime>,
    shown: Vec<usize>,
    /// The selected entry's id.
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    error: Option<String>,
    /// What a small copy button last copied, to show that it did.
    copied: Option<(String, Do)>,
    /// The id of the recording playing, and the wait for its end.
    playing: Option<(String, Task<()>)>,
    /// The `dictate` shortcut, for the empty list.
    dictate_keys: Option<String>,
    /// Looks for new dictations while the window shows.
    _watch: Option<Task<()>>,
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
        Dictation { input, all: Rc::default(), read_at: None, shown: Vec::new(), selected: None, scroll: UniformListScrollHandle::new(), error: None, copied: None, playing: None, dictate_keys: None, _watch: None, _subs: subs }
    }

    /// The window closed, or switched to another mode.
    pub(crate) fn closed(&mut self) {
        self._watch = None;
        self.stop();
    }

    /// Starts over each time: everything, with the newest selected.
    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shortcuts = crate::spotlight::read_shortcuts();
        self.dictate_keys = actions::find("dictate").and_then(|a| bindings::of(&shortcuts, &actions::item_id(a))).map(|b| crate::settings::describe(b.hotkey));
        self.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.error = None;
        self.copied = None;
        self.read_at = None;
        self.selected = None;
        self.reload(cx);
        // set_value doesn't say it changed: list everything again.
        self.arrange(cx);
        self._watch = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            if this.update(cx, |this, cx| this.reload(cx)).is_err() {
                break;
            }
        }));
    }

    /// Reads the list again if it was written since.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let dir = store::dir();
        let written = std::fs::metadata(store::list_path(&dir)).and_then(|m| m.modified()).ok();
        if written.is_some() && written == self.read_at {
            return;
        }
        match store::read(&dir) {
            Ok(all) => {
                // Where the selection was, before the list it's found in changes.
                let was = self.at();
                self.all = Rc::new(all);
                self.read_at = written;
                if self.playing.as_ref().is_some_and(|(id, _)| !self.all.iter().any(|e| &e.id == id)) {
                    self.stop();
                }
                self.place(was, cx);
            }
            Err(e) => crate::log!("dictation window: {e}"), // the next look may do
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

    fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.current().cloned() else { return };
        match command {
            // The window goes: the text is wanted in the one below it.
            Command::CopyDictation => {
                if self.copy(Do::Copy, &e, cx) {
                    hide();
                }
            }
            Command::CopyRaw => {
                if self.copy(Do::CopyRaw, &e, cx) {
                    hide();
                }
            }
            Command::Again if e.state != State::Working => self.change(Do::Again, &e.id, window, cx),
            Command::RemoveDictation => {
                // The file can't go while it's being played.
                if self.playing.as_ref().is_some_and(|(id, _)| id == &e.id) {
                    self.stop();
                }
                self.change(Do::Remove, &e.id, window, cx);
            }
            Command::Play => self.play(&e, cx),
            _ => {}
        }
    }

    /// Puts an entry's text on the clipboard. Whether it did.
    fn copy(&mut self, what: Do, e: &Entry, cx: &mut Context<Self>) -> bool {
        let text = if what == Do::CopyRaw { e.raw.trim() } else { best(e) };
        if text.is_empty() {
            self.fail("There's no text to copy.".into(), cx);
            return false;
        }
        match ask(what, &e.id) {
            Ok(()) => true,
            Err(e) => {
                self.fail(e, cx);
                false
            }
        }
    }

    /// Asks for a change to the list, and shows it.
    fn change(&mut self, what: Do, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match ask(what, id) {
            Ok(()) => {
                self.error = None;
                self.read_at = None;
                self.reload(cx);
                self.input.update(cx, |s, cx| s.focus(window, cx));
            }
            Err(e) => self.fail(e, cx),
        }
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
        crate::log!("dictation window: {e}");
        self.error = Some(e);
        cx.notify();
    }

    pub(crate) fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ks.modifiers;
        let typed = !self.input.read(cx).value().is_empty();
        // In a query, Delete alone edits it.
        let edits = typed && ks.key == "delete" && !m.modified();
        let command = bindings::pressed(&ks.key, m.control, m.alt, m.shift, m.platform).and_then(|h| keys::pressed(keys::DICTATION, h));
        if let Some(command) = command.filter(|_| !edits) {
            self.run(command, window, cx);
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
                    this.run(Command::CopyDictation, window, cx);
                } else {
                    this.input.update(cx, |s, cx| s.focus(window, cx));
                }
            }))
            .into_any_element()
    }

    /// A labelled text with its own copy button.
    fn section(&self, id: &str, s: &Section, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (accent, muted) = (theme.primary, theme.muted_foreground);
        let (label, what) = (s.label, s.copy);
        let done = self.copied.as_ref().is_some_and(|(of, w)| of == id && *w == what);
        let (command, name) = if what == Do::CopyRaw { (Command::CopyRaw, "Copy the raw text") } else { (Command::CopyDictation, "Copy") };
        let tip = SharedString::from(keys::hint(command).map_or(name.to_string(), |keys| format!("{name} ({keys} closes too)")));
        let button = div()
            .id(label)
            .p_1()
            .rounded(px(6.))
            .hover(|s| s.bg(accent.opacity(0.12)))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(icon(if done { "check" } else { "copy" }).size(px(14.)).text_color(muted))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                let Some(e) = this.current().cloned() else { return };
                if this.copy(what, &e, cx) {
                    this.error = None;
                    this.copied = Some((e.id, what));
                    cx.notify();
                }
                this.input.update(cx, |s, cx| s.focus(window, cx));
            }));
        v_flex()
            .w_full()
            .gap_1()
            .child(h_flex().gap_2().items_center().child(div().flex_1().text_xs().text_color(muted).child(label)).child(button))
            .child(div().w_full().child(s.text.chars().take(SHOWN_CHARS).collect::<String>()))
    }

    fn preview(&self, e: &Entry, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (texts, note) = sections(e);
        let mut body = div().id(SharedString::from(e.id.clone())).flex_1().min_h_0().p_3().text_sm().overflow_y_scroll();
        let mut column = v_flex().w_full().gap_4();
        if let Some(note) = note {
            column = column.child(div().w_full().text_xs().text_color(cx.theme().muted_foreground).child(note));
        }
        for s in &texts {
            column = column.child(self.section(&e.id, s, cx));
        }
        body = body.child(column);
        let about = if best(e).is_empty() { length(e.ms) } else { format!("{} · {}", length(e.ms), words(best(e))) };
        let playing = self.playing.as_ref().is_some_and(|(id, _)| id == &e.id);
        let (play, play_what) = if playing { ("square", "Stop") } else { ("play", "Play the recording") };
        let tools = h_flex()
            .gap_1()
            .flex_shrink_0()
            .child(tool(play, play_what, Command::Play, playing, true, cx))
            .child(tool("refresh-cw", "Transcribe again", Command::Again, false, e.state != State::Working, cx))
            .child(tool("x", "Remove", Command::RemoveDictation, false, true, cx));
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

/// A button for one of the window's commands; its keys show on hover.
fn tool(name: &'static str, what: &'static str, command: Command, on: bool, ready: bool, cx: &mut Context<Dictation>) -> impl IntoElement {
    let theme = cx.theme();
    let (accent, muted) = (theme.primary, theme.muted_foreground);
    let tip = SharedString::from(keys::hint(command).map_or(what.to_string(), |keys| format!("{what} ({keys})")));
    let color = match (on, ready) {
        (true, _) => accent,
        (_, true) => muted,
        _ => muted.opacity(0.4),
    };
    div()
        .id(what)
        .p_1p5()
        .rounded(px(6.))
        .when(on, |d| d.bg(accent.opacity(0.18)))
        .when(ready, |d| d.hover(|s| s.bg(accent.opacity(0.12))))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(icon(name).size(px(16.)).text_color(color))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.run(command, window, cx);
            this.input.update(cx, |s, cx| s.focus(window, cx));
        }))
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
        let play = if self.playing.as_ref().is_some_and(|(id, _)| self.selected.as_ref() == Some(id)) { "Stop" } else { "Play" };
        let hints = [(Command::CopyDictation, "Copy"), (Command::CopyRaw, "Copy raw"), (Command::Again, "Transcribe again"), (Command::Play, play), (Command::RemoveDictation, "Remove")];
        let hints: Vec<_> = hints.into_iter().filter_map(|(c, what)| key_hint(c, what, cx)).collect();
        let list = match empty {
            Some(text) => chrome::message("mic", text, cx).into_any_element(),
            None => div().size_full().py(px(LIST_PAD)).child(list).into_any_element(),
        };
        chrome::frame(cx)
            .child(chrome::header("mic", &self.input, Mode::Dictation, vec![], cx))
            .child(chrome::line(cx))
            .child(chrome::body(list, preview, cx))
            .child(chrome::line(cx))
            .child(chrome::footer(self.error.as_deref(), hints, cx))
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{length, matching, sections, title, words, Do, Entry, State};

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

    #[test]
    fn titles() {
        assert_eq!(title(&entry("raw", "\n  Clean.\nmore", "", State::Done)), ("Clean.".into(), true));
        assert_eq!(title(&entry("raw words", " ", "", State::Working)), ("raw words".into(), true));
        assert_eq!(title(&entry("", "", "", State::Working)), ("Transcribing…".into(), false));
        assert_eq!(title(&entry("", "", "", State::Failed("no".into()))), ("No text".into(), false));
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
    }
}
