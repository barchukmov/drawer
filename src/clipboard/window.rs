//! The search window's Clipboard mode: what was copied, newest first under
//! the pinned, with the selected one shown beside the list.

use crate::platform::shell::LaunchOutcome;
use super::store::{self, Entry, Kind, Look};
use super::{ask, Do};
use crate::base::messages::{to_tray, ToTray};
use crate::bindings;
use crate::icons::{icon, nick_icon};
use crate::spotlight::chrome::{self, LIST_PAD, PAGE};
use crate::spotlight::keys::{self, Command};
use crate::spotlight::views::{ago, key_hint, size_text};
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme as _,
    input::{InputEvent, InputState},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;
use std::rc::Rc;

/// Of a text, only so much is drawn in the preview.
const SHOWN_CHARS: usize = 6000;

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Text,
    Links,
    Files,
    Images,
    Pinned,
}

const FILTERS: [(Filter, &str); 6] = [
    (Filter::All, "All"),
    (Filter::Text, "Text"),
    (Filter::Links, "Links"),
    (Filter::Files, "Files"),
    (Filter::Images, "Images"),
    (Filter::Pinned, "Pinned"),
];

impl Filter {
    fn takes(self, e: &Entry) -> bool {
        match self {
            Filter::All => true,
            Filter::Text => e.kind == Kind::Text && e.look() != Look::Link,
            Filter::Links => e.look() == Look::Link,
            Filter::Files => e.kind == Kind::Files,
            Filter::Images => e.kind == Kind::Image,
            Filter::Pinned => e.pinned,
        }
    }
}

/// What the list shows, by place in `all`: what the filter takes and has
/// every word of the query, pinned first, else in the list's order.
fn matching(all: &[Entry], filter: Filter, query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let has = |e: &Entry| {
        if words.is_empty() {
            return true;
        }
        let kind = if e.kind == Kind::Image { "image" } else { "" };
        let all = format!("{}\n{}\n{}\n{kind}", e.text, e.files.join("\n"), e.app).to_lowercase();
        words.iter().all(|w| all.contains(w))
    };
    let mut found: Vec<usize> = (0..all.len()).filter(|&i| filter.takes(&all[i]) && has(&all[i])).collect();
    found.sort_by_key(|&i| !all[i].pinned);
    found
}

/// An entry's name in the list.
pub fn title(e: &Entry) -> String {
    match e.kind {
        Kind::Text => e.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(200).collect(),
        Kind::Image => format!("Image {} × {}", e.size.0, e.size.1),
        Kind::Files => {
            let first = e.files.first().map_or("", |f| file_name(f));
            match e.files.len() {
                0 | 1 => first.into(),
                n => format!("{first} and {} more", n - 1),
            }
        }
    }
}

fn file_name(path: &str) -> &str {
    path.trim_end_matches('\\').rsplit('\\').next().filter(|n| !n.is_empty()).unwrap_or(path)
}

/// The files an entry is dragged out as; none for text.
fn dragged(e: &Entry, dir: &std::path::Path) -> Vec<PathBuf> {
    match e.kind {
        Kind::Files => e.files.iter().map(PathBuf::from).collect(),
        Kind::Image => vec![store::file(dir, &e.id, "png")],
        Kind::Text => Vec::new(),
    }
}

pub(crate) struct Clipboard {
    input: Entity<InputState>,
    all: Rc<Vec<Entry>>,
    shown: Vec<usize>,
    filter: Filter,
    /// The selected entry's id.
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    error: Option<String>,
    /// The copy being saved, and the query from before: the query box takes
    /// its name.
    naming: Option<(Entry, String)>,
    /// Only the latest read may publish, and only while this pane is visible.
    _read: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl Clipboard {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search the clipboard"));
        let subs = vec![cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
            if let (InputEvent::Change, None) = (ev, &this.naming) {
                this.selected = None;
                this.arrange(cx);
            }
        })];
        Clipboard {
            input,
            all: Rc::default(),
            shown: Vec::new(),
            filter: Filter::All,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            error: None,
            naming: None,
            _read: None,
            _subs: subs,
        }
    }

    /// The window closed, or switched to the other mode.
    pub(crate) fn closed(&mut self) {
        self._read = None;
        self.naming = None;
    }

    /// Starts over each time: everything, with the newest copy selected.
    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::spotlight::read_shortcuts();
        self.naming = None;
        self.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.filter = Filter::All;
        self.error = None;
        self.selected = None;
        // Here and now, so the first frame isn't an empty list.
        self.loaded(store::read(&store::dir()), cx);
    }

    /// Called only when the tray commits a change.
    pub(crate) fn changed(&mut self, cx: &mut Context<Self>) {
        self._read = Some(cx.spawn(async move |this, cx| {
            let list = cx.background_executor().spawn(async { store::read(&store::dir()) }).await;
            let _ = this.update(cx, |this, cx| this.loaded(list, cx));
        }));
    }

    fn loaded(&mut self, list: std::io::Result<Vec<Entry>>, cx: &mut Context<Self>) {
        match list {
            Ok(all) => {
                let was = self.at();
                self.all = Rc::new(all);
                if self.selected.is_none() {
                    // The newest, though pinned ones may be above it.
                    self.selected = self.all.first().map(|e| e.id.clone());
                }
                self.error = None;
                self.place(was, cx);
            }
            Err(e) => self.fail("reading the history", format!("Could not read clipboard history: {e}"), cx),
        }
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        let was = self.at();
        self.place(was, cx);
    }

    /// Lists what matches. If the selection is gone (removed, filtered out),
    /// selects the one now at its place `was`.
    fn place(&mut self, was: Option<usize>, cx: &mut Context<Self>) {
        let query = match &self.naming {
            Some((_, query)) => query.clone(),
            None => self.input.read(cx).value().to_string(),
        };
        self.shown = matching(&self.all, self.filter, &query);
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
        self.scroll_to_selected();
        cx.notify();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.selected = None;
        self.arrange(cx);
    }

    /// The query box takes a name for the copy; Enter saves, Esc cancels.
    fn start_naming(&mut self, e: Entry, window: &mut Window, cx: &mut Context<Self>) {
        let base = match e.kind {
            Kind::Image => "Image".to_string(),
            Kind::Files => title(&e),
            Kind::Text => String::new(),
        };
        let name = if base.is_empty() { base } else { crate::saved_texts::free_name(&crate::settings::load().saved_texts, &base) };
        let query = match self.naming.take() {
            Some((_, query)) => query,
            None => self.input.read(cx).value().to_string(),
        };
        self.naming = Some((e, query));
        self.error = None;
        self.input.update(cx, |s, cx| {
            s.set_value(name, window, cx);
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    fn stop_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, query)) = self.naming.take() {
            self.input.update(cx, |s, cx| s.set_value(query, window, cx));
            self.arrange(cx);
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::saved_texts::{self as texts, SavedText};
        let Some((e, _)) = self.naming.clone() else { return };
        let typed = self.input.read(cx).value().to_string();
        if let Err(e) = texts::check_name(&crate::settings::load().saved_texts, &typed, None) {
            return self.fail("naming a saved item", e, cx);
        }
        self.stop_naming(window, cx);
        let saved = cx.background_spawn(async move {
            let (text, copy) = texts::keep(&e)?;
            let spare = copy.clone();
            crate::settings::edit(|s| {
                let name = texts::check_name(&s.saved_texts, &typed, None)?;
                s.saved_texts.push(SavedText { name, text, copy });
                Ok(())
            })
            .inspect_err(|_| texts::discard(spare))
        });
        cx.spawn(async move |this, cx| {
            let result = saved.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok((settings, ())) => {
                    to_tray(&ToTray::SettingsChanged { expect_capture: None });
                    crate::settings_ui::changed(settings, cx);
                    cx.notify();
                }
                Err(e) => this.fail("saving an item", e, cx),
            });
        })
        .detach();
    }

    fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if command == Command::NextType {
            let at = FILTERS.iter().position(|f| f.0 == self.filter).unwrap_or(0);
            return self.set_filter(FILTERS[(at + 1) % FILTERS.len()].0, cx);
        }
        let Some(e) = self.current().cloned() else { return };
        if command == Command::SaveCopy {
            return self.start_naming(e, window, cx);
        }
        // Nothing is pasted: a copy, then out of the way.
        let (what, hides) = match command {
            Command::CopyAgain => (Do::Copy, true),
            Command::CopyPlain => (Do::CopyPlain, true),
            Command::ReadImage if e.kind == Kind::Image => (Do::ReadImage, true),
            Command::PinCopy => (Do::Pin, false),
            Command::Remove => (Do::Remove, false),
            Command::OpenCopy => {
                // On a launch thread: the shell may pump this thread's messages.
                let Some(open) = opener(&e) else { return };
                let session = crate::spotlight::session();
                let done = crate::jobs::launch_then("Open from the clipboard history".into(), open);
                cx.spawn(async move |this, cx| {
                    let result = crate::jobs::launched(done.await);
                    if !session.is_current() {
                        return;
                    }
                    match result {
                        LaunchOutcome::Opened => hide(),
                        LaunchOutcome::Declined => {}
                        // Not logged: it names the copied file or link.
                        LaunchOutcome::Failed(e) => {
                            let _ = this.update(cx, |this, cx| this.show_error(e, cx));
                        }
                    }
                })
                .detach();
                return;
            }
            _ => return,
        };
        match ask(what, &e.id) {
            Ok(()) if hides => hide(),
            Ok(()) => {
                self.input.update(cx, |s, cx| s.focus(window, cx));
            }
            Err(e) => self.fail("asking the tray", e, cx),
        }
    }

    fn fail(&mut self, what: &str, e: String, cx: &mut Context<Self>) {
        self.show_error(failed(what, e), cx);
    }

    fn show_error(&mut self, e: String, cx: &mut Context<Self>) {
        self.error = Some(crate::base::redact::text(&e));
        cx.notify();
    }

    pub(crate) fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ks.modifiers;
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
        let typed = !self.input.read(cx).value().is_empty();
        // In a query, Delete alone edits it.
        let edits = typed && ks.key == "delete" && !m.modified();
        let command = bindings::pressed(&ks.key, m.control, m.alt, m.shift, m.platform).and_then(|h| keys::pressed(keys::CLIPBOARD, h));
        // Ctrl+C copies the entry, unless it's bound to something else or
        // there's text selected in the query to copy.
        let ctrl_c = ks.key == "c" && m.control && !m.alt && !m.shift && !m.platform;
        let command = command.or_else(|| (ctrl_c && self.input.read(cx).selected_value().is_empty()).then_some(Command::CopyAgain));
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

    /// The mouse went down on this entry, maybe to drag its files.
    fn press(e: &Entry, cx: &mut Context<Self>) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        let (files, this) = (Rc::new(dragged(e, &store::dir())), cx.weak_entity());
        move |ev, window, _| {
            window.prevent_default(); // the query box keeps the focus
            let (files, this) = (files.clone(), this.clone());
            crate::drag::press(ev.position, move || files.to_vec(), move |e, cx| {
                let _ = this.update(cx, |this, cx| this.fail("dragging files", e, cx));
            });
        }
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = self.shown.get(ix).and_then(|&i| self.all.get(i)) else { return div().into_any_element() };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let selected = self.selected.as_ref() == Some(&e.id);
        let below = [e.app.clone(), e.when().map(ago).unwrap_or_default()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        chrome::row(selected, cx)
            .id(ix)
            .child(lead(e, &store::dir(), cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().child(title(e)))
                    .child(div().text_xs().truncate().text_color(muted).child(below)),
            )
            .when(e.pinned, |d| d.child(icon("pin").size(px(14.)).text_color(muted)))
            .on_mouse_down(MouseButton::Left, Self::press(e, cx))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.select(ix, cx);
                if ev.click_count() >= 2 {
                    this.run(Command::CopyAgain, window, cx);
                } else {
                    this.input.update(cx, |s, cx| s.focus(window, cx));
                }
            }))
            .into_any_element()
    }

    fn preview(&self, e: &Entry, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let body = div().id(SharedString::from(e.id.clone())).flex_1().min_h_0().p_3().text_sm().on_mouse_down(MouseButton::Left, Self::press(e, cx));
        let body = match e.kind {
            Kind::Image => body.flex().items_center().justify_center().child(img(store::file(&store::dir(), &e.id, "view.png")).max_w_full().max_h_full().object_fit(ObjectFit::ScaleDown)),
            Kind::Files => body.overflow_y_scroll().child(v_flex().gap_2().children(e.files.iter().take(200).map(|f| {
                let (name, folder) = (file_name(f).to_string(), f[..f.len() - file_name(f).len().min(f.len())].to_string());
                h_flex().gap_3().min_w_0().child(nick_icon(f, px(24.), cx)).child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(name))
                        .child(div().text_xs().truncate().text_color(cx.theme().muted_foreground).child(folder)),
                )
            }))),
            Kind::Text => {
                let text: String = e.text.chars().take(SHOWN_CHARS).collect();
                body.overflow_y_scroll()
                    .when_some(swatch(e), |d, c| d.child(div().w_full().h(px(120.)).mb_3().rounded(px(8.)).bg(c)))
                    .child(div().w_full().when(is_code(e), |d| d.font_family("Consolas")).child(text))
            }
        };
        let about = match e.kind {
            Kind::Text => format!("{} character{}", e.chars, if e.chars == 1 { "" } else { "s" }),
            Kind::Image => format!("{} × {}, {}", e.size.0, e.size.1, size_text(e.bytes)),
            Kind::Files => format!("{} file{}", e.files.len(), if e.files.len() == 1 { "" } else { "s" }),
        };
        let mut tools = h_flex().gap_1().flex_shrink_0();
        if e.kind == Kind::Image {
            tools = tools.child(tool("scan-text", "Copy text from image", Command::ReadImage, false, cx));
        }
        if e.kind == Kind::Files {
            tools = tools.child(tool("folder", "Show in folder", Command::OpenCopy, false, cx));
        }
        if e.look() == Look::Link {
            tools = tools.child(tool("external-link", "Open link", Command::OpenCopy, false, cx));
        }
        tools = tools
            .child(tool("bookmark", "Save", Command::SaveCopy, false, cx))
            .child(tool("pin", if e.pinned { "Unpin" } else { "Pin" }, Command::PinCopy, e.pinned, cx))
            .child(tool("x", "Remove", Command::Remove, false, cx));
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
fn tool(name: &'static str, what: &'static str, command: Command, on: bool, cx: &mut Context<Clipboard>) -> impl IntoElement {
    let theme = cx.theme();
    let (accent, muted) = (theme.primary, theme.muted_foreground);
    let tip = SharedString::from(keys::hint(command).map_or(what.to_string(), |keys| format!("{what} ({keys})")));
    div()
        .id(name)
        .p_1p5()
        .rounded(px(6.))
        .when(on, |d| d.bg(accent.opacity(0.18)))
        .hover(|s| s.bg(accent.opacity(0.12)))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(icon(name).size(px(16.)).text_color(if on { accent } else { muted }))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.run(command, window, cx)))
}

/// Before a row's title: the image itself, the files' icon, a colour, or an
/// icon for the kind of text. `dir` has the entry's files.
pub fn lead(e: &Entry, dir: &std::path::Path, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let frame = div().size(px(32.)).flex_shrink_0().flex().items_center().justify_center().rounded(px(5.)).overflow_hidden();
    let sign = |name: &str| icon(name).size(px(16.)).text_color(theme.muted_foreground);
    match e.kind {
        Kind::Image => {
            let picture: PathBuf = store::file(dir, &e.id, "icon.png");
            frame.bg(theme.muted).child(img(picture).size_full().rounded(px(5.)).object_fit(ObjectFit::Cover)).into_any_element()
        }
        Kind::Files => match e.files.first() {
            Some(f) => frame.child(nick_icon(f, px(28.), cx)).into_any_element(),
            None => frame.child(sign("file")).into_any_element(),
        },
        Kind::Text => match (swatch(e), e.look()) {
            (Some(c), _) => frame.bg(c).border_1().border_color(theme.border).into_any_element(),
            (_, Look::Link) => frame.bg(theme.muted).child(sign("link")).into_any_element(),
            _ if is_code(e) => frame.bg(theme.muted).child(sign("code")).into_any_element(),
            _ => frame.bg(theme.muted).child(sign("file-text")).into_any_element(),
        },
    }
}

fn swatch(e: &Entry) -> Option<Hsla> {
    match e.look() {
        Look::Color(c) => Some(rgb(c).into()),
        _ => None,
    }
}

/// Copied in an editor or a terminal.
fn is_code(e: &Entry) -> bool {
    let app = e.app.to_lowercase();
    e.kind == Kind::Text && ["zed", "visual studio", "terminal", "powershell", "command processor", "sublime", "notepad++", "jetbrains"].iter().any(|a| app.starts_with(a) || app.contains(&format!(" {a}")))
}

/// What opens a link, or the folder the files are in. None for anything else.
fn opener(e: &Entry) -> Option<impl FnOnce() -> LaunchOutcome + Send + 'static> {
    let link = (e.look() == Look::Link).then(|| e.text.trim().to_string());
    let first = e.files.first().cloned();
    if link.is_none() && first.is_none() {
        return None;
    }
    Some(move || match (link, first) {
        (Some(url), _) => crate::platform::shell::open(&url),
        (None, Some(f)) if !std::path::Path::new(&f).exists() => LaunchOutcome::Failed(format!("{f} is gone.")),
        (None, Some(f)) => crate::platform::shell::reveal(std::path::Path::new(&f)),
        (None, None) => unreachable!(),
    })
}

/// An error, to show. It may name a saved item or a copied file, so the log
/// gets only what it was that failed.
fn failed(what: &str, e: String) -> String {
    crate::log!("clipboard window: {what} failed");
    e
}

fn hide() {
    crate::spotlight::hide();
}

impl Render for Clipboard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = match (self.shown.is_empty(), self.all.is_empty()) {
            (false, _) => None,
            (_, true) => Some("Nothing copied yet"),
            _ => Some("No matches"),
        };
        let preview = self.current().cloned().filter(|_| empty.is_none()).map(|e| self.preview(&e, cx).into_any_element());
        let this = cx.entity().downgrade();
        let list = uniform_list("copies", self.shown.len(), move |range, _, cx| {
            let rows = this.update(cx, |this, cx| range.map(|ix| this.row(ix, cx)).collect());
            rows.unwrap_or_default()
        })
        .track_scroll(&self.scroll)
        .size_full();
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
                    this.input.update(cx, |s, cx| s.focus(window, cx));
                }))
        });
        let hints = [(Command::CopyAgain, "Copy"), (Command::CopyPlain, "Copy as plain text"), (Command::PinCopy, "Pin"), (Command::Remove, "Remove")];
        let hints: Vec<_> = match &self.naming {
            Some(_) => vec![h_flex().child("Enter saves · Esc cancels")],
            None => hints.into_iter().filter_map(|(c, what)| key_hint(c, what, cx)).collect(),
        };
        let theme = cx.theme();
        let (sign, extras) = match &self.naming {
            Some((e, _)) => {
                let what = div().flex_shrink_0().max_w(px(220.)).truncate().px_2().py_0p5().rounded(px(6.)).bg(theme.secondary).text_sm().child(format!("Name for {}", title(e)));
                ("bookmark", vec![what.into_any_element()])
            }
            None => ("clipboard-list", vec![]),
        };
        let list = match empty {
            Some(text) => chrome::message("clipboard-list", text, cx).into_any_element(),
            None => div().size_full().py(px(LIST_PAD)).child(list).into_any_element(),
        };
        chrome::frame(cx)
            .child(chrome::header(sign, &self.input, extras, cx))
            .child(chrome::line(cx))
            .child(h_flex().flex_shrink_0().gap_1().px_3().py_2().children(filters))
            .child(chrome::line(cx))
            .child(chrome::body(list, preview, cx))
            .child(chrome::line(cx))
            .child(chrome::footer(self.error.as_deref(), hints, cx))
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{dragged, failed, file_name, is_code, matching, title, Entry, Filter};
    use crate::clipboard::store;

    fn entries() -> Vec<Entry> {
        let lines = [
            r#"{"id":"1","kind":"text","text":"\n  Hello שלום\nmore","app":"Zed","time":0,"pinned":false,"long":false,"chars":18,"files":[],"w":0,"h":0,"bytes":22,"hash":1}"#,
            r#"{"id":"2","kind":"image","w":1920,"h":1080,"app":"Blender","time":0,"pinned":false,"text":"","long":false,"chars":0,"files":[],"bytes":512,"hash":2}"#,
            r#"{"id":"3","kind":"files","files":["D:\\Renders\\a.mov","D:\\Renders\\b.mov"],"app":"Explorer","time":0,"pinned":false,"text":"","long":false,"chars":0,"w":0,"h":0,"bytes":0,"hash":3}"#,
            r#"{"id":"4","kind":"text","text":"https://example.com","app":"Google Chrome","pinned":true,"time":0,"long":false,"chars":19,"files":[],"w":0,"h":0,"bytes":19,"hash":4}"#,
        ];
        store::parse(&lines.join("\n")).unwrap()
    }

    #[test]
    fn finds_by_words_and_kind() {
        let all = entries();
        assert_eq!(matching(&all, Filter::All, ""), [3, 0, 1, 2]); // pinned first
        assert_eq!(matching(&all, Filter::All, "hello שלום"), [0]);
        assert_eq!(matching(&all, Filter::All, "renders B.MOV"), [2]);
        assert_eq!(matching(&all, Filter::All, "image blender"), [1]);
        assert_eq!(matching(&all, Filter::Text, ""), [0]);
        assert_eq!(matching(&all, Filter::Links, ""), [3]);
        assert_eq!(matching(&all, Filter::Pinned, "hello"), [] as [usize; 0]);
    }

    #[test]
    fn errors_are_shown_but_their_text_is_not_logged() {
        use crate::saved_texts::{check_name, SavedText};
        crate::log::init();
        let (what, name) = (format!("test {}", std::process::id()), format!("Quiet item {}", std::process::id()));
        let taken = check_name(&[SavedText::plain(&name, "x")], &name, None).unwrap_err();
        assert!(taken.contains(&name));
        let gone = format!(r"C:\Quiet folder {}\a.txt is gone.", std::process::id());
        for e in [taken, gone] {
            assert_eq!(failed(&what, e.clone()), e);
        }
        let log = std::env::current_exe().unwrap().with_file_name("drawer.log");
        let log = String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
        assert!(log.contains(&format!("clipboard window: {what} failed")));
        assert!(!log.contains("Quiet item") && !log.contains("Quiet folder"));
    }

    #[test]
    fn files_and_images_drag() {
        let dir = std::path::Path::new(r"C:\clips");
        let got: Vec<Vec<String>> = entries().iter().map(|e| dragged(e, dir).iter().map(|p| p.display().to_string()).collect()).collect();
        let none: Vec<String> = vec![];
        assert_eq!(got, [none.clone(), vec![r"C:\clips\2.png".into()], vec![r"D:\Renders\a.mov".into(), r"D:\Renders\b.mov".into()], none]);
    }

    #[test]
    fn titles() {
        let titles: Vec<String> = entries().iter().map(title).collect();
        assert_eq!(titles, ["Hello שלום", "Image 1920 × 1080", "a.mov and 1 more", "https://example.com"]);
        assert_eq!((file_name("C:\\"), file_name("C:\\a\\b\\")), ("C:", "b"));
        assert_eq!(entries().iter().map(is_code).collect::<Vec<_>>(), [true, false, false, false]);
    }
}
