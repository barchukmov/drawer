//! The search window's Clipboard mode: what was copied, newest first under
//! the pinned, with the selected one shown beside the list.

use crate::platform::shell::LaunchOutcome;
use super::store::{self, Entry};
use super::{ask, Do};
use crate::base::messages::NOT_APPLIED;
use crate::base::notices::Problem;
use crate::core::commands::{after_launch, Act, After, Meta, Offer};
use crate::core::content::{file_name, Body, Content, Icon, Look};
use crate::core::refs::Place;
use crate::core::registry;
use crate::core::steps;
use crate::settings::{self, Settings};
use crate::icons::{bundled, icon, nick_icon};
use crate::spotlight::chrome;
use crate::ui::list::{self, Change, List, Owner, Policy};
use crate::spotlight::keys::{self, key, Asks, Can, Row};
use crate::spotlight::views::{ago, key_hint, size_text};
use futures::FutureExt as _;
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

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
        let c = &e.content;
        match self {
            Filter::All => true,
            Filter::Text => matches!(c.body, Body::Text(_)) && c.look() != Look::Link,
            Filter::Links => c.look() == Look::Link,
            Filter::Files => matches!(c.body, Body::Files(_)),
            Filter::Images => matches!(c.body, Body::Image(_)),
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
        let all = match &e.content.body {
            Body::Text(t) => t.start.clone(),
            Body::Files(files) => files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>().join("\n"),
            Body::Image(_) => "image".into(),
        };
        let all = format!("{all}\n{}", e.content.origin.name()).to_lowercase();
        words.iter().all(|w| all.contains(w))
    };
    let mut found: Vec<usize> = (0..all.len()).filter(|&i| filter.takes(&all[i]) && has(&all[i])).collect();
    found.sort_by_key(|&i| !all[i].pinned);
    found
}

/// What the commands are for: the selected entry, if there is one.
pub struct Target {
    entry: Option<Entry>,
    /// See [`clean_up`].
    clean: Option<&'static str>,
}

impl Target {
    pub fn new(entry: Option<Entry>, cfg: &Settings) -> Target {
        let clean = entry.as_ref().and_then(|e| clean_up(&e.content, cfg));
        Target { entry, clean }
    }

    /// Asks the tray for something about the entry.
    fn asks(&self, what: Do, then: After) -> Option<Can> {
        let id = self.entry.as_ref()?.id.clone();
        Some(Can::work(move || {
            ask(what.clone(), &id)?;
            Ok(then)
        }))
    }
}

pub const COPY: &str = "clipboard:copy";
const COPY_PLAIN: &str = "clipboard:copy-plain";
const COPY_CLEANED: &str = "clipboard:copy-cleaned";
pub const OPEN: &str = "clipboard:open";
pub const PIN: &str = "clipboard:pin";
pub const REMOVE: &str = "clipboard:remove";
pub const SAVE: &str = "clipboard:save";
pub const NEXT_TYPE: &str = "clipboard:next-type";

/// Nothing is pasted: a copy, then out of the way. In the toolbar's order, and
/// Settings'.
pub static ROWS: [Row<Target>; 9] = [
    Row {
        id: COPY,
        title: "Copy",
        subtitle: "The copy as it was, back on the clipboard",
        keywords: "again use",
        icon: "copy",
        key: key(0, VK_RETURN),
        late: false,
        offer: |t| t.asks(Do::Copy, After::Hide),
    },
    Row {
        id: COPY_PLAIN,
        title: "Copy as plain text",
        subtitle: "Without formatting; files as their paths, an image's text",
        keywords: "unformatted paths ocr",
        icon: "file-text",
        key: key(MOD_SHIFT, VK_RETURN),
        late: false,
        offer: |t| t.asks(Do::CopyPlain, After::Hide),
    },
    Row {
        id: "clipboard:read-image",
        title: "Copy text from image",
        subtitle: "Reads the text in it",
        keywords: "ocr scan",
        icon: "scan-text",
        key: key(MOD_CONTROL, VK_T),
        late: false,
        offer: |t| matches!(t.entry.as_ref()?.content.body, Body::Image(_)).then(|| t.asks(Do::ReadImage, After::Hide)).flatten(),
    },
    Row {
        id: COPY_CLEANED,
        title: "Copy cleaned text",
        subtitle: "Its mistakes corrected; the copy stays as it is",
        keywords: "fix correct spelling clean ai",
        icon: "sparkles",
        key: key(MOD_CONTROL, VK_E),
        late: true,
        offer: |t| {
            let how = t.clean?;
            let label = if how.is_empty() { "Copy cleaned text".into() } else { format!("Copy cleaned text, {how}") };
            Some(t.asks(Do::Step(steps::CLEAN.into()), After::Hide)?.called(label))
        },
    },
    Row {
        id: OPEN,
        title: "Open link or folder",
        subtitle: "In the browser, or where the files are",
        keywords: "browser explorer reveal show",
        icon: "external-link",
        key: key(MOD_CONTROL, VK_RETURN),
        late: false,
        offer: |t| {
            let content = &t.entry.as_ref()?.content;
            let open = opener(content)?;
            Some(Can::work(move || after_launch(open())).called(if content.link().is_some() { "Open link" } else { "Show in folder" }))
        },
    },
    Row {
        id: SAVE,
        title: "Save",
        subtitle: "Under a name, among the saved items",
        keywords: "keep snippet bookmark name",
        icon: "bookmark",
        key: key(MOD_CONTROL, VK_S),
        late: true,
        offer: |t| t.entry.as_ref().map(|_| Can::host()),
    },
    Row {
        id: PIN,
        title: "Pin",
        subtitle: "Above the others, and never cleared",
        keywords: "keep top unpin favorite",
        icon: "pin",
        key: key(MOD_CONTROL, VK_P),
        late: false,
        offer: |t| {
            let (what, label) = if t.entry.as_ref()?.pinned { (Do::Unpin, "Unpin") } else { (Do::Pin, "Pin") };
            Some(t.asks(what, After::Changed)?.called(label))
        },
    },
    Row {
        id: REMOVE,
        title: "Remove",
        subtitle: "From the history",
        keywords: "delete forget",
        icon: "x",
        key: key(0, VK_DELETE),
        late: false,
        offer: |t| t.asks(Do::Remove, After::Changed),
    },
    Row {
        id: NEXT_TYPE,
        title: "Next type",
        subtitle: "All, text, links, files, images, pinned",
        keywords: "filter kind tab",
        icon: "chevron-right",
        key: key(0, VK_TAB),
        late: false,
        offer: |_| Some(Can::host()),
    },
];

static ASKS: Asks = Asks::new();

/// Does it: what asks the tray in its turn, and what opens something at once.
fn begin(meta: &Meta, work: Arc<dyn Fn() -> Result<After, Problem> + Send + Sync>) -> impl Future<Output = Result<After, Problem>> + use<> {
    if meta.id == OPEN { keys::work(meta, work).left_future() } else { ASKS.work(meta, work).right_future() }
}

fn offers(t: &Target) -> Vec<Offer> {
    keys::offers(registry::shared(), &ROWS, t)
}

/// What a button does, shown when the entry was as it was. `now`: what's offered
/// for that entry, None if it's gone.
fn chosen(now: Option<Vec<Offer>>, shown: &Offer) -> Result<Offer, Problem> {
    keys::by_label(&now.ok_or("That copy is gone.")?, shown)
}

pub(crate) struct Clipboard {
    list: List<Entry, String>,
    filter: Filter,
    error: Option<String>,
    /// The copy being saved, and the query from before: the query box takes
    /// its name.
    naming: Option<(Entry, String)>,
    /// Only the latest read may publish, and only while this pane is visible.
    _read: Option<Task<()>>,
}

impl Clipboard {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list = List::new(Policy::Stay, |e: &Entry| &e.id, "Search the clipboard", window, cx);
        Self { list, filter: Filter::All, naming: None, error: None, _read: None }
    }

    /// The window closed, or switched to the other mode.
    pub(crate) fn closed(&mut self) {
        self._read = None;
        self.list.close_menu();
        self.naming = None;
    }

    /// Starts over each time: everything, with the newest copy selected.
    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::spotlight::read_shortcuts();
        self.naming = None;
        self.list.clear(window, cx);
        self.filter = Filter::All;
        self.error = None;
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

    fn filter_query(&self, cx: &App) -> String {
        match &self.naming {
            Some((_, query)) => query.clone(),
            None => self.list.query(cx),
        }
    }

    fn loaded(&mut self, result: Result<Vec<Entry>, String>, cx: &mut Context<Self>) {
        let query = self.filter_query(cx);
        // On opening, the newest copy can be below older pinned entries.
        let change = if self.list.current().is_none() {
            Change::Reset(result.as_ref().ok().and_then(|rows| rows.first()).map(|e| e.id.clone()))
        } else {
            Change::Refresh
        };
        if result.is_ok() {
            self.error = None;
        } else {
            crate::log!("clipboard window: reading the history failed");
        }
        self.list.read(result, change, |all| matching(all, self.filter, &query));
        cx.notify();
    }

    fn arrange(&mut self, change: Change, cx: &mut Context<Self>) {
        let query = self.filter_query(cx);
        let all = self.list.all();
        self.list.arrange(matching(all, self.filter, &query), change);
        cx.notify();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.arrange(Change::Reset(None), cx);
    }

    /// The query box takes a name for the copy; Enter saves, Esc cancels.
    fn start_naming(&mut self, e: Entry, window: &mut Window, cx: &mut Context<Self>) {
        let base = match e.content.body {
            Body::Image(_) => "Image".to_string(),
            Body::Files(_) => e.content.title(),
            Body::Text(_) => String::new(),
        };
        let name = if base.is_empty() { base } else { crate::saved_texts::free_name(&crate::settings::load().saved_texts, &base) };
        let query = match self.naming.take() {
            Some((_, query)) => query,
            None => self.list.query(cx),
        };
        self.naming = Some((e, query));
        self.error = None;
        self.list.input.update(cx, |s, cx| {
            s.set_value(name, window, cx);
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    fn stop_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, query)) = self.naming.take() {
            self.list.input.update(cx, |s, cx| s.set_value(query, window, cx));
            self.arrange(Change::Refresh, cx);
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::saved_texts::{self as texts, SavedText};
        let Some((e, _)) = self.naming.clone() else { return };
        let typed = self.list.query(cx);
        if let Err(e) = texts::check_name(&crate::settings::load().saved_texts, &typed, None) {
            return self.fail("naming a saved item", e, cx);
        }
        self.stop_naming(window, cx);
        let saved = cx.background_spawn(async move {
            let (text, copy) = texts::keep(&e)?;
            let spare = copy.clone();
            crate::settings::edit_confirmed(|_| false, |s| {
                let name = texts::check_name(&s.saved_texts, &typed, None)?;
                s.saved_texts.push(SavedText { name, text, copy });
                Ok(())
            })
            .inspect_err(|_| texts::discard(spare))
        });
        cx.spawn(async move |this, cx| {
            let result = saved.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok((settings, (), told)) => {
                    if let Some(warning) = told.or_warn(NOT_APPLIED) {
                        this.show_error(warning, cx);
                    }
                    crate::settings_ui::changed(settings, cx);
                    cx.notify();
                }
                Err(e) => this.fail("saving an item", e, cx),
            });
        })
        .detach();
    }

    /// A key, or a click that stands for one: does this to the selected entry.
    fn run(&mut self, command: &Meta, window: &mut Window, cx: &mut Context<Self>) {
        let target = Target::new(self.list.current().cloned(), &settings::get());
        if target.entry.is_none() && command.id != NEXT_TYPE {
            return; // an empty list says so itself
        }
        self.perform(keys::by_key(&offers(&target), command), target, window, cx);
    }

    /// A button of this entry.
    fn press_tool(&mut self, id: &str, shown: &Offer, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.list.rows().find(id).cloned();
        let target = Target::new(now, &settings::get());
        let offer = chosen(target.entry.is_some().then(|| offers(&target)), shown);
        self.perform(offer, target, window, cx);
    }

    /// Does it, or says why it can't be done.
    fn perform(&mut self, offer: Result<Offer, Problem>, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let Offer { meta, act, .. } = match offer {
            Ok(offer) => offer,
            Err(e) => return self.show_error(e.text, cx),
        };
        match (act, meta.id.as_str(), target.entry) {
            (Act::Host, NEXT_TYPE, _) => {
                let at = FILTERS.iter().position(|f| f.0 == self.filter).unwrap_or(0);
                self.set_filter(FILTERS[(at + 1) % FILTERS.len()].0, cx);
            }
            (Act::Host, SAVE, Some(e)) => self.start_naming(e, window, cx),
            (Act::Host, ..) => self.show_error("The clipboard history can't do that.".into(), cx),
            (Act::Switch(mode), ..) => crate::spotlight::shell::switch_to(mode, window, cx),
            (Act::Work(work), ..) => {
                self.list.focus(window, cx);
                let session = crate::spotlight::session();
                let done = begin(&meta, work);
                cx.spawn(async move |this, cx| {
                    let result = done.await;
                    if !session.is_current() {
                        return;
                    }
                    match result {
                        Ok(After::Opened | After::Hide) => hide(),
                        // The tray says when it has changed (`changed`).
                        Ok(After::Changed | After::Stay) => {}
                        // Not logged: it may name the copied file or link.
                        Err(e) => {
                            let _ = this.update(cx, |this, cx| this.show_error(e.text, cx));
                        }
                    }
                })
                .detach();
            }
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
        if self.menu_key(ks, window, cx) {
            return;
        }
        let command = self.list.binding(Place::Clipboard, ks, cx);
        // Ctrl+C copies the entry, unless it's bound to something else or
        // there's text selected in the query to copy.
        let ctrl_c = ks.key == "c" && m.control && !m.alt && !m.shift && !m.platform;
        let command = command.or_else(|| (ctrl_c && self.list.input.read(cx).selected_value().is_empty()).then(|| keys::meta(COPY)).flatten().map(Ok));
        if let Some(command) = command {
            match command {
                Ok(command) => self.run(&command, window, cx),
                Err(missing) => self.show_error(missing.text, cx),
            }
            cx.stop_propagation();
            return;
        }
        self.navigate(&ks.key, window, cx);
    }

    /// The mouse went down on this entry, maybe to drag its files.
    fn press(e: &Entry, cx: &mut Context<Self>) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        let (files, this) = (Rc::new(e.content.files()), cx.weak_entity());
        move |ev, window, _| {
            window.prevent_default(); // the query box keeps the focus
            let (files, this) = (files.clone(), this.clone());
            crate::drag::press(ev.position, move || files.to_vec(), move |e, cx| {
                let _ = this.update(cx, |this, cx| this.fail("dragging files", e, cx));
            });
        }
    }

    fn preview(&self, e: &Entry, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let body = div().id(SharedString::from(e.id.clone())).flex_1().min_h_0().p_3().text_sm().on_mouse_down(MouseButton::Left, Self::press(e, cx));
        let c = &e.content;
        let (body, about) = match &c.body {
            Body::Image(i) => (
                body.flex().items_center().justify_center().child(img(i.view()).max_w_full().max_h_full().object_fit(ObjectFit::ScaleDown)),
                format!("{} × {}, {}", i.size.0, i.size.1, size_text(i.bytes)),
            ),
            Body::Files(files) => (
                body.overflow_y_scroll().child(v_flex().gap_2().children(files.iter().take(200).map(|f| {
                    let f: &str = &f.to_string_lossy();
                    let (name, folder) = (file_name(f).to_string(), f[..f.len() - file_name(f).len().min(f.len())].to_string());
                    h_flex().gap_3().min_w_0().child(nick_icon(f, px(24.), cx)).child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(name))
                            .child(div().text_xs().truncate().text_color(cx.theme().muted_foreground).child(folder)),
                    )
                }))),
                format!("{} file{}", files.len(), if files.len() == 1 { "" } else { "s" }),
            ),
            Body::Text(t) => {
                let text: String = t.start.chars().take(SHOWN_CHARS).collect();
                let swatch = match c.look() {
                    Look::Color(c) => Some(rgb(c)),
                    _ => None,
                };
                (
                    body.overflow_y_scroll()
                        .when_some(swatch, |d, c| d.child(div().w_full().h(px(120.)).mb_3().rounded(px(8.)).bg(c)))
                        .child(div().w_full().when(c.is_code(), |d| d.font_family("Consolas")).child(text)),
                    format!("{} character{}", t.chars, if t.chars == 1 { "" } else { "s" }),
                )
            }
        };
        // Copying has the row and Enter, and is no more than a click there.
        let shown = offers(&Target::new(Some(e.clone()), &settings::get()));
        let tools = list::toolbar(&e.id, shown, &[COPY, COPY_PLAIN, NEXT_TYPE], |o| {
            let sign = if o.label() == "Show in folder" { "folder" } else { bundled(&o.meta.icon) };
            (e.pinned && o.meta.id == PIN, sign)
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
                        .child(div().truncate().child(c.origin.name().to_string()))
                        .child(div().truncate().text_color(cx.theme().muted_foreground).child(about)),
                )
                .child(tools),
        )
    }
}

impl Owner for Clipboard {
    type Row = Entry;
    type Target = String;

    fn list(&mut self) -> &mut List<Entry, String> {
        &mut self.list
    }

    fn query_changed(&mut self, cleared: bool, _: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_some() {
            return;
        }
        self.arrange(if cleared { Change::Refresh } else { Change::Reset(None) }, cx);
    }

    fn selected(&mut self, _: &mut Context<Self>) {
        self.error = None;
    }

    fn clicked(&mut self, ev: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = self.list.history_click(ev, COPY, window, cx) {
            self.run(&command, window, cx);
        }
    }

    fn menu(&self) -> Option<(String, Vec<Offer>)> {
        if self.naming.is_some() {
            return None;
        }
        let e = self.list.current()?;
        let mut rows = offers(&Target::new(Some(e.clone()), &settings::get()));
        rows.retain(|o| o.meta.id != NEXT_TYPE);
        Some((e.id.clone(), rows))
    }

    fn pick(&mut self, id: String, shown: &Offer, window: &mut Window, cx: &mut Context<Self>) {
        self.press_tool(&id, shown, window, cx);
    }

    fn row(&self, ix: usize, row: Stateful<Div>, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = self.list.rows().get(ix) else { return div().into_any_element() };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let below = [e.content.origin.name().to_string(), e.when().map(ago).unwrap_or_default()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        row
            .child(lead(&e.content, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().child(e.content.title()))
                    .child(div().text_xs().truncate().text_color(muted).child(below)),
            )
            .when(e.pinned, |d| d.child(icon("pin").size(px(14.)).text_color(muted)))
            .on_mouse_down(MouseButton::Left, Self::press(e, cx))
            .into_any_element()
    }
}

/// Before a row's title: the image itself, the files' icon, a colour, or an
/// icon for the kind of text.
pub fn lead(c: &Content, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let frame = div().size(px(32.)).flex_shrink_0().flex().items_center().justify_center().rounded(px(5.)).overflow_hidden();
    match c.icon() {
        Icon::Picture(f) => frame.bg(theme.muted).child(img(f).size_full().rounded(px(5.)).object_fit(ObjectFit::Cover)),
        Icon::OfFile(f) => frame.child(nick_icon(&f.to_string_lossy(), px(28.), cx)),
        Icon::Swatch(c) => frame.bg(rgb(c)).border_1().border_color(theme.border),
        // No background, as behind the icon of a file.
        Icon::Sign(name) => frame.when(!matches!(c.body, Body::Files(_)), |d| d.bg(theme.muted)).child(icon(name).size(px(16.)).text_color(theme.muted_foreground)),
    }
    .into_any_element()
}

/// What opens a link, or the folder the files are in. None for anything else.
fn opener(c: &Content) -> Option<impl Fn() -> LaunchOutcome + Send + Sync + 'static> {
    let link = c.link().map(String::from);
    let first = match &c.body {
        Body::Files(files) => files.first().cloned(),
        _ => None,
    };
    if link.is_none() && first.is_none() {
        return None;
    }
    Some(move || match (&link, &first) {
        (Some(url), _) => crate::platform::shell::open(url),
        (None, Some(f)) if !f.exists() => LaunchOutcome::Failed(format!("{} is gone.", f.display())),
        (None, Some(f)) => crate::platform::shell::reveal(f),
        (None, None) => unreachable!(),
    })
}

/// Whether there's a text to clean up here, and the user has to know before
/// that it goes to a cloud service: else that's empty.
fn clean_up(c: &Content, cfg: &Settings) -> Option<&'static str> {
    let Body::Text(t) = &c.body else { return None };
    if c.look() != Look::Plain || t.start.trim().is_empty() {
        return None;
    }
    Some(match steps::uses_cloud(&t.start, t.full.is_none(), cfg) {
        Some(true) => "with a cloud service",
        Some(false) => "",
        None => "maybe with a cloud service",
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
        let empty = "Nothing copied yet";
        let preview = self.list.current().map(|e| self.preview(e, cx).into_any_element());
        let list = self.list.view("copies", "clipboard-list", empty, cx);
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
        // Only what the selected entry has.
        let target = Target::new(self.list.current().cloned(), &settings::get());
        let offers = offers(&target);
        let cleaned = if target.clean.is_none_or(str::is_empty) { "Copy cleaned" } else { "Copy cleaned (cloud)" };
        let hints = [(COPY, "Copy"), (COPY_PLAIN, "Copy as plain text"), (COPY_CLEANED, cleaned), (PIN, if target.entry.as_ref().is_some_and(|e| e.pinned) { "Unpin" } else { "Pin" }), (REMOVE, "Remove")];
        let hints = hints.into_iter().filter(|(id, _)| offers.iter().any(|o| o.meta.id == *id));
        let hints: Vec<_> = match &self.naming {
            Some(_) => vec![h_flex().child("Enter saves · Esc cancels")],
            None => hints.filter_map(|(c, what)| key_hint(c, what, cx)).collect(),
        };
        let theme = cx.theme();
        let (sign, extras) = match &self.naming {
            Some((e, _)) => {
                let what = div().flex_shrink_0().max_w(px(220.)).truncate().px_2().py_0p5().rounded(px(6.)).bg(theme.secondary).text_sm().child(format!("Name for {}", e.content.title()));
                ("bookmark", vec![what.into_any_element()])
            }
            None => ("clipboard-list", vec![]),
        };
        let top = chrome::header(sign, &self.list.input, extras, cx);
        let filters = Some(h_flex().flex_shrink_0().gap_1().px_3().py_2().children(filters));
        let bottom = chrome::footer(self.error.as_deref().or(self.list.warning()), hints, cx);
        chrome::history(top, filters, list, preview, bottom, cx).children(self.list.menu_layer(cx))
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{begin, chosen, clean_up, failed, matching, Entry, Filter, Settings, Target, ROWS};
    use crate::clipboard::store;
    use crate::core::commands::{After, Offer};
    use crate::core::refs::Place;
    use crate::spotlight::keys::{self, tests::{commands, ids, keys_agree}};
    use std::sync::{mpsc, Arc, Mutex};

    fn entries() -> Vec<Entry> {
        let lines = [
            r#"{"id":"1","kind":"text","text":"\n  Hello שלום\nmore","app":"Zed","time":0,"pinned":false,"long":false,"chars":18,"files":[],"w":0,"h":0,"bytes":22,"hash":1}"#,
            r#"{"id":"2","kind":"image","w":1920,"h":1080,"app":"Blender","time":0,"pinned":false,"text":"","long":false,"chars":0,"files":[],"bytes":512,"hash":2}"#,
            r#"{"id":"3","kind":"files","files":["D:\\Renders\\a.mov","D:\\Renders\\b.mov"],"app":"Explorer","time":0,"pinned":false,"text":"","long":false,"chars":0,"w":0,"h":0,"bytes":0,"hash":3}"#,
            r#"{"id":"4","kind":"text","text":"https://example.com","app":"Google Chrome","pinned":true,"time":0,"long":false,"chars":19,"files":[],"w":0,"h":0,"bytes":19,"hash":4}"#,
        ];
        store::parse(&lines.join("\n"), std::path::Path::new(r"C:\clips")).unwrap()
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
    fn a_text_is_cleaned_and_the_cloud_is_named_first() {
        use crate::core::content::{Content, Origin};
        use crate::settings::{Engine, Secret};
        let all = entries();
        let local = Settings::default();
        assert_eq!([0, 1, 2, 3].map(|i: usize| clean_up(&all[i].content, &local)), [Some(""), None, None, None]);
        let text = |t: &str| Content::plain(t.into(), Origin::Unknown);
        assert_eq!([" \n", "#fa0"].map(|t| clean_up(&text(t), &local)), [None, None]);
        let auto = Settings { gemini_key: Secret("k".into()), ..Settings::default() };
        assert_eq!([" hi", "שלום"].map(|t| clean_up(&text(t), &auto)), [Some(""), Some("with a cloud service")]);
        assert_eq!(clean_up(&text("hi"), &Settings { engine: Engine::Cloud, ..auto.clone() }), Some("with a cloud service"));
        // Only the start of a long one is known here.
        let mut long = text("hi");
        if let super::Body::Text(t) = &mut long.body {
            t.full = Some("x.txt".into());
        }
        assert_eq!((clean_up(&long, &auto), clean_up(&long, &local)), (Some("maybe with a cloud service"), Some("")));
    }

    fn offered(e: Option<&Entry>) -> Vec<Offer> {
        keys::offers(&commands(), &ROWS, &Target::new(e.cloned(), &Settings::default()))
    }

    /// The files of these entries aren't there: an offer that reads one would
    /// miss it.
    #[test]
    fn what_can_be_done_with_each_kind_of_copy() {
        let all = entries();
        let r = commands();
        for (what, e, has) in [
            ("a text", Some(&all[0]), "copy copy-plain copy-cleaned save pin remove next-type"),
            ("an image", Some(&all[1]), "copy copy-plain read-image save pin remove next-type"),
            ("files", Some(&all[2]), "copy copy-plain open save pin remove next-type"),
            ("a link", Some(&all[3]), "copy copy-plain open save pin remove next-type"),
            ("nothing", None, "next-type"),
        ] {
            let offers = offered(e);
            keys_agree(&r, Place::Clipboard, &offers);
            assert_eq!(ids(&offers).iter().map(|id| id.strip_prefix("clipboard:").unwrap()).collect::<Vec<_>>().join(" "), has, "{what}");
        }
        let label = |i: usize, id: &str| offered(Some(&all[i])).into_iter().find(|o| o.meta.id == id).unwrap().label().to_string();
        assert_eq!((label(2, "clipboard:open"), label(3, "clipboard:open")), ("Show in folder".into(), "Open link".into()));
        assert_eq!((label(0, "clipboard:pin"), label(3, "clipboard:pin")), ("Pin".into(), "Unpin".into()));
        assert_eq!(label(0, "clipboard:copy-cleaned"), "Copy cleaned text");
    }

    /// While the tray is slow to take a Pin, the Remove after it waits, and a
    /// link still opens.
    #[test]
    fn requests_keep_their_order_and_links_do_not_wait() {
        let r = commands();
        let meta = |id| r.find(id).unwrap().meta;
        let (go, wait) = mpsc::channel::<()>();
        let (sent, tray) = mpsc::channel();
        let (wait, first) = (Mutex::new(wait), sent.clone());
        let pin = begin(&meta(super::PIN), Arc::new(move || {
            wait.lock().unwrap().recv().unwrap();
            first.send("pin").unwrap();
            Ok(After::Changed)
        }));
        let remove = begin(&meta(super::REMOVE), Arc::new(move || {
            sent.send("remove").unwrap();
            Ok(After::Changed)
        }));
        assert_eq!(futures::executor::block_on(begin(&meta(super::OPEN), Arc::new(|| Ok(After::Opened)))), Ok(After::Opened));
        assert!(tray.recv_timeout(std::time::Duration::from_millis(100)).is_err());
        go.send(()).unwrap();
        assert_eq!(futures::executor::block_on(async { (pin.await, remove.await) }), (Ok(After::Changed), Ok(After::Changed)));
        assert_eq!(tray.iter().collect::<Vec<_>>(), ["pin", "remove"]);
    }

    #[test]
    fn a_button_of_a_copy_that_changed_or_went_is_refused() {
        let all = entries();
        let open = offered(Some(&all[3])).into_iter().find(|o| o.meta.id == "clipboard:open").unwrap();
        assert_eq!(chosen(Some(offered(Some(&all[3]))), &open).unwrap().label(), "Open link");
        assert_eq!(chosen(Some(offered(Some(&all[0]))), &open).err().unwrap().text, "\"Open link or folder\" can't be done here.");
        assert_eq!(chosen(None, &open).err().unwrap().text, "That copy is gone.");
        // It was pinned meanwhile: "Pin" still pins, and doesn't undo that.
        let pin = offered(Some(&all[0])).into_iter().find(|o| o.meta.id == "clipboard:pin").unwrap();
        let mut pinned = all[0].clone();
        pinned.pinned = true;
        assert_eq!(chosen(Some(offered(Some(&pinned))), &pin).unwrap().label(), "Pin");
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
}
