//! The search window's Convert mode: recent videos, images, sounds and PDFs,
//! and beside them what to make of the ticked ones. Videos, images and sounds
//! become other formats or sizes, cropped and trimmed; PDFs are combined and
//! separated. The tray does the work (`crate::converting`).

use super::chrome::{self, LIST_PAD, PAGE};
use super::preview::{self, Content};
use super::sources::everything::{self, FileHit};
use super::view::Views;
use super::watch::{Form, Watch, EDIT_AREA};
use crate::convert::{Format, Goal, Job, Kind, Size};
use crate::converting::{ask_tray, Request};
use crate::search::item::Item;
use crate::search::source::Source as _;
use crate::{media, pdf};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const HEIGHT: f32 = 670.;
const FOUND: u32 = 200;
/// Opened again within this, it goes on with what was ticked and chosen.
const KEPT: Duration = Duration::from_secs(600);
/// Typing, or moving through the list, goes on: wait for the last.
const SETTLE: Duration = Duration::from_millis(120);

/// Those ffmpeg reads.
const IMAGES: &[&str] = &["png", "jpg", "jpeg", "jfif", "webp", "bmp", "tif", "tiff", "heic", "avif", "psd"];

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Media(Kind),
    Pdf,
}

fn what(path: &Path) -> Option<What> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    Some(match ext.as_str() {
        "pdf" => What::Pdf,
        e if IMAGES.contains(&e) => What::Media(Kind::Image),
        // A GIF moves: it can become a video.
        e if media::is_video(e) || e == "gif" => What::Media(Kind::Video),
        e if media::is_sound(e) => What::Media(Kind::Sound),
        _ => return None,
    })
}

pub fn takes(path: &Path) -> bool {
    what(path).is_some()
}

/// What all of these are. A video among sounds is there for its sound. None
/// if nothing can be done with them together.
fn together(all: impl Iterator<Item = What>) -> Option<What> {
    use Kind::*;
    all.map(Some)
        .reduce(|a, b| match (a?, b?) {
            (a, b) if a == b => Some(a),
            (What::Media(Video), What::Media(Sound)) | (What::Media(Sound), What::Media(Video)) => Some(What::Media(Sound)),
            _ => None,
        })
        .flatten()
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Videos,
    Images,
    Sound,
    Pdfs,
}

const FILTERS: [(Filter, &str); 5] = [(Filter::All, "All"), (Filter::Videos, "Videos"), (Filter::Images, "Images"), (Filter::Sound, "Sound"), (Filter::Pdfs, "PDFs")];

/// The search for Everything.
fn search(filter: Filter, query: &str) -> String {
    let videos = || media::VIDEOS.iter().chain(&["gif"]);
    let all: Vec<&str> = match filter {
        Filter::All => videos().chain(IMAGES).chain(media::SOUNDS).chain(&["pdf"]).copied().collect(),
        Filter::Videos => videos().copied().collect(),
        Filter::Images => IMAGES.to_vec(),
        Filter::Sound => media::SOUNDS.to_vec(),
        Filter::Pdfs => vec!["pdf"],
    };
    let mut s = format!("ext:{} !\"\\$Recycle.Bin\\\" !\"\\AppData\\\"", all.join(";"));
    match query.trim() {
        // What programs keep for themselves isn't what one looks for.
        "" => s += " !\"\\Program Files\" !\"\\ProgramData\\\" !\"C:\\Windows\\\" !\"\\node_modules\\\" !\"\\.\"",
        q => s += &format!(" <{q}>"),
    }
    s
}

/// What to make of files of one kind.
#[derive(Clone, Copy, PartialEq)]
struct Choice {
    format: Format,
    goal: Goal,
    size: Size,
}

const fn make(format: Format, goal: Goal, size: Size) -> Choice {
    Choice { format, goal, size }
}

fn presets(kind: Kind) -> &'static [(&'static str, Choice)] {
    const MB: u64 = 1_000_000;
    match kind {
        Kind::Video => const { &[
            ("MP4", make(Format::H264, Goal::High, Size::Same)),
            ("Small MP4", make(Format::H264, Goal::Small, Size::Short(1080))),
            ("Under 10 MB", make(Format::H264, Goal::Bytes(10 * MB), Size::Same)),
            ("WebM", make(Format::WebM, Goal::Medium, Size::Same)),
            ("MP3", make(Format::Mp3, Goal::High, Size::Same)),
        ] },
        Kind::Image => const { &[
            ("WebP", make(Format::WebP, Goal::Medium, Size::Same)),
            ("Small WebP", make(Format::WebP, Goal::Small, Size::Short(1080))),
            ("JPG", make(Format::Jpg, Goal::High, Size::Same)),
            ("Under 1 MB", make(Format::Jpg, Goal::Bytes(MB), Size::Same)),
            ("PNG", make(Format::Png, Goal::High, Size::Same)),
        ] },
        Kind::Sound => const { &[
            ("MP3", make(Format::Mp3, Goal::High, Size::Same)),
            ("Small MP3", make(Format::Mp3, Goal::Small, Size::Same)),
            ("Under 10 MB", make(Format::Mp3, Goal::Bytes(10 * MB), Size::Same)),
            ("WAV", make(Format::Wav, Goal::High, Size::Same)),
        ] },
    }
}

fn label(f: Format) -> &'static str {
    match f {
        Format::H264 => "MP4",
        Format::H265 => "MP4 H.265",
        Format::ProRes => "ProRes",
        f => f.title(),
    }
}

/// The boxes to type numbers in.
struct Boxes {
    mb: Entity<InputState>,
    rate: Entity<InputState>,
    width: Entity<InputState>,
    height: Entity<InputState>,
}

#[derive(Clone, Copy)]
enum Typed {
    Mb,
    Rate,
    Size,
}

fn number(input: &Entity<InputState>, cx: &App) -> Option<f64> {
    input.read(cx).value().trim().replace(',', ".").parse().ok().filter(|v: &f64| *v > 0. && v.is_finite())
}

/// Bytes as megabytes to type: 10, 2.5.
fn megabytes(n: u64) -> String {
    format!("{}", (n as f64 / 1e4).round() / 100.)
}

pub(crate) struct Convert {
    input: Entity<InputState>,
    views: Views,
    /// The ticked ones that aren't among the found, then the found.
    items: Vec<Item>,
    /// In the order they were ticked, which is a combined PDF's.
    ticked: Vec<Item>,
    filter: Filter,
    selected: usize,
    scroll: UniformListScrollHandle,
    watch: Entity<Watch>,
    /// For video, image and sound, each with its own boxes.
    choices: [(Kind, Choice, Boxes); 3],
    /// Which pages to separate: "1-3, 5". Empty: each.
    pages: Entity<InputState>,
    count: Option<(PathBuf, Result<usize, String>)>,
    /// A file to begin with, from Search.
    given: Option<PathBuf>,
    left: Option<Instant>,
    looked: bool,
    error: Option<String>,
    _find: Option<Task<()>>,
    _look: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl Convert {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let small = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let input = small("Convert videos, images, sound and PDFs", window, cx);
        let pages = small("1-3, 5", window, cx);
        let mut subs = vec![
            cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    this.find(true, cx);
                }
            }),
            cx.subscribe(&pages, |_, _, _: &InputEvent, cx| cx.notify()),
        ];
        let choices = [Kind::Video, Kind::Image, Kind::Sound].map(|kind| {
            let boxes = Boxes { mb: small("–", window, cx), rate: small("–", window, cx), width: small("W", window, cx), height: small("H", window, cx) };
            for (input, what) in [(&boxes.mb, Typed::Mb), (&boxes.rate, Typed::Rate), (&boxes.width, Typed::Size), (&boxes.height, Typed::Size)] {
                subs.push(cx.subscribe_in(input, window, move |this, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::Change = ev {
                        this.typed(kind, what, window, cx);
                    }
                }));
            }
            (kind, presets(kind)[0].1, boxes)
        });
        Convert {
            input,
            views: super::views::standard(),
            items: Vec::new(),
            ticked: Vec::new(),
            filter: Filter::All,
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            watch: cx.new(|_| Watch::new(true)),
            choices,
            pages,
            count: None,
            given: None,
            left: None,
            looked: false,
            error: None,
            _find: None,
            _look: None,
            _subs: subs,
        }
    }

    /// Opens with this file ticked, the next time it does.
    pub(crate) fn give(&mut self, file: PathBuf) {
        self.given = Some(file);
    }

    pub(crate) fn closed(&mut self, cx: &mut Context<Self>) {
        (self._find, self._look) = (None, None);
        self.watch.update(cx, |w, cx| w.pause(cx));
        self.left = Some(Instant::now());
    }

    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let given = self.given.take();
        if given.is_some() || self.left.is_none_or(|t| t.elapsed() > KEPT) {
            self.reset(window, cx);
        }
        if let Some(item) = given.and_then(|f| everything::Everything::new("", crate::core::registry::shared()).resolve(&f.to_string_lossy())) {
            self.ticked = vec![item.clone()];
            self.items = vec![item];
        }
        self.error = None;
        self.focus(window, cx);
        self.find(false, cx);
        self.look(cx);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.input, &self.pages] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        (self.filter, self.selected) = (Filter::All, 0);
        self.ticked.clear();
        self.watch.update(cx, |w, cx| {
            w.clear(cx);
            w.forget_edits(cx);
        });
    }

    fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    fn find(&mut self, typing: bool, cx: &mut Context<Self>) {
        let search = search(self.filter, &self.input.read(cx).value());
        self._find = Some(cx.spawn(async move |this, cx| {
            if typing {
                cx.background_executor().timer(SETTLE).await;
            }
            let found = cx.background_executor().spawn(async move { everything::list(&search, FOUND) }).await;
            let _ = this.update(cx, |this, cx| this.found(found, cx));
        }));
    }

    fn found(&mut self, found: Result<Vec<Item>, String>, cx: &mut Context<Self>) {
        self.looked = true;
        let found = match found {
            Ok(f) => f,
            Err(e) => {
                self.error = Some(crate::base::redact::text(&e));
                return cx.notify();
            }
        };
        let was = self.items.get(self.selected).map(|i| i.id.clone());
        let others = self.ticked.iter().filter(|t| !found.iter().any(|f| f.id == t.id)).cloned();
        self.items = others.chain(found.iter().cloned()).collect();
        self.selected = was.and_then(|id| self.items.iter().position(|i| i.id == id)).unwrap_or(0);
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
        self.look(cx);
        cx.notify();
    }

    fn path(item: &Item) -> PathBuf {
        item.data::<FileHit>().map_or_else(|| item.id.clone().into(), |h| h.path.clone())
    }

    /// The ticked files, else the selected one.
    fn targets(&self) -> Vec<PathBuf> {
        if self.ticked.is_empty() { self.items.get(self.selected).map(Self::path).into_iter().collect() } else { self.ticked.iter().map(Self::path).collect() }
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        self.selected = ix.min(self.items.len() - 1);
        self.error = None;
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
        self.look(cx);
        cx.notify();
    }

    fn tick(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(ix).cloned() else { return };
        match self.ticked.iter().position(|t| t.id == item.id) {
            Some(i) => {
                self.ticked.remove(i);
            }
            None => self.ticked.push(item),
        }
        self.select(ix, cx);
    }

    /// Shift+click: ticks all from the selected one to this.
    fn tick_to(&mut self, ix: usize, cx: &mut Context<Self>) {
        let from = self.selected;
        let range: Vec<usize> = if from <= ix { (from..=ix).collect() } else { (ix..=from).rev().collect() };
        for i in range {
            if let Some(item) = self.items.get(i).filter(|i| !self.ticked.iter().any(|t| t.id == i.id)) {
                self.ticked.push(item.clone());
            }
        }
        self.select(ix, cx);
    }

    /// Shows the selected file.
    fn look(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.items.get(self.selected).map(Self::path) else {
            self._look = None;
            return self.watch.update(cx, |w, cx| w.clear(cx));
        };
        if self.watch.read(cx).file() == Some(&path) {
            return;
        }
        let is = what(&path);
        let plays = matches!(is, Some(What::Media(Kind::Video | Kind::Sound)));
        let svg = cx.svg_renderer();
        self._look = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, |this, cx| this.watch.update(cx, |w, cx| w.show(path.clone(), None, plays, cx)));
            let picture = match preview::load(path.clone(), svg).await {
                Some(Content::Picture(p)) => Some(p),
                Some(Content::Media(p)) => p,
                _ => None,
            };
            let _ = this.update(cx, |this, cx| this.watch.update(cx, |w, cx| w.show(path.clone(), picture, plays, cx)));
            if is == Some(What::Pdf) {
                let file = path.clone();
                let count = cx.background_executor().spawn(async move { pdf::pages(&file) }).await;
                let _ = this.update(cx, |this, cx| {
                    this.count = Some((path, count));
                    cx.notify();
                });
            }
        }));
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.selected = 0;
        self.find(false, cx);
        cx.notify();
    }

    fn choice(&self, kind: Kind) -> &(Kind, Choice, Boxes) {
        self.choices.iter().find(|c| c.0 == kind).expect("each kind has one")
    }

    /// Sets what to make, and says so in the boxes.
    fn choose(&mut self, kind: Kind, to: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, choice, boxes)) = self.choices.iter_mut().find(|c| c.0 == kind) else { return };
        *choice = to;
        let side = |n: u32| if n > 0 { n.to_string() } else { String::new() };
        let (mb, rate) = match to.goal {
            Goal::Bytes(n) => (megabytes(n), String::new()),
            Goal::Rate(r) => (String::new(), r.to_string()),
            _ => Default::default(),
        };
        let (w, h) = if let Size::Exact(w, h) = to.size { (side(w), side(h)) } else { Default::default() };
        for (input, text) in [(&boxes.mb, mb), (&boxes.rate, rate), (&boxes.width, w), (&boxes.height, h)] {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        self.focus(window, cx);
        cx.notify();
    }

    /// A number was typed: it's the choice now, and the box it replaces empties.
    fn typed(&mut self, kind: Kind, what: Typed, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, choice, boxes)) = self.choices.iter_mut().find(|c| c.0 == kind) else { return };
        let other = match what {
            Typed::Mb => {
                choice.goal = number(&boxes.mb, cx).map_or(Goal::Medium, |v| Goal::Bytes((v * 1e6) as u64));
                Some(&boxes.rate)
            }
            Typed::Rate => {
                choice.goal = number(&boxes.rate, cx).map_or(Goal::Medium, |v| Goal::Rate(v as u32));
                Some(&boxes.mb)
            }
            Typed::Size => {
                let [w, h] = [&boxes.width, &boxes.height].map(|b| number(b, cx).map_or(0, |v| v.min(16384.) as u32));
                choice.size = if w + h > 0 { Size::Exact(w, h) } else { Size::Same };
                None
            }
        };
        if let Some(other) = other {
            other.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    fn typing_a_number(&self, window: &Window, cx: &App) -> bool {
        let boxes = self.choices.iter().flat_map(|(_, _, b)| [&b.mb, &b.rate, &b.width, &b.height]);
        boxes.chain([&self.pages]).any(|i| i.read(cx).focus_handle(cx).is_focused(window))
    }

    pub(crate) fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ks.modifiers;
        let number = self.typing_a_number(window, cx);
        match ks.key.as_str() {
            "enter" if !m.modified() => self.go(cx),
            "escape" if number => self.focus(window, cx),
            _ if number => return,
            "space" if m.control => self.tick(self.selected, cx),
            "down" => self.select(self.selected + 1, cx),
            "up" => self.select(self.selected.saturating_sub(1), cx),
            "pagedown" => self.select(self.selected + PAGE, cx),
            "pageup" => self.select(self.selected.saturating_sub(PAGE), cx),
            "tab" => {
                let at = FILTERS.iter().position(|f| f.0 == self.filter).unwrap_or(0);
                self.set_filter(FILTERS[(at + 1) % FILTERS.len()].0, cx);
            }
            // The first Esc clears, the next ones untick and close.
            "escape" if !self.input.read(cx).value().is_empty() => {
                self.input.update(cx, |s, cx| s.set_value("", window, cx));
                self.find(false, cx);
            }
            "escape" if !self.ticked.is_empty() => {
                self.ticked.clear();
                cx.notify();
            }
            "escape" => super::hide(),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// What Convert would ask for.
    fn request(&self, cx: &App) -> Result<Request, String> {
        let files = self.targets();
        let kind = together(files.iter().filter_map(|f| what(f))).ok_or(if files.is_empty() { "Nothing to convert" } else { "These can't be converted together" })?;
        let What::Media(kind) = kind else {
            if files.len() > 1 {
                return Ok(Request::Combine(files));
            }
            let text = self.pages.read(cx).value().trim().to_string();
            let count = self.count.as_ref().filter(|c| c.0 == files[0]).and_then(|c| c.1.as_ref().ok());
            if let Some(&n) = count.filter(|&&n| !text.is_empty() && pdf::ranges(&text, n).is_none()) {
                return Err(format!("Pages as 1-3, 5; it has {n}"));
            }
            return Ok(Request::Separate(files[0].clone(), (!text.is_empty()).then_some(text)));
        };
        let (_, c, _) = self.choice(kind);
        let watch = self.watch.read(cx);
        let jobs = files.into_iter().map(|file| {
            let edit = watch.edit_of(&file);
            let seen = c.format.makes() != Kind::Sound;
            Job { format: c.format, goal: c.goal, size: if seen { c.size } else { Size::Same }, crop: edit.crop().filter(|_| seen), trim: edit.trim, file }
        });
        Ok(Request::Files(jobs.collect()))
    }

    fn go(&mut self, cx: &mut Context<Self>) {
        match self.request(cx).and_then(|r| ask_tray(&r)) {
            Ok(()) => {
                self.left = None; // starts over next time
                super::hide();
            }
            Err(e) => {
                self.error = Some(crate::base::redact::text(&e));
                cx.notify();
            }
        }
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.items.get(ix) else { return div().into_any_element() };
        let (primary, on_primary, border) = (cx.theme().primary, cx.theme().primary_foreground, cx.theme().border);
        let place = self.ticked.iter().position(|t| t.id == item.id);
        let tick = div()
            .id(("tick", ix))
            .size(px(18.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .text_xs()
            .map(|d| match place {
                Some(n) => d.bg(primary).border_color(primary).text_color(on_primary).child((n + 1).to_string()),
                None => d.border_color(border).hover(|s| s.border_color(primary)),
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.tick(ix, cx);
                this.focus(window, cx);
                cx.stop_propagation();
            }));
        let row = chrome::row(ix == self.selected, cx)
            .id(ix)
            .child(tick)
            .child(self.views.get(item.kind).row(&item.clone().into(), cx))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                match ev.modifiers() {
                    m if m.control => this.tick(ix, cx),
                    m if m.shift => this.tick_to(ix, cx),
                    _ => this.select(ix, cx),
                }
                this.focus(window, cx);
            }));
        // As wide as the list: a long name is cut, it doesn't widen the row.
        div().w_full().child(row).into_any_element()
    }

    fn media_controls(&self, kind: Kind, cx: &mut Context<Self>) -> Vec<Div> {
        let (_, now, boxes) = self.choice(kind);
        let now = *now;
        let set = |id: &'static str, name: &'static str, to: Choice, cx: &mut Context<Self>| {
            chip((id, name), name, to == now, cx).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.choose(kind, to, window, cx))).into_any_element()
        };
        let mut rows = vec![line("Preset", presets(kind).iter().map(|(name, to)| set("preset", name, *to, cx)))];
        rows.push(line("Format", Format::of(kind).iter().map(|&f| set("format", label(f), Choice { format: f, ..now }, cx))));
        if now.format.lossy() {
            let goals = [("High", Goal::High), ("Medium", Goal::Medium), ("Small", Goal::Small)];
            let mut all: Vec<AnyElement> = goals.map(|(name, goal)| set("goal", name, Choice { goal, ..now }, cx)).into();
            all.push(field(&boxes.mb, "MB", matches!(now.goal, Goal::Bytes(_)), cx));
            if kind != Kind::Image {
                all.push(field(&boxes.rate, "kbit/s", matches!(now.goal, Goal::Rate(_)), cx));
            }
            rows.push(line("Quality", all));
        }
        if now.format.makes() == Kind::Sound {
            return rows;
        }
        let sizes = [("Original", Size::Same), ("2160", Size::Short(2160)), ("1440", Size::Short(1440)), ("1080", Size::Short(1080)), ("720", Size::Short(720)), ("480", Size::Short(480))];
        let exact = matches!(now.size, Size::Exact(..));
        rows.push(line("Size", sizes.map(|(name, size)| set("size", name, Choice { size, ..now }, cx)).into_iter().chain([field(&boxes.width, "×", exact, cx), field(&boxes.height, "px", exact, cx)])));
        let form = self.watch.read(cx).edit().form;
        let forms = [("Off", Form::Whole), ("Free", Form::Free), ("1:1", Form::Ratio(1, 1)), ("16:9", Form::Ratio(16, 9)), ("9:16", Form::Ratio(9, 16)), ("4:3", Form::Ratio(4, 3)), ("4:5", Form::Ratio(4, 5))];
        rows.push(line("Crop", forms.map(|(name, to)| {
            chip(("crop", name), name, to == form, cx).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.watch.update(cx, |w, cx| w.set_form(to, cx));
                this.focus(window, cx);
                cx.notify();
            })).into_any_element()
        })));
        rows
    }

    fn panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = self.targets();
        let first = files.first()?;
        let kind = together(files.iter().filter_map(|f| what(f)));
        let muted = cx.theme().muted_foreground;
        let say = |text: String| div().text_xs().text_color(muted).child(text);
        let (rows, does) = match kind {
            None => (vec![say("Videos, images, sounds and PDFs can't be converted together. Untick some.".into())], None),
            Some(What::Pdf) if files.len() > 1 => (vec![say("One PDF, in the order they're ticked.".into())], Some(format!("Combine {} PDFs", files.len()))),
            Some(What::Pdf) => {
                let pages = match self.count.as_ref().filter(|c| c.0 == *first) {
                    Some((_, Ok(n))) => format!("{n} page{}. Tick more PDFs to combine them.", if *n == 1 { "" } else { "s" }),
                    Some((_, Err(e))) => crate::base::redact::text(e),
                    None => String::new(),
                };
                let each = "Empty: each page on its own.";
                (vec![say(pages), line("Pages", [div().w(px(140.)).child(Input::new(&self.pages).xsmall()).into_any_element()]).child(say(each.into()))], Some("Separate".into()))
            }
            Some(What::Media(kind)) => {
                let what = match files.len() {
                    1 => "Convert".into(),
                    n => format!("Convert {n} files"),
                };
                (self.media_controls(kind, cx), Some(what))
            }
        };
        let info = self.watch.read(cx).info().map(|i| i.line()).unwrap_or_default();
        let button = does.map(|what| Button::new("convert").primary().small().label(what).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.go(cx))));
        let panel = v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(div().h(px(EDIT_AREA.1 + 32.)).flex_shrink_0().child(self.watch.clone()))
            .child(v_flex().id("controls").flex_1().min_h_0().gap_2().overflow_y_scroll().children(rows))
            .child(h_flex().flex_shrink_0().gap_2().items_center().child(say(info).flex_1().min_w_0().truncate()).children(button));
        Some(panel.into_any_element())
    }
}

/// A row of choices under a name.
fn line(name: &'static str, choices: impl IntoIterator<Item = AnyElement>) -> Div {
    let label = div().w(px(50.)).py_0p5().flex_shrink_0().opacity(0.7).child(name);
    h_flex().items_start().gap_1().text_xs().child(label).child(h_flex().flex_1().min_w_0().flex_wrap().gap_1().items_center().children(choices))
}

fn chip(id: (&'static str, &'static str), name: &'static str, on: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    div()
        .id(SharedString::from(format!("{}-{}", id.0, id.1)))
        .px_2()
        .py_0p5()
        .rounded(px(6.))
        .text_xs()
        .when(on, |d| d.bg(theme.primary).text_color(theme.primary_foreground))
        .when(!on, |d| d.bg(theme.muted).hover(|s| s.bg(theme.accent)))
        .child(name)
}

/// A small box for a number, and its unit.
fn field(input: &Entity<InputState>, unit: &'static str, on: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    h_flex().gap_1().items_center().child(div().w(px(42.)).rounded(px(6.)).when(on, |d| d.bg(theme.primary.opacity(0.18))).child(Input::new(input).xsmall())).child(div().text_color(theme.muted_foreground).child(unit)).into_any_element()
}

impl Render for Convert {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let list = uniform_list("files", self.items.len(), move |range, _, cx| {
            let rows = this.update(cx, |this, cx| range.map(|ix| this.row(ix, cx)).collect());
            rows.unwrap_or_default()
        })
        .track_scroll(&self.scroll)
        .size_full();
        let list = match (self.items.is_empty(), self.looked) {
            (true, looked) => chrome::message("refresh-cw", if looked { "No files" } else { "Finding files" }, cx).into_any_element(),
            _ => div().size_full().py(px(LIST_PAD)).child(list).into_any_element(),
        };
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
                    this.focus(window, cx);
                }))
        });
        let panel = self.panel(cx);
        let hint = |keys: &'static str, what: &'static str| h_flex().gap_1().child(div().text_color(cx.theme().foreground).child(keys)).child(what);
        let hints = vec![hint("Enter", "Convert"), hint("Ctrl+Space", "Tick"), hint("Tab", "Next type")];
        chrome::frame(cx)
            .child(chrome::header("refresh-cw", &self.input, vec![], cx))
            .child(chrome::line(cx))
            .child(h_flex().flex_shrink_0().gap_1().px_3().py_2().children(filters))
            .child(chrome::line(cx))
            .child(chrome::body(list, panel, cx))
            .child(chrome::line(cx))
            .child(chrome::footer(self.error.as_deref(), hints, cx))
    }
}

#[cfg(test)]
pub mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{megabytes, search, together, what, Filter, Kind, What};
    use std::path::Path;

    /// How long the lists take. Run: cargo test lists_in_time -- --ignored --nocapture
    #[test]
    #[ignore = "asks Everything"]
    fn lists_in_time() {
        use crate::spotlight::sources::everything::list;
        let time = |s: &str| {
            let t = std::time::Instant::now();
            let n = list(s, 200).map(|l| l.len());
            println!("{:>5} ms {n:?} {}", t.elapsed().as_millis(), &s[s.find('!').unwrap_or(0)..]);
        };
        for (f, _) in super::FILTERS {
            time(&search(f, ""));
        }
        time(&search(Filter::All, "a"));
        time(&search(Filter::All, "clip"));
        let all = search(Filter::All, "");
        let ext = &all[..all.find(" !").unwrap()];
        time(ext);
        time(&format!("{ext} !\"\\AppData\\\""));
        time(&format!("{ext} !path:AppData"));
        time(&format!("dm:last90days {all}"));
        time(&format!("dm:last90days {ext}"));
    }

    /// Pictures of the mode in a window off the screen, that never gets the
    /// focus. SHOTS is where to; FILES the files to show, split by `|`.
    /// Run: cargo test draws_converting -- --ignored
    #[test]
    #[ignore = "opens a window"]
    fn draws_converting() {
        use super::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let dir = PathBuf::from(std::env::var("SHOTS").unwrap());
        let files: Vec<PathBuf> = std::env::var("FILES").unwrap().split('|').map(PathBuf::from).collect();
        application().with_assets(crate::icons::Assets).run(move |cx| {
            init(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(-3000.), px(100.)), size: size(px(chrome::WIDTH), px(HEIGHT)) })),
                titlebar: Some(TitlebarOptions { title: Some("Drawer shots".into()), appears_transparent: true, traffic_light_position: None }),
                kind: WindowKind::PopUp,
                focus: false,
                show: false,
                ..Default::default()
            };
            let made = std::rc::Rc::new(std::cell::RefCell::new(None));
            let put = made.clone();
            open_window(options, cx, move |window, cx| {
                let c = cx.new(|cx| Convert::new(window, cx));
                *put.borrow_mut() = Some((c.clone(), window.window_handle()));
                c
            })
            .detach_and_log_err(cx);
            cx.spawn(async move |cx| {
                let ex = cx.background_executor().clone();
                let wait = |ms| ex.timer(Duration::from_millis(ms));
                wait(500).await;
                let (c, handle) = made.borrow().clone().unwrap();
                let h = crate::spotlight::find_titled("Drawer shots");
                let k = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(h) } as f32 / 96.;
                let size = ((chrome::WIDTH * k) as i32, (HEIGHT * k) as i32);
                unsafe { SetWindowPos(h, std::ptr::null_mut(), -3000, 100, size.0, size.1, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOZORDER) };
                for (n, f) in files.iter().enumerate() {
                    let f = f.clone();
                    let _ = handle.update(cx, |_, window, cx| c.update(cx, |c, cx| {
                        c.give(f);
                        c.opened(window, cx);
                    }));
                    wait(2500).await;
                    shot(h, size, &dir.join(format!("{n}.png")));
                    let _ = handle.update(cx, |_, _, cx| c.update(cx, |c, cx| {
                        c.watch.update(cx, |w, cx| w.set_form(Form::Ratio(1, 1), cx));
                        c.tick(1, cx);
                    }));
                    wait(1500).await;
                    let _ = handle.update(cx, |_, _, cx| c.update(cx, |c, cx| c.select(0, cx)));
                    wait(1500).await;
                    shot(h, size, &dir.join(format!("{n}-crop.png")));
                    if cx.update(|cx| c.read(cx).watch.read(cx).info().is_none_or(|i| i.audio.is_some())) {
                        continue; // not a picture, but nothing to hear either
                    }
                    let watch = cx.update(|cx| c.read(cx).watch.clone());
                    cx.update(|cx| watch.update(cx, |w, cx| w.try_out(cx)));
                    wait(1000).await;
                    shot(h, size, &dir.join(format!("{n}-trim.png")));
                    cx.update(|cx| watch.update(cx, |w, cx| w.toggle(cx)));
                    wait(500).await;
                    shot(h, size, &dir.join(format!("{n}-plays.png")));
                    wait(1500).await;
                    // It stopped at the end of the kept part.
                    assert_eq!(watch.update(cx, |w, _| w.state()), (false, 4.));
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }

    pub fn shot(h: windows_sys::Win32::Foundation::HWND, (w, height): (i32, i32), to: &Path) {
        use windows_sys::Win32::Graphics::Gdi::*;
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -height, biPlanes: 1, biBitCount: 32, ..std::mem::zeroed() };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            SelectObject(dc, bitmap);
            windows_sys::Win32::Storage::Xps::PrintWindow(h, dc, 2); // with what the GPU drew
            let px: Vec<u8> = std::slice::from_raw_parts(bits as *const u8, (w * height * 4) as usize).chunks(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            let mut e = png::Encoder::new(std::fs::File::create(to).unwrap(), w as u32, height as u32);
            e.set_color(png::ColorType::Rgb);
            e.write_header().unwrap().write_image_data(&px).unwrap();
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
        }
    }

    #[test]
    fn what_goes_together() {
        let all = |names: &[&str]| together(names.iter().filter_map(|n| what(Path::new(n))));
        assert_eq!(all(&["a.MOV", "b.gif"]), Some(What::Media(Kind::Video)));
        assert_eq!(all(&["a.mov", "b.wav", "c.mp4"]), Some(What::Media(Kind::Sound)));
        assert_eq!(all(&["a.pdf", "b.pdf"]), Some(What::Pdf));
        assert_eq!(all(&["a.pdf", "b.png"]), None);
        assert_eq!(all(&["a.mov", "b.png", "c.mov"]), None);
        assert_eq!(all(&["a.txt"]), None);
    }

    #[test]
    fn searches_for_files_of_a_kind() {
        assert!(search(Filter::Pdfs, "").starts_with("ext:pdf !"));
        assert!(search(Filter::Images, " cat | dog ").ends_with(" <cat | dog>"));
        assert_eq!((megabytes(10_000_000), megabytes(2_500_000)), ("10".into(), "2.5".into()));
    }
}
