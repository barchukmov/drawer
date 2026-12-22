//! The search window's Clipboard mode: what was copied, newest first under
//! the pinned, with the selected one shown beside the list.

use super::store::{self, Entry, Kind, Look};
use super::{ask, Do};
use crate::bindings;
use crate::icons::{icon, nick_icon};
use crate::spotlight::chrome::{self, LIST_PAD, PAGE};
use crate::spotlight::control::Mode;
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
use std::time::{Duration, SystemTime};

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
fn title(e: &Entry) -> String {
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

pub(crate) struct Clipboard {
    input: Entity<InputState>,
    all: Rc<Vec<Entry>>,
    /// The list file's time when `all` was read.
    read_at: Option<SystemTime>,
    shown: Vec<usize>,
    filter: Filter,
    /// The selected entry's id.
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    error: Option<String>,
    /// Looks for new copies while the window shows.
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl Clipboard {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search the clipboard"));
        let subs = vec![
            cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    this.selected = None;
                    this.arrange(cx);
                }
            }),
        ];
        Clipboard { input, all: Rc::default(), read_at: None, shown: Vec::new(), filter: Filter::All, selected: None, scroll: UniformListScrollHandle::new(), error: None, _watch: None, _subs: subs }
    }

    /// The window closed, or switched to the other mode.
    pub(crate) fn closed(&mut self) {
        self._watch = None;
    }

    /// Starts over each time: everything, with the newest copy selected.
    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::spotlight::read_shortcuts();
        self.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.filter = Filter::All;
        self.error = None;
        self.read_at = None;
        self.selected = None;
        self.reload(cx);
        // The newest, though pinned ones may be above it.
        self.selected = self.all.first().map(|e| e.id.clone());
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
                self.place(was, cx);
            }
            Err(e) => crate::log!("clipboard window: {e}"), // the next look may do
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

    fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if command == Command::NextType {
            let at = FILTERS.iter().position(|f| f.0 == self.filter).unwrap_or(0);
            return self.set_filter(FILTERS[(at + 1) % FILTERS.len()].0, cx);
        }
        let Some(e) = self.current().cloned() else { return };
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
                let done = crate::jobs::launch_then("Open from the clipboard history".into(), open);
                cx.spawn(async move |this, cx| match crate::jobs::launched(done.await) {
                    Ok(()) => hide(),
                    Err(e) => {
                        let _ = this.update(cx, |this, cx| this.fail(e, cx));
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
                self.read_at = None;
                self.reload(cx);
                self.input.update(cx, |s, cx| s.focus(window, cx));
            }
            Err(e) => self.fail(e, cx),
        }
    }

    fn fail(&mut self, e: String, cx: &mut Context<Self>) {
        crate::log!("clipboard window: {e}");
        self.error = Some(e);
        cx.notify();
    }

    pub(crate) fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ks.modifiers;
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

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = self.shown.get(ix).and_then(|&i| self.all.get(i)) else { return div().into_any_element() };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let selected = self.selected.as_ref() == Some(&e.id);
        let below = [e.app.clone(), e.when().map(ago).unwrap_or_default()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        chrome::row(selected, cx)
            .id(ix)
            .child(lead(e, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().child(title(e)))
                    .child(div().text_xs().truncate().text_color(muted).child(below)),
            )
            .when(e.pinned, |d| d.child(icon("pin").size(px(14.)).text_color(muted)))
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
        let body = div().id(SharedString::from(e.id.clone())).flex_1().min_h_0().p_3().text_sm();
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
/// icon for the kind of text.
fn lead(e: &Entry, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let frame = div().size(px(32.)).flex_shrink_0().flex().items_center().justify_center().rounded(px(5.)).overflow_hidden();
    let sign = |name: &str| icon(name).size(px(16.)).text_color(theme.muted_foreground);
    match e.kind {
        Kind::Image => {
            let picture: PathBuf = store::file(&store::dir(), &e.id, "icon.png");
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
fn opener(e: &Entry) -> Option<impl FnOnce() -> Result<(), String> + Send + 'static> {
    let link = (e.look() == Look::Link).then(|| e.text.trim().to_string());
    let first = e.files.first().cloned();
    if link.is_none() && first.is_none() {
        return None;
    }
    Some(move || match (link, first) {
        (Some(url), _) => crate::spotlight::sources::apps::shell_execute("open", &url, None),
        (None, Some(f)) if !std::path::Path::new(&f).exists() => Err(format!("{f} is gone.")),
        (None, Some(f)) => crate::spotlight::sources::everything::reveal(std::path::Path::new(&f)),
        (None, None) => Ok(()),
    })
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
        let hints: Vec<_> = hints.into_iter().filter_map(|(c, what)| key_hint(c, what, cx)).collect();
        let list = match empty {
            Some(text) => chrome::message("clipboard-list", text, cx).into_any_element(),
            None => div().size_full().py(px(LIST_PAD)).child(list).into_any_element(),
        };
        chrome::frame(cx)
            .child(chrome::header("clipboard-list", &self.input, Mode::Clipboard, vec![], cx))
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
    use super::{file_name, is_code, matching, title, Entry, Filter};
    use crate::clipboard::store;

    fn entries() -> Vec<Entry> {
        // one each time: the tests run side by side, and each removes its own
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("drawer-test-clip-window-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lines = [
            r#"{"id":"1","kind":"text","text":"\n  Hello שלום\nmore","app":"Zed"}"#,
            r#"{"id":"2","kind":"image","w":1920,"h":1080,"app":"Blender"}"#,
            r#"{"id":"3","kind":"files","files":["D:\\Renders\\a.mov","D:\\Renders\\b.mov"],"app":"Explorer"}"#,
            r#"{"id":"4","kind":"text","text":"https://example.com","app":"Google Chrome","pinned":true}"#,
        ];
        std::fs::write(store::list_path(&dir), lines.join("\n")).unwrap();
        let all = store::read(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        all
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
    fn titles() {
        let titles: Vec<String> = entries().iter().map(title).collect();
        assert_eq!(titles, ["Hello שלום", "Image 1920 × 1080", "a.mov and 1 more", "https://example.com"]);
        assert_eq!((file_name("C:\\"), file_name("C:\\a\\b\\")), ("C:", "b"));
        assert_eq!(entries().iter().map(is_code).collect::<Vec<_>>(), [true, false, false, false]);
    }
}
