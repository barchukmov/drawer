//! The search window's Convert mode: recent videos, images, sounds and PDFs,
//! and beside them what to make of the ticked ones. Videos, images and sounds
//! become other formats or sizes, cropped and trimmed; PDFs are combined and
//! separated. The tray does the work (`crate::converting`).
//!
//! It's opened by a command on files ([`Convert::give`]), or with none. Which
//! there are to choose from is found by the same session as the search bar's
//! (`search::session`), only that it lists files with nothing typed, too.

use super::chrome::{self, LIST_PAD, PAGE};
use super::preview::{self, Content};
use super::watch::{Form, Watch, EDIT_AREA};
use crate::base::notices::Problem;
use crate::base::redact;
use crate::core::commands::After;
use crate::core::content::size_text;
use crate::core::cursor::{Cursor, Policy};
use crate::convert::{Format, Goal, Job, Kind, Size};
use crate::converting::{ask_tray, Request};
use crate::search::item::{Icon, Item, Kinds};
use crate::search::rank::Ranked;
use crate::search::registry::Sources;
use crate::search::session::{Eligible, Session, Show, Step};
use crate::ui::searching::{bottom, Bottom, Searcher};
use crate::{media, pdf};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const HEIGHT: f32 = 670.;
/// How many files are listed.
const FOUND: usize = 200;
/// Opened again within this, it goes on with what was ticked and chosen.
const KEPT: Duration = Duration::from_secs(600);
/// Moving through the list goes on: wait for the last.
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

/// The files to list.
fn kinds(filter: Filter) -> Kinds {
    let videos = || media::VIDEOS.iter().chain(&["gif"]);
    match filter {
        Filter::All => Kinds::new(videos().chain(IMAGES).chain(media::SOUNDS).chain(&["pdf"]).copied()),
        Filter::Videos => Kinds::new(videos().copied()),
        Filter::Images => Kinds::new(IMAGES.iter().copied()),
        Filter::Sound => Kinds::new(media::SOUNDS.iter().copied()),
        Filter::Pdfs => Kinds::new(["pdf"]),
    }
}

/// A file in the list: where it is, and its row, made once.
#[derive(Clone)]
struct File {
    path: PathBuf,
    row: Ranked,
}

impl File {
    /// One that a search found. None if its source doesn't say where it is.
    fn found(row: Ranked, sources: &Sources) -> Option<File> {
        Some(File { path: sources.preview(&row)?.path, row })
    }

    /// One that was handed over, by its name alone: the disk may be slow.
    fn named(path: PathBuf) -> File {
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let folder = path.parent().map(|d| d.display().to_string()).unwrap_or_default();
        // No source found it, and none is asked about it.
        let mut item = Item::new("", path.display().to_string(), title, folder, 0, Arc::new(()));
        item.icon = Some(Icon::Sign("file".into()));
        File { path, row: item.into() }
    }

    /// The same with what the disk says of it. None if it's no file, or gone. For
    /// a worker thread.
    fn read(path: PathBuf) -> Option<File> {
        let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file())?;
        let mut file = File::named(path);
        file.row.item.icon = Some(Icon::File { path: file.path.clone(), is_dir: false, modified: meta.modified().ok() });
        file.row.item.detail = size_text(meta.len());
        Some(file)
    }
}

/// The list, and what's chosen of it.
struct Files {
    /// The ticked ones that aren't among the found, then the found.
    all: Vec<File>,
    /// In the order they were ticked, which is a combined PDF's.
    ticked: Vec<File>,
    cursor: Cursor<PathBuf>,
    /// Counts the changes of which files are listed, and in which order.
    order: u64,
    /// Whether a range can begin at the selected file: the user chose it, or it
    /// was the first to begin with, and the order hasn't changed since.
    anchored: bool,
    /// A supplied batch had no usable files. Browsing alone can't replace it.
    rejected: bool,
}

/// What a click on a file is for.
#[derive(Clone, Copy)]
enum Click {
    Select,
    Tick,
    /// Ticks all from the selected one, if the order is still this one.
    Range(u64),
}

impl Files {
    fn new() -> Files {
        Files { all: Vec::new(), ticked: Vec::new(), cursor: Cursor::new(Policy::Stay), order: 0, anchored: false, rejected: false }
    }

    /// Lists nothing, and forgets what it was found for: an Enter then waits for
    /// what's found next.
    fn clear(&mut self, session: &mut Session<()>) {
        // An empty search clears the displayed question and advances the session
        // id, so a late answer or repair can't belong to the next browse.
        session.search(String::new());
        self.ticked.clear();
        self.show(Vec::new());
        self.rejected = false;
    }

    /// Puts these in place of the ones found before. The selection stays on its
    /// file, if that's still there.
    fn show(&mut self, found: Vec<File>) {
        let others = self.ticked.iter().filter(|t| !found.iter().any(|f| f.path == t.path)).cloned();
        self.all = others.chain(found.iter().cloned()).collect();
        if self.cursor.rows().iter().ne(self.all.iter().map(|f| &f.path)) {
            self.order = self.order.wrapping_add(1);
            self.anchored = self.cursor.rows().is_empty();
        }
        let was = self.cursor.selected().cloned();
        self.cursor.reset(self.all.iter().map(|f| f.path.clone()), was.as_ref());
    }

    /// As [`show`](Files::show). An Enter that waited for the answer to another
    /// question (`fresh`) is for its first file. For the same one it's for the file
    /// that was selected as it was pressed.
    fn results(&mut self, found: Vec<File>, fresh: bool, queued_enter: bool) {
        self.show(found);
        if fresh && queued_enter {
            self.start_over();
        }
    }

    /// Starts over with only these, ticked.
    fn give(&mut self, files: impl IntoIterator<Item = PathBuf>) {
        let mut seen = HashSet::new();
        self.ticked = files.into_iter().filter(|f| seen.insert(f.clone())).map(File::named).collect();
        self.rejected = self.ticked.is_empty();
        self.cursor.reset([], None);
        self.show(Vec::new());
    }

    /// More is known of a file, wherever it's shown.
    fn know(&mut self, file: File) {
        for old in self.all.iter_mut().chain(&mut self.ticked).filter(|f| f.path == file.path) {
            *old = file.clone();
        }
    }

    fn selected(&self) -> Option<&PathBuf> {
        self.cursor.selected()
    }

    /// The file to show beside the list.
    fn preview(&self) -> Option<&PathBuf> {
        self.selected().filter(|_| !self.rejected)
    }

    /// To the first, which isn't the user's choice.
    fn start_over(&mut self) {
        self.cursor.first();
        self.cursor.follow();
    }

    /// The user goes to a file. False if there's none, and nothing changed.
    fn choose(&mut self, to: impl FnOnce(&mut Files) -> bool) -> bool {
        if !to(self) {
            return false;
        }
        self.anchored = true;
        self.rejected = false;
        true
    }

    /// By its path: other files may be listed by now than when it was drawn. One
    /// that's gone can't be clicked.
    fn click(&mut self, path: &Path, click: Click) -> bool {
        let Some(ix) = self.all.iter().position(|f| f.path == path) else { return false };
        match click {
            Click::Select => {}
            Click::Tick => self.tick(ix),
            Click::Range(order) if order == self.order && self.anchored => self.tick_to(ix),
            Click::Range(_) => {
                // The intervening rows may be different. Only this file is known.
                if self.place(path).is_none() {
                    self.tick(ix);
                }
            }
        }
        self.cursor.select(&self.all[ix].path)
    }

    fn place(&self, file: &Path) -> Option<usize> {
        self.ticked.iter().position(|t| t.path == file)
    }

    fn tick(&mut self, ix: usize) {
        let Some(file) = self.all.get(ix) else { return };
        match self.place(&file.path) {
            Some(at) => drop(self.ticked.remove(at)),
            None => self.ticked.push(file.clone()),
        }
    }

    /// Ticks all from the selected one to this.
    fn tick_to(&mut self, ix: usize) {
        let from = self.cursor.index().unwrap_or(ix);
        let range: Vec<usize> = if from <= ix { (from..=ix).collect() } else { (ix..=from).rev().collect() };
        for file in range.into_iter().filter_map(|i| self.all.get(i)) {
            if !self.ticked.iter().any(|t| t.path == file.path) {
                self.ticked.push(file.clone());
            }
        }
    }

    /// The ticked files, else the selected one.
    fn targets(&self) -> Vec<PathBuf> {
        if self.rejected {
            return Vec::new();
        }
        if self.ticked.is_empty() { self.selected().cloned().into_iter().collect() } else { self.ticked.iter().map(|f| f.path.clone()).collect() }
    }

    /// Whether the user means what's chosen now, also while other files are
    /// looked for.
    fn is_chosen(&self) -> bool {
        !self.ticked.is_empty() || self.cursor.moved()
    }
}

/// How far the tray is with being asked for what was chosen.
#[derive(Default)]
struct Submission {
    /// Of the last one.
    id: u64,
    state: Sent,
}

#[derive(Default, PartialEq)]
enum Sent {
    #[default]
    Not,
    /// Asked, no answer yet.
    Sending,
    /// It took them.
    Taken,
}

impl Submission {
    fn is_ready(&self) -> bool {
        self.state == Sent::Not
    }

    /// The window opens. Whether it starts over, rather than going on with what
    /// was chosen: not with files that the tray has, or may have by now.
    fn reopen(&mut self, left: Option<Instant>, given: bool) -> bool {
        let before = std::mem::take(&mut self.state);
        given || before != Sent::Not || left.is_none_or(|t| t.elapsed() > KEPT)
    }

    /// None while there's one already.
    fn start(&mut self) -> Option<u64> {
        if !self.is_ready() {
            return None;
        }
        self.id += 1;
        self.state = Sent::Sending;
        Some(self.id)
    }

    /// The tray answered. Whether that still matters: not once the window opened
    /// again. It does after it closed, for how it opens next.
    fn finish(&mut self, id: u64, taken: bool) -> bool {
        if self.state != Sent::Sending || self.id != id {
            return false;
        }
        self.state = if taken { Sent::Taken } else { Sent::Not };
        true
    }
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
    /// What's looked for, and an Enter pressed before it was there.
    session: Session<()>,
    files: Files,
    filter: Filter,
    scroll: UniformListScrollHandle,
    watch: Entity<Watch>,
    /// For video, image and sound, each with its own boxes.
    choices: [(Kind, Choice, Boxes); 3],
    /// Which pages to separate: "1-3, 5". Empty: each.
    pages: Entity<InputState>,
    count: Option<(PathBuf, Result<usize, String>)>,
    /// The files to begin with.
    given: Option<Vec<PathBuf>>,
    left: Option<Instant>,
    submission: Submission,
    /// Why the tray didn't take the files, if the window had closed by then.
    refused: Option<String>,
    error: Option<String>,
    _find: Option<Task<()>>,
    /// Reads what there's to know of the files it was given.
    _read: Option<Task<()>>,
    /// The file that's shown or about to be, and what loads it.
    looking: Option<(PathBuf, Task<()>)>,
    _subs: Vec<Subscription>,
}

impl Convert {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let small = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let input = small("Convert videos, images, sound and PDFs", window, cx);
        let pages = small("1-3, 5", window, cx);
        let mut subs = vec![
            cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::Change = ev {
                    this.find(true, window, cx);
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
            session: Session::new(FOUND, Eligible::All),
            files: Files::new(),
            filter: Filter::All,
            scroll: UniformListScrollHandle::new(),
            watch: cx.new(|_| Watch::new(true)),
            choices,
            pages,
            count: None,
            given: None,
            left: None,
            submission: Submission::default(),
            refused: None,
            error: None,
            _find: None,
            _read: None,
            looking: None,
            _subs: subs,
        }
    }

    /// Opens with these files ticked, in this order, the next time it does.
    pub(crate) fn give(&mut self, files: Vec<PathBuf>) {
        self.given = Some(files);
    }

    pub(crate) fn closed(&mut self, cx: &mut Context<Self>) {
        self.session.close();
        (self._find, self.looking) = (None, None);
        self.watch.update(cx, |w, cx| w.pause(cx));
        self.left = Some(Instant::now());
    }

    pub(crate) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let given = self.given.take();
        self.error = self.refused.take();
        if self.submission.reopen(self.left, given.is_some()) {
            self.reset(window, cx);
            self.error = None; // it was about other files
        }
        if let Some(files) = given {
            self.begin(files, cx);
        }
        if self.files.rejected {
            self.error = Some("No supported files. Select a video, image, sound or PDF to convert.".into());
        }
        self.focus(window, cx);
        self.find(false, window, cx);
        self.look(cx);
    }

    /// Ticks the files it was given, and reads their sizes and dates meanwhile.
    fn begin(&mut self, given: Vec<PathBuf>, cx: &mut Context<Self>) {
        let (files, others): (Vec<_>, Vec<_>) = given.into_iter().partition(|f| takes(f));
        if !others.is_empty() {
            self.error = Some("Only videos, images, sounds and PDFs can be converted".into());
        }
        self.files.give(files.clone());
        if self.files.rejected {
            return;
        }
        let read = cx.background_executor().spawn(async move { files.into_iter().map(|f| File::read(f.clone()).ok_or(f)).collect::<Vec<_>>() });
        self._read = Some(cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                for file in read {
                    match file {
                        Ok(file) => this.files.know(file),
                        // It stays ticked: Enter mustn't be for another file.
                        Err(gone) => this.error = Some(redact::text(&format!("{} can't be read", gone.display()))),
                    }
                }
                cx.notify();
            });
        }));
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.input, &self.pages] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.filter = Filter::All;
        (self._find, self._read, self.looking) = (None, None, None);
        self.count = None;
        self.files.clear(&mut self.session);
        self.watch.update(cx, |w, cx| {
            w.clear(cx);
            w.forget_edits(cx);
        });
    }

    fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    /// `typing`: more letters may come.
    fn find(&mut self, typing: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        self._find = Some(self.browse(text, kinds(self.filter), typing, window, cx));
        if self.session.is_stale() {
            self.files.cursor.follow();
        }
        cx.notify();
    }

    fn show(&mut self, Show { rows, fresh, .. }: Show, queued_enter: bool, cx: &mut Context<Self>) {
        let sources = self.session.sources();
        let found: Vec<File> = rows.into_iter().filter_map(|row| File::found(row, sources)).collect();
        // Those there already are as good, if this time they couldn't be asked for.
        if fresh || !found.is_empty() || self.session.says().is_empty() {
            self.files.results(found, fresh, queued_enter);
            self.reveal();
            self.look(cx);
        }
        cx.notify();
    }

    fn reveal(&self) {
        if let Some(ix) = self.files.cursor.index() {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    /// Moves the selection, if there is any.
    fn go_to(&mut self, to: impl FnOnce(&mut Files) -> bool, cx: &mut Context<Self>) {
        if !self.files.choose(to) {
            return;
        }
        self.session.chose();
        self.error = None;
        self.reveal();
        self.look(cx);
        cx.notify();
    }

    fn click(&mut self, path: &Path, click: Click, cx: &mut Context<Self>) {
        self.go_to(|f| f.click(path, click), cx);
    }

    /// Shows the selected file.
    fn look(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.files.preview().cloned() else {
            self.looking = None;
            return self.watch.update(cx, |w, cx| w.clear(cx));
        };
        // By what's about to show, not by what shows: that one may be back at A
        // while B is still to come.
        if self.looking.as_ref().is_some_and(|(pending, _)| pending == &path) {
            return;
        }
        self.looking = None;
        if self.watch.read(cx).file() != Some(&path) {
            // At once: a crop or a trim would be for the file before.
            self.watch.update(cx, |w, cx| w.clear(cx));
        }
        let is = what(&path);
        let plays = matches!(is, Some(What::Media(Kind::Video | Kind::Sound)));
        let svg = cx.svg_renderer();
        self.looking = Some((path.clone(), cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let show = |this: &mut Self, picture, cx: &mut Context<Self>| {
                if this.files.preview() != Some(&path) {
                    return false;
                }
                this.watch.update(cx, |w, cx| w.show(path.clone(), picture, plays, cx));
                cx.notify();
                true
            };
            if !this.update(cx, |this, cx| show(this, None, cx)).unwrap_or(false) {
                return;
            }
            let picture = match preview::load(path.clone(), svg).await {
                Some(Content::Picture(p)) => Some(p),
                Some(Content::Media(p)) => p,
                _ => None,
            };
            if !this.update(cx, |this, cx| show(this, picture, cx)).unwrap_or(false) {
                return;
            }
            if is == Some(What::Pdf) {
                let file = path.clone();
                let count = cx.background_executor().spawn(async move { pdf::pages(&file) }).await;
                let _ = this.update(cx, |this, cx| {
                    if this.files.preview() == Some(&path) {
                        this.count = Some((path, count));
                        cx.notify();
                    }
                });
            }
        })));
    }

    fn set_filter(&mut self, filter: Filter, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = filter;
        self.files.start_over();
        self.look(cx);
        self.find(false, window, cx);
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
            "enter" if !m.modified() => self.enter(number, window, cx),
            "escape" if number => self.focus(window, cx),
            _ if number => return,
            "space" if m.control => {
                if let Some(path) = self.files.selected().cloned() {
                    self.click(&path, Click::Tick, cx);
                }
            }
            "down" => self.go_to(|f| f.cursor.move_by(1), cx),
            "up" => self.go_to(|f| f.cursor.move_by(-1), cx),
            "pagedown" => self.go_to(|f| f.cursor.page(1, PAGE), cx),
            "pageup" => self.go_to(|f| f.cursor.page(-1, PAGE), cx),
            "tab" => {
                let at = FILTERS.iter().position(|f| f.0 == self.filter).unwrap_or(0);
                self.set_filter(FILTERS[(at + 1) % FILTERS.len()].0, window, cx);
            }
            // The first Esc clears, the next ones untick and close.
            "escape" if !self.input.read(cx).value().is_empty() => {
                self.input.update(cx, |s, cx| s.set_value("", window, cx));
                self.find(false, window, cx);
            }
            "escape" if !self.files.ticked.is_empty() => {
                self.files.ticked.clear();
                cx.notify();
            }
            "escape" => super::hide(),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// What Convert would ask for.
    fn request(&self, cx: &App) -> Result<Request, String> {
        let files = self.files.targets();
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

    /// Enter, which may come before the files that were typed for: then it waits,
    /// unless the user chose what's there. `number`: that's typed for what shows.
    fn enter(&mut self, number: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.files.rejected || !self.submission.is_ready() {
            return;
        }
        // The session knows nothing of the ticked files, so it can't be asked.
        if (number || self.files.is_chosen()) && !self.files.targets().is_empty() {
            self.session.chose();
            return self.go(cx);
        }
        let step = self.session.enter((), false);
        self.step(step, window, cx);
    }

    fn go(&mut self, cx: &mut Context<Self>) {
        if self.files.rejected || !self.submission.is_ready() {
            return;
        }
        self.session.chose();
        let request = match self.request(cx) {
            Ok(request) => request,
            Err(e) => {
                self.error = Some(redact::text(&e));
                cx.notify();
                return;
            }
        };
        let Some(id) = self.submission.start() else { return };
        let opening = super::shell::session();
        // The tray may take a while to answer.
        let sent = cx.background_executor().spawn(async move { ask_tray(&request) });
        cx.spawn(async move |this, cx| {
            let sent = sent.await;
            let _ = this.update(cx, |this, cx| {
                if !this.submission.finish(id, sent.is_ok()) {
                    return;
                }
                match sent.map_err(|e| redact::text(&e)) {
                    Ok(()) if opening.is_current() => super::hide(),
                    Ok(()) => {}
                    Err(e) if opening.is_current() => this.error = Some(e),
                    Err(e) => this.refused = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = self.files.all.get(ix) else { return div().into_any_element() };
        let (primary, on_primary, border) = (cx.theme().primary, cx.theme().primary_foreground, cx.theme().border);
        let place = self.files.place(&file.path);
        let path = file.path.clone();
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
                this.click(&path, Click::Tick, cx);
                this.focus(window, cx);
                cx.stop_propagation();
            }));
        let path = file.path.clone();
        let order = self.files.order;
        let row = chrome::row(self.files.cursor.index() == Some(ix), cx)
            // By its path: a press on one file and a release on another isn't a click.
            .id(ElementId::Path(file.path.as_path().into()))
            .child(tick)
            .child(super::views::row(&file.row, cx))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                let click = match ev.modifiers() {
                    m if m.control => Click::Tick,
                    m if m.shift => Click::Range(order),
                    _ => Click::Select,
                };
                this.click(&path, click, cx);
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
        let Some(file) = self.files.preview().cloned() else { return rows };
        let form = self.watch.read(cx).edit_of(&file).form;
        let forms = [("Off", Form::Whole), ("Free", Form::Free), ("1:1", Form::Ratio(1, 1)), ("16:9", Form::Ratio(16, 9)), ("9:16", Form::Ratio(9, 16)), ("4:3", Form::Ratio(4, 3)), ("4:5", Form::Ratio(4, 5))];
        rows.push(line("Crop", forms.map(|(name, to)| {
            let file = file.clone();
            chip(("crop", name), name, to == form, cx).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.files.preview() != Some(&file) || this.watch.read(cx).file() != Some(&file) {
                    return;
                }
                this.watch.update(cx, |w, cx| w.set_form(to, cx));
                this.focus(window, cx);
                cx.notify();
            })).into_any_element()
        })));
        rows
    }

    fn panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = self.files.targets();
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
                    Some((_, Err(e))) => redact::text(e),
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
        let button = does.map(|what| Button::new("convert").primary().small().label(what).disabled(!self.submission.is_ready()).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            if this.files.targets() == files {
                this.go(cx); // for the files it was drawn for
            }
        })));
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

impl Searcher for Convert {
    type Press = ();

    fn session(&mut self) -> &mut Session<()> {
        &mut self.session
    }

    fn step(&mut self, Step { show, act }: Step<()>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(show) = show {
            self.show(show, act.is_some(), cx);
        }
        // With nothing to convert, as there's no asking for files: what would help.
        if act.is_some() && (!self.files.targets().is_empty() || !self.mend(window, cx)) {
            self.go(cx);
        }
    }

    fn mended(&mut self, result: Result<After, Problem>, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Ok(After::Stay) => {}
            Ok(_) => self.find(false, window, cx),
            Err(e) => self.error = Some(redact::text(&e.text)),
        }
    }
}

impl Render for Convert {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let list = uniform_list("files", self.files.all.len(), move |range, _, cx| {
            let rows = this.update(cx, |this, cx| range.map(|ix| this.row(ix, cx)).collect());
            rows.unwrap_or_default()
        })
        .track_scroll(&self.scroll)
        .size_full();
        let mut warning = Some(self.session.says()).filter(|s| !s.is_empty()).map(|s| redact::text(&s.join(" · ")));
        let list = if !self.files.all.is_empty() {
            div().size_full().py(px(LIST_PAD)).child(list).into_any_element()
        } else if self.session.is_searching() {
            chrome::message("refresh-cw", "Finding files", cx).into_any_element()
        } else if let Some(why) = warning.take() {
            chrome::message("triangle-alert", why, cx).into_any_element()
        } else {
            chrome::message("refresh-cw", "No files", cx).into_any_element()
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
                    this.set_filter(f, window, cx);
                    this.focus(window, cx);
                }))
        });
        let panel = self.panel(cx);
        let hint = |keys: &'static str, what: &'static str| h_flex().gap_1().child(div().text_color(cx.theme().foreground).child(keys)).child(what);
        let hints = vec![hint("Enter", "Convert"), hint("Ctrl+Space", "Tick"), hint("Tab", "Next type")];
        let Bottom { says, hints: keys, fix } = bottom(&self.session, self.error.clone(), warning, false);
        let fix = fix.map(|fix| self.fix_button(fix, cx));
        chrome::frame(cx)
            .child(chrome::header("refresh-cw", &self.input, vec![], cx))
            .child(chrome::line(cx))
            .child(h_flex().flex_shrink_0().gap_1().px_3().py_2().children(filters))
            .child(chrome::line(cx))
            .child(chrome::body(list, panel, cx))
            .child(chrome::line(cx))
            .child(chrome::footer(says.as_deref(), if keys { hints } else { vec![] }, cx).children(fix))
    }
}

#[cfg(test)]
pub mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{kinds, megabytes, takes, together, what, Click, File, Files, Filter, Kind, Submission, What, FILTERS, KEPT};
    use crate::search::fake::Fake;
    use crate::search::registry::Sources;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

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
                        c.give(vec![f]);
                        c.opened(window, cx);
                    }));
                    wait(2500).await;
                    shot(h, size, &dir.join(format!("{n}.png")));
                    let _ = handle.update(cx, |_, _, cx| c.update(cx, |c, cx| {
                        c.watch.update(cx, |w, cx| w.set_form(Form::Ratio(1, 1), cx));
                        if let Some(f) = c.files.all.get(1).cloned() {
                            c.click(&f.path, Click::Tick, cx);
                        }
                    }));
                    wait(1500).await;
                    let _ = handle.update(cx, |_, _, cx| c.update(cx, |c, cx| c.go_to(|f| f.cursor.first(), cx)));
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

    /// Each file that's listed can be converted, and is under its own filter.
    #[test]
    fn the_filters_are_for_what_can_be_converted() {
        let of = |filter| kinds(filter).extensions().iter().map(|e| what(Path::new(&format!("a.{e}"))).unwrap()).collect::<Vec<_>>();
        for (filter, is) in [(Filter::Videos, What::Media(Kind::Video)), (Filter::Images, What::Media(Kind::Image)), (Filter::Sound, What::Media(Kind::Sound)), (Filter::Pdfs, What::Pdf)] {
            assert!(of(filter).into_iter().all(|w| w == is));
        }
        let some = FILTERS.iter().filter(|f| f.0 != Filter::All).map(|f| of(f.0).len()).sum::<usize>();
        assert_eq!(of(Filter::All).len(), some);
        assert!(takes(Path::new("a.PDF")) && !takes(Path::new("a.txt")) && !takes(Path::new("pdf")));
    }

    #[test]
    fn megabytes_are_short() {
        assert_eq!((megabytes(10_000_000), megabytes(2_500_000)), ("10".into(), "2.5".into()));
    }

    // -------------------------------------------------------------- the list ----

    fn found(names: &[&str]) -> Vec<File> {
        names.iter().map(|n| File::named(n.into())).collect()
    }

    fn names(files: &[File]) -> Vec<String> {
        files.iter().map(|f| f.path.display().to_string()).collect()
    }

    fn selected(f: &Files) -> &str {
        f.selected().unwrap().to_str().unwrap()
    }

    #[test]
    fn a_click_follows_the_drawn_path_or_does_nothing() {
        let mut f = Files::new();
        f.show(found(&["a", "b"]));
        let b = f.all[1].path.clone();
        let range = Click::Range(f.order);
        f.show(found(&["c", "d"]));
        for click in [Click::Select, Click::Tick, range] {
            assert!(!f.choose(|f| f.click(&b, click)));
            assert_eq!(selected(&f), "c");
            assert!(!f.is_chosen());
        }
        f.show(found(&["b", "d"]));
        assert!(f.choose(|f| f.click(&b, Click::Tick)));
        assert_eq!(names(&f.ticked), ["b"]);
        assert_eq!(selected(&f), "b");
    }

    #[test]
    fn a_range_cannot_cross_a_change_of_order() {
        let mut f = Files::new();
        f.show(found(&["a", "b", "c"]));
        f.choose(|f| f.click(Path::new("a"), Click::Select));
        let old = Click::Range(f.order);
        f.show(found(&["a", "new", "b", "c"]));
        f.choose(|f| f.click(Path::new("c"), Click::Range(f.order)));
        assert_eq!(names(&f.ticked), ["c"]); // previous anchor expired
        f.choose(|f| f.click(Path::new("a"), old));
        assert_eq!(names(&f.ticked), ["c", "a"]); // previous listener expired
        f.choose(|f| f.click(Path::new("b"), Click::Range(f.order)));
        assert_eq!(names(&f.ticked), ["c", "a", "new", "b"]);
    }

    #[test]
    fn queued_enter_previews_the_same_file_it_submits() {
        let mut f = Files::new();
        f.show(found(&["a"]));
        f.results(found(&["b", "a"]), true, true);
        assert_eq!(f.preview(), f.targets().first());
        assert_eq!(selected(&f), "b");
        assert!(!f.is_chosen());
        // The same question again: it was pressed for the one that's selected.
        f.choose(|f| f.click(Path::new("a"), Click::Select));
        f.results(found(&["new", "b", "a"]), false, true);
        assert_eq!((selected(&f), f.targets()), ("a", vec![PathBuf::from("a")]));
        // Without an Enter it stays where it is.
        f.results(found(&["c", "a"]), true, false);
        assert_eq!(selected(&f), "a");
    }

    #[test]
    fn moving_back_rejects_the_intervening_preview() {
        let mut f = Files::new();
        f.show(found(&["a", "b"]));
        f.choose(|f| f.cursor.move_by(1));
        let pending = f.preview().cloned();
        f.choose(|f| f.cursor.move_by(-1));
        assert_ne!(pending.as_ref(), f.preview());
        assert_eq!(f.preview(), f.targets().first());
    }

    #[test]
    fn unsupported_files_need_an_explicit_replacement() {
        let mut f = Files::new();
        f.give([PathBuf::from("a.txt")].into_iter().filter(|p| takes(p)));
        f.show(found(&["recent.mp4"]));
        f.start_over();
        assert!(f.targets().is_empty() && f.preview().is_none());
        assert!(!f.choose(|f| f.click(Path::new("gone"), Click::Select)));
        assert!(f.rejected);
        assert!(f.choose(|f| f.click(Path::new("recent.mp4"), Click::Select)));
        assert_eq!(f.targets(), [PathBuf::from("recent.mp4")]);
    }

    #[test]
    fn a_full_reset_forgets_rows_and_their_query() {
        use crate::search::fake::Clock;
        use crate::search::session::{Eligible, Session};
        use futures::StreamExt as _;
        let mut session = Session::<()>::new(10, Eligible::All);
        let mut f = Files::new();
        let clock = Clock::default();
        let asked = session.browse(String::new(), kinds(Filter::All), false);
        let mut answers = asked.run(|| Sources::new([Fake::new("files").finds(&["old.mp4"]).browses().source()]), clock.clone());
        while let Some(answer) = clock.run(answers.next()) {
            if let Some(show) = session.arrived(answer).show {
                f.show(show.rows.into_iter().filter_map(|r| File::found(r, session.sources())).collect());
            }
        }
        assert_eq!(selected(&f), "old.mp4");
        f.tick(0);
        session.close();
        f.clear(&mut session);
        session.browse(String::new(), kinds(Filter::All), false);
        assert!(session.is_stale() && session.enter((), false).act.is_none());
        assert!(f.all.is_empty() && f.targets().is_empty() && f.selected().is_none());
    }

    #[test]
    fn files_the_tray_took_are_not_there_again() {
        let now = Some(Instant::now());
        let mut s = Submission::default();
        let id = s.start().unwrap();
        assert!(s.start().is_none()); // a second Enter
        assert!(s.finish(id, true) && s.start().is_none());
        assert!(s.reopen(now, false)); // it closed since, which set `left`
        // Only once, and as ever after that.
        assert!(s.is_ready() && !s.reopen(now, false));
        assert!(s.reopen(now, true) && s.reopen(None, false));
        assert!(s.reopen(Instant::now().checked_sub(KEPT + Duration::from_secs(1)), false));
    }

    #[test]
    fn files_the_tray_refused_can_be_sent_again() {
        let now = Some(Instant::now());
        let mut s = Submission::default();
        let id = s.start().unwrap();
        assert!(s.finish(id, false) && s.is_ready());
        // Also if the window closed meanwhile: they're still ticked.
        let id = s.start().unwrap();
        assert!(s.finish(id, false) && !s.reopen(now, false));
    }

    #[test]
    fn a_late_answer_is_not_for_the_next_opening() {
        let mut s = Submission::default();
        let old = s.start().unwrap();
        assert!(s.reopen(Some(Instant::now()), false)); // no answer yet: the tray may have them
        for taken in [true, false] {
            assert!(!s.finish(old, taken) && s.is_ready());
        }
        let new = s.start().unwrap();
        for taken in [true, false] {
            assert!(!s.finish(old, taken) && !s.is_ready());
        }
        assert!(s.finish(new, true));
    }

    #[test]
    fn ticked_files_stay_above_the_ones_that_are_found_next() {
        let mut f = Files::new();
        f.show(found(&["a", "b", "c"]));
        assert_eq!(f.targets(), [PathBuf::from("a")]);
        for ix in [2, 1] {
            f.tick(ix);
            f.cursor.select(&f.all[ix].path);
        }
        f.show(found(&["x", "b"]));
        assert_eq!((names(&f.all), names(&f.ticked), selected(&f)), (vec!["c".to_string(), "x".into(), "b".into()], vec!["c".to_string(), "b".into()], "b"));
        // As a PDF is put together: in the order they were ticked.
        assert_eq!(f.targets(), [PathBuf::from("c"), PathBuf::from("b")]);
        f.tick(0);
        assert_eq!(names(&f.ticked), ["b"]);
        f.show(found(&["y"])); // the selected one is still there
        assert_eq!((names(&f.all), selected(&f)), (vec!["b".to_string(), "y".into()], "b"));
    }

    #[test]
    fn a_range_is_ticked_from_the_selected_one() {
        let mut f = Files::new();
        f.show(found(&["a", "b", "c", "d"]));
        f.cursor.select(&f.all[2].path);
        f.tick(1);
        f.tick_to(0);
        assert_eq!(names(&f.ticked), ["b", "c", "a"]);
        f.tick_to(3);
        assert_eq!(names(&f.ticked), ["b", "c", "a", "d"]);
        f.tick_to(9);
        assert_eq!(f.ticked.len(), 4);
        Files::new().tick_to(0); // nothing there
    }

    /// Enter waits for the files that are looked for, unless it's for these.
    #[test]
    fn only_a_choice_of_the_user_counts_while_others_are_looked_for() {
        let mut f = Files::new();
        f.show(found(&["a", "b"]));
        assert!(!f.is_chosen());
        f.cursor.move_by(1);
        assert!(f.is_chosen());
        f.start_over(); // another filter
        assert!(!f.is_chosen() && selected(&f) == "a");
        f.tick(1);
        assert!(f.is_chosen());
        f.show(found(&["z"]));
        assert!(f.is_chosen()); // the ticked one is still meant
    }

    /// They're there at once, in the order they came, before the disk is asked.
    #[test]
    fn given_files_are_ticked_by_their_names() {
        let mut f = Files::new();
        f.show(found(&["old"]));
        f.tick(0);
        f.give([r"C:\none\b.pdf", r"C:\none\a.pdf", r"C:\none\b.pdf"].map(PathBuf::from));
        assert_eq!((names(&f.ticked), names(&f.all)), (vec![r"C:\none\b.pdf".to_string(), r"C:\none\a.pdf".into()], names(&f.ticked)));
        assert_eq!((selected(&f), f.is_chosen()), (r"C:\none\b.pdf", true));
        let row = &f.all[0].row;
        assert_eq!((row.title.as_str(), row.subtitle.as_str(), row.detail.as_str()), ("b.pdf", r"C:\none", ""));
        assert!(File::read(r"C:\none\b.pdf".into()).is_none());
    }

    #[test]
    fn what_is_read_of_a_given_file_is_shown_and_ticks_nothing() {
        let (file, folder) = (PathBuf::from("Cargo.toml"), PathBuf::from("src"));
        let mut f = Files::new();
        f.give([file.clone(), folder.clone()]);
        f.tick(1);
        f.know(File::read(file.clone()).unwrap());
        assert!(!f.all[0].row.detail.is_empty() && !f.ticked[0].row.detail.is_empty());
        assert!(matches!(&f.all[0].row.icon, Some(super::Icon::File { modified: Some(_), .. })));
        assert_eq!(names(&f.ticked), ["Cargo.toml"]);
        f.ticked.clear(); // meanwhile
        f.know(File::read(file).unwrap());
        assert!(f.ticked.is_empty() && File::read(folder).is_none());
    }

    #[test]
    fn a_found_file_is_where_its_source_says() {
        let rows = |sources: &Sources| crate::search::fake::items("files", &["a.mp4", "b.png"]).into_iter().filter_map(|i| File::found(i.into(), sources)).collect::<Vec<_>>();
        assert_eq!(names(&rows(&Sources::new([Fake::new("files").browses().source()]))), ["a.mp4", "b.png"]);
        assert!(rows(&Sources::new([Fake::new("files").source()])).is_empty());
    }

    /// Asking for files, and reading them, is for worker threads.
    #[test]
    fn the_window_s_thread_never_reads_a_file() {
        let code = include_str!("convert.rs").split("mod tests {").next().unwrap();
        for (reads, at) in [("std::fs::", 1), ("File::read(", 1), ("sources::", 0), (".resolve(", 0), (".exists(", 0), (".is_file(", 1)] {
            assert_eq!(code.matches(reads).count(), at, "{reads}");
        }
        assert!(code.contains("background_executor().spawn(async move { files.into_iter().map(|f| File::read("));
        // Nor does it wait for the tray.
        assert_eq!(code.matches("ask_tray(").count(), 1);
        assert!(code.contains("background_executor().spawn(async move { ask_tray(&request) })"));
    }
}
