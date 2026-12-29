//! The convert window: a list of videos, images, sounds and PDFs, and what to
//! make of them. It stays open until it's closed. The tray does the work
//! (`crate::converting`) and sends the news of it ([`heard`]); it goes on if the
//! window closes.
//!
//! It's one of the windows of the search bar's process. No thread with windows
//! reads a file: the disk, ffprobe and the tray are asked from others.

mod functions;
mod list;
#[cfg(test)]
mod shots;
mod view;

use crate::base::messages::{to_tray, BatchNews, SendResult, ToTray};
use crate::base::redact;
use crate::converting::{ask_tray, Request};
use crate::platform::shell::{self, LaunchOutcome};
use crate::spotlight::edits;
use crate::spotlight::preview::{self, Content};
use crate::spotlight::watch::{Edit, Watch};
use crate::{media, pdf};
use functions::{what, Choice, Function, Preset, What, PRESETS};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::Theme;
use gpui_kit::*;
use list::{Asked, Known, List};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The window's title.
const TITLE: &str = "Drawer Convert";
const SIZE: (f32, f32) = (980., 680.);
const LEAST: (f32, f32) = (820., 580.);
/// Moving through the list goes on: wait for the last.
const SETTLE: Duration = Duration::from_millis(120);
/// How many files are read at a time.
const READERS: usize = 4;

pub fn takes(path: &Path) -> bool {
    what(path).is_some()
}

struct Panel(Entity<Converter>, AnyWindowHandle);
impl Global for Panel {}

/// Shows the window, with these added to its list. The request loop waits for
/// this task, so a second request finds the window the first one opened.
pub fn open(files: Vec<PathBuf>, cx: &mut App) -> Task<()> {
    if let Some((converter, handle)) = cx.try_global::<Panel>().map(|p| (p.0.clone(), p.1)) {
        let _ = handle.update(cx, |_, window, cx| {
            window.activate_window();
            converter.update(cx, |c, cx| c.add(files, window, cx));
        });
        return Task::ready(());
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(SIZE.0), px(SIZE.1)), cx)),
        window_min_size: Some(size(px(LEAST.0), px(LEAST.1))),
        titlebar: Some(TitlebarOptions { title: None, appears_transparent: true, traffic_light_position: None }),
        ..Default::default()
    };
    let opening = open_window(options, cx, move |window, cx| {
        window.set_window_title(TITLE);
        Theme::sync_system_appearance(Some(window), cx);
        window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
        let converter = cx.new(|cx| Converter::new(window, cx));
        cx.set_global(Panel(converter.clone(), window.window_handle()));
        converter.update(cx, |c, cx| c.add(files, window, cx));
        converter
    });
    cx.spawn(async move |_| {
        if opening.await.is_err() {
            edits::log("Could not open the convert window");
        }
    })
}

pub fn closed(id: WindowId, cx: &mut App) {
    if cx.try_global::<Panel>().is_some_and(|p| p.1.window_id() == id) {
        let memory = cx.global::<Panel>().0.read(cx).memory.clone();
        cx.set_global(memory);
        cx.remove_global::<Panel>();
    }
}

/// The tray's news. Those of a batch of a window that closed are for nobody.
pub fn heard(news: &BatchNews, cx: &mut App) {
    let Some(converter) = cx.try_global::<Panel>().map(|p| p.0.clone()) else { return };
    converter.update(cx, |c, cx| {
        c.list.heard(news);
        cx.notify();
    });
}

#[derive(Clone, Debug, Default, PartialEq)]
enum SaveTo {
    #[default]
    Beside,
    Downloads,
    Folder(PathBuf),
}

/// What the next window goes on with, as long as Drawer runs.
#[derive(Clone, Default)]
struct Memory {
    choices: HashMap<Function, Choice>,
    /// What was last made of files of a kind.
    last: HashMap<What, Function>,
    save: SaveTo,
}
impl Global for Memory {}

impl Memory {
    fn choice(&self, function: Function) -> Choice {
        self.choices.get(&function).cloned().unwrap_or_else(|| Choice::new(function))
    }

    /// For the files in a list that was empty, or had none for `now`. `chosen`:
    /// the user chose that one.
    fn function(&self, files: &[PathBuf], now: Function, chosen: bool) -> Function {
        if chosen && files.iter().any(|f| now.takes(f)) {
            return now;
        }
        let Some(first) = Function::first_for(files) else { return now };
        let kind = files.iter().find_map(|f| what(f));
        // How many PDFs there are says more than what was done with others.
        kind.filter(|k| *k != What::Pdf).and_then(|k| self.last.get(&k)).copied().unwrap_or(first)
    }
}

/// The boxes, by what's typed in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Typed {
    Level,
    Rate,
    Mb,
    Width,
    Height,
    Pages,
}

impl Typed {
    const ALL: [Typed; 6] = [Typed::Level, Typed::Rate, Typed::Mb, Typed::Width, Typed::Height, Typed::Pages];

    fn of(self, c: &mut Choice) -> &mut String {
        match self {
            Typed::Level => &mut c.level,
            Typed::Rate => &mut c.rate,
            Typed::Mb => &mut c.mb,
            Typed::Width => &mut c.width,
            Typed::Height => &mut c.height,
            Typed::Pages => &mut c.pages,
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Typed::Width => "W",
            Typed::Height => "H",
            Typed::Pages => "1-3, 5",
            _ => "",
        }
    }
}

/// What Start would ask for: each request with its files.
struct Plan(Vec<(Request, Vec<(PathBuf, Asked)>)>);

impl Plan {
    fn files(&self) -> usize {
        self.0.iter().map(|p| p.1.len()).sum()
    }
}

/// `Err("")` if there's just nothing to do. `edit`: a file's crop and trim.
fn plan(list: &List, function: Function, choice: &Choice, save: &SaveTo, edit: impl Fn(&PathBuf) -> Edit) -> Result<Plan, String> {
    let mut free: Vec<_> = list.files.iter().filter(|f| function.takes(&f.path) && !f.is_running()).collect();
    if free.is_empty() {
        return Err(String::new());
    }
    if function == Function::Trim {
        free.retain(|f| edit(&f.path).trim.is_some());
        if free.is_empty() {
            return Err("No trim set".into());
        }
    }
    if function == Function::Combine && free.len() < 2 {
        return Err("Combine needs 2 PDFs".into());
    }
    let what = |f: &list::File| match function {
        Function::Combine => Ok(Request::Combine(free.iter().map(|f| f.path.clone()).collect())),
        Function::Split if !choice.ranges => Ok(Request::Separate(f.path.clone(), None)),
        Function::Split => {
            let (pages, count) = (choice.pages.trim(), if let Known::Pages(n) = f.known { n } else { usize::MAX });
            match pdf::ranges(pages, count) {
                Some(_) => Ok(Request::Separate(f.path.clone(), Some(pages.into()))),
                None if count == usize::MAX => Err("Pages as 1-3, 5".to_string()),
                None => Err(format!("Pages as 1-3, 5, within 1-{count}")),
            }
        }
        _ => {
            let edit = edit(&f.path);
            choice.job(function, &f.path, edit.crop(), edit.trim).map(|job| Request::Files(vec![job]))
        }
    };
    let mut asked = Vec::new();
    for f in &free {
        asked.push((*f, Asked { function, what: what(f)?, save: save.clone() }));
    }
    // A new PDF among them, and they're all combined again.
    if function != Function::Combine || !asked.iter().any(|(f, a)| f.wants(a)) {
        asked.retain(|(f, a)| f.wants(a));
    }
    let Some(first) = asked.first().map(|a| a.1.what.clone()) else { return Err(String::new()) };
    let files: Vec<_> = asked.into_iter().map(|(f, a)| (f.path.clone(), a)).collect();
    Ok(Plan(match function {
        Function::Combine => vec![(first, files)],
        Function::Split => files.into_iter().map(|f| (f.1.what.clone(), vec![f])).collect(),
        _ => vec![(Request::Files(files.iter().filter_map(|f| f.1.job().cloned()).collect()), files)],
    }))
}

/// Not 0, and no other window's either.
fn next_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::UNIX_EPOCH.elapsed().map_or(1, |t| t.as_millis() as u64);
    let next = |last: u64| now.max(last + 1);
    LAST.try_update(Ordering::Relaxed, Ordering::Relaxed, |last| Some(next(last))).map_or(now, next)
}

struct Converter {
    list: List,
    function: Function,
    /// Whether the user chose that.
    chosen: bool,
    memory: Memory,
    boxes: Vec<(Typed, Entity<InputState>)>,
    watch: Entity<Watch>,
    /// What was last seen of it: the file, its edit, and whether its size is known.
    seen: (Option<PathBuf>, Edit, bool),
    /// The file that's shown or about to be, and what loads it.
    looking: Option<(PathBuf, Task<()>)>,
    /// How many files are being read.
    reading: usize,
    /// How many files were sent since nothing ran.
    sent: usize,
    /// Files are dragged over the window.
    dropping: bool,
    /// What happened last, and whether it's bad.
    note: Option<(String, bool)>,
    focus: FocusHandle,
    rows: ScrollHandle,
    settings: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl Converter {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let function = Function::To(crate::convert::Format::H264);
        let memory = cx.try_global::<Memory>().cloned().unwrap_or_default();
        let watch = cx.new(|_| Watch::new(true));
        let id = window.window_handle().window_id();
        let this = cx.weak_entity();
        let mut subs = vec![
            cx.observe(&watch, |this, _, cx| this.watched(cx)),
            // Before the widgets: a box would take it for itself.
            cx.intercept_keystrokes(move |ev, window, cx| {
                let ks = &ev.keystroke;
                if window.window_handle().window_id() == id && ks.key == "enter" && ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.shift {
                    let _ = this.update(cx, |this, cx| this.start(cx));
                    cx.stop_propagation();
                }
            }),
        ];
        let mut choice = memory.choice(function);
        let boxes = Typed::ALL.map(|typed| {
            let text = typed.of(&mut choice).clone();
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(typed.placeholder()).default_value(text));
            subs.push(cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    this.change(|c| *typed.of(c) = text, cx);
                }
            }));
            (typed, input)
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Converter {
            list: List::default(),
            function,
            chosen: false,
            memory,
            boxes: boxes.into(),
            watch,
            seen: Default::default(),
            looking: None,
            reading: 0,
            sent: 0,
            dropping: false,
            note: None,
            focus,
            rows: ScrollHandle::new(),
            settings: ScrollHandle::new(),
            _subs: subs,
        }
    }

    fn input(&self, typed: Typed) -> &Entity<InputState> {
        &self.boxes.iter().find(|b| b.0 == typed).expect("each has one").1
    }

    fn choice(&self) -> Choice {
        self.memory.choice(self.function)
    }

    // ------------------------------------------------------------ the list ----

    fn add(&mut self, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if files.is_empty() {
            return;
        }
        let found = cx.background_executor().spawn(async move { list::find(files) });
        cx.spawn_in(window, async move |this, cx| {
            let (found, others) = found.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let had = this.list.files.iter().any(|f| this.function.takes(&f.path));
                let added = this.list.add(found);
                if added > 0 && !had {
                    let files: Vec<PathBuf> = this.list.files.iter().map(|f| f.path.clone()).collect();
                    let function = this.memory.function(&files, this.function, this.chosen);
                    this.use_function(function, window, cx);
                }
                this.note = (others > 0).then(|| (format!("{others} not supported"), false));
                this.read(cx);
                this.look(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// The Windows dialog for files to add.
    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(files))) = picked.await {
                let _ = this.update_in(cx, |this, window, cx| this.add(files, window, cx));
            }
        })
        .detach();
    }

    /// Asks ffprobe about the files nothing is known of, some at a time.
    fn read(&mut self, cx: &mut Context<Self>) {
        while self.reading < READERS {
            let Some(file) = self.list.files.iter_mut().find(|f| f.known == Known::Not) else { return };
            file.known = Known::Reading;
            self.reading += 1;
            let path = file.path.clone();
            cx.spawn(async move |this, cx| {
                let why = |e: String| Known::Unreadable(redact::text(&e));
                let known = if what(&path) == Some(What::Pdf) {
                    let file = path.clone();
                    cx.background_executor().spawn(async move { pdf::pages(&file) }).await.map_or_else(why, Known::Pages)
                } else {
                    match media::probe_apart(path.clone()).await {
                        Ok(info) => info.map_or_else(|e| why(e.to_string()), Known::Media),
                        Err(_) => why("Could not start ffprobe".into()),
                    }
                };
                let _ = this.update(cx, |this, cx| {
                    this.reading -= 1;
                    if let Some(f) = this.list.get_mut(&path) {
                        f.known = known;
                    }
                    this.read(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn select(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.list.select(path);
        self.look(cx);
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        self.list.step(by);
        if let Some(at) = self.list.index() {
            self.rows.scroll_to_item(at);
        }
        self.look(cx);
        cx.notify();
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        if let Some(gone) = self.list.remove() {
            self.watch.update(cx, |w, _| w.forget_edit(&gone));
            self.look(cx);
            cx.notify();
        }
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        for gone in self.list.clear() {
            self.watch.update(cx, |w, _| w.forget_edit(&gone));
        }
        self.note = None;
        self.look(cx);
        cx.notify();
    }

    /// Shows the selected file.
    fn look(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.list.selected().map(|f| f.path.clone()) else {
            self.looking = None;
            return self.watch.update(cx, |w, cx| w.clear(cx));
        };
        // By what's about to show, not by what shows: that one may be back at A
        // while B is still to come.
        if self.looking.as_ref().is_some_and(|(pending, _)| pending == &path) {
            return;
        }
        if self.watch.read(cx).file() != Some(&path) {
            // At once: a crop or a trim would be for the file before.
            self.watch.update(cx, |w, cx| w.clear(cx));
        }
        let plays = matches!(what(&path), Some(What::Video | What::Gif | What::Sound));
        let svg = cx.svg_renderer();
        self.looking = Some((path.clone(), cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let show = |this: &mut Self, picture, cx: &mut Context<Self>| {
                if this.list.selected().is_none_or(|f| f.path != path) {
                    return false;
                }
                this.watch.update(cx, |w, cx| w.show(path.clone(), picture, plays, cx));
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
            let _ = this.update(cx, |this, cx| show(this, picture, cx));
        })));
    }

    /// Something changed in the preview; often it's only the next frame.
    fn watched(&mut self, cx: &mut Context<Self>) {
        let w = self.watch.read(cx);
        let now = (w.file().cloned(), w.edit(), w.size().is_some());
        if now == self.seen {
            return;
        }
        self.seen = now;
        cx.notify();
    }

    /// Shows a file in its folder.
    fn reveal(&self, file: PathBuf) {
        let run = move || {
            if let LaunchOutcome::Failed(why) = shell::reveal(&file) {
                edits::tell(&why);
            }
        };
        let _ = std::thread::Builder::new().name("reveal".into()).spawn(run);
    }

    // -------------------------------------------------------- the settings ----

    /// Goes to a function, with the settings it had last.
    fn use_function(&mut self, function: Function, window: &mut Window, cx: &mut Context<Self>) {
        self.function = function;
        self.fill(window, cx);
        cx.notify();
    }

    /// Puts the settings in the boxes.
    fn fill(&self, window: &mut Window, cx: &mut Context<Self>) {
        let mut choice = self.choice();
        for (typed, input) in &self.boxes {
            let text = typed.of(&mut choice).clone();
            input.update(cx, |s, cx| {
                if s.value() != text.as_str() {
                    s.set_value(text, window, cx);
                }
            });
        }
    }

    fn choose(&mut self, function: Function, window: &mut Window, cx: &mut Context<Self>) {
        self.use_function(function, window, cx);
        self.chosen = true;
        self.note = None;
        self.remember();
    }

    fn change(&mut self, f: impl FnOnce(&mut Choice), cx: &mut Context<Self>) {
        let before = self.choice();
        let mut choice = before.clone();
        f(&mut choice);
        if choice == before {
            return;
        }
        self.memory.choices.insert(self.function, choice);
        self.note = None;
        self.remember();
        cx.notify();
    }

    /// This is what's made of such files.
    fn remember(&mut self) {
        for kind in [What::Video, What::Gif, What::Sound, What::Image, What::Pdf] {
            if self.list.files.iter().any(|f| what(&f.path) == Some(kind) && self.function.takes(&f.path)) {
                self.memory.last.insert(kind, self.function);
            }
        }
    }

    /// Those for the files in the list; all of them for none.
    fn presets(&self) -> impl Iterator<Item = &'static Preset> + '_ {
        PRESETS.iter().filter(|p| self.list.files.is_empty() || p.fits(self.list.files.iter().map(|f| &f.path)))
    }

    fn use_preset(&mut self, preset: &Preset, window: &mut Window, cx: &mut Context<Self>) {
        self.memory.choices.insert(preset.function, preset.choice());
        self.choose(preset.function, window, cx);
    }

    /// The Windows dialog for the sound that replaces a video's.
    fn pick_sound(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(files))) = picked.await else { return };
            let Some(file) = files.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                if matches!(what(&file), Some(What::Sound | What::Video)) {
                    this.change(|c| c.sound = Some(file), cx);
                } else {
                    this.note = Some(("Not an audio file".into(), true));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(folders))) = picked.await else { return };
            let Some(folder) = folders.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| this.save_to(SaveTo::Folder(folder), cx));
        })
        .detach();
    }

    fn save_to(&mut self, to: SaveTo, cx: &mut Context<Self>) {
        self.memory.save = to;
        cx.notify();
    }

    // ------------------------------------------------------------ the work ----

    fn plan(&self, cx: &App) -> Result<Plan, String> {
        let watch = self.watch.read(cx);
        plan(&self.list, self.function, &self.choice(), &self.memory.save, |f| watch.edit_of(f))
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        // Why not is in the status already.
        let Ok(plan) = self.plan(cx) else { return };
        self.remember();
        self.note = None;
        self.sent = if self.list.is_running() { self.sent } else { 0 } + plan.files();
        let mut asks = Vec::new();
        for (request, files) in plan.0 {
            let id = next_id();
            self.list.sent(id, files, matches!(request, Request::Combine(_)));
            asks.push((id, request));
        }
        cx.notify();
        let save = self.memory.save.clone();
        // The tray may take a while to answer.
        let answers = cx.background_executor().spawn(async move {
            let folder = match save {
                SaveTo::Beside => Ok(None),
                SaveTo::Folder(f) => Ok(Some(f)),
                SaveTo::Downloads => crate::elevate::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Downloads).map(Some).ok_or("Windows has no Downloads folder"),
            };
            let ask = |(id, request)| {
                let sent = folder.clone().map_err(String::from).and_then(|folder| ask_tray(id, folder, &request));
                (id, sent.map_err(|why| redact::text(&why)))
            };
            asks.into_iter().map(ask).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let answers = answers.await;
            let why = answers.iter().find_map(|a| a.1.clone().err());
            let told = this.update(cx, |this, cx| {
                let mut stop = Vec::new();
                for (id, answer) in answers {
                    if answer.is_err() {
                        this.list.over(id);
                    } else if this.list.accepted(id) {
                        stop.push(id);
                    }
                }
                this.stop(stop, cx);
                if let Some(why) = &why {
                    this.note = Some((why.clone(), true));
                }
                cx.notify();
            });
            let Some(why) = why else { return };
            if told.is_err() {
                edits::tell(&why); // the window closed meanwhile
            }
        })
        .detach();
    }

    /// All that runs and waits.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        let ids = self.list.stop();
        self.stop(ids, cx);
        cx.notify();
    }

    fn stop(&self, ids: Vec<u64>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        let unknown = cx.background_executor().spawn(async move { ids.into_iter().filter(|id| to_tray(&ToTray::StopConverting(*id)) != SendResult::Accepted).collect::<Vec<_>>() });
        cx.spawn(async move |this, cx| {
            let unknown = unknown.await;
            let _ = this.update(cx, |this, cx| {
                // The tray has no such batch, so no news of it will come.
                for id in unknown {
                    this.list.over(id);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn typing(&self, window: &Window, cx: &App) -> bool {
        self.boxes.iter().any(|(_, input)| input.read(cx).focus_handle(cx).is_focused(window))
    }

    fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if ks.modifiers.modified() || self.typing(window, cx) {
            return;
        }
        match ks.key.as_str() {
            "delete" => self.remove(cx),
            "down" => self.step(1, cx),
            "up" => self.step(-1, cx),
            "space" if self.focus.is_focused(window) => self.watch.update(cx, |w, cx| w.toggle(cx)),
            n @ ("1" | "2" | "3" | "4") if self.list.has(What::Video) => {
                let preset = &PRESETS[n.parse::<usize>().unwrap_or(1) - 1];
                self.use_preset(preset, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::functions::{Choice, Function, What};
    use super::list::{Found, Known, List, State};
    use super::{next_id, Memory, Plan, Request, SaveTo};
    use crate::base::messages::{BatchNews, Converting};
    use crate::convert::Format::{Mp3, ProRes, WebP, H264};
    use crate::convert::Goal;
    use crate::spotlight::watch::Edit;
    use std::path::PathBuf;

    fn list(names: &[&str]) -> List {
        let mut l = List::default();
        l.add(names.iter().map(|n| Found { path: format!(r"C:\{n}").into(), size: 1, modified: None }).collect());
        l
    }

    fn plan(l: &List, f: Function, c: &Choice, edit: impl Fn(&PathBuf) -> Edit) -> Result<Plan, String> {
        super::plan(l, f, c, &SaveTo::Beside, edit)
    }

    fn paths(p: &Plan) -> Vec<PathBuf> {
        p.0.iter().flat_map(|p| &p.1).map(|f| f.0.clone()).collect()
    }

    /// Sends it, and the first `done` files get done.
    fn run(l: &mut List, id: u64, p: Plan, done: usize) {
        for (request, files) in p.0 {
            l.sent(id, files, matches!(request, Request::Combine(_)));
        }
        for file in 0..done {
            l.heard(&BatchNews { id, what: Converting::Made { file, path: "made".into() } });
        }
    }

    fn whole(_: &PathBuf) -> Edit {
        Edit::default()
    }

    #[test]
    fn start_is_for_the_fitting_files_that_are_not_done() {
        let mut l = list(&["a.mp4", "b.png", "c.mp4", "d.mp4"]);
        let f = Function::To(H264);
        let c = Choice::new(f);
        let p = plan(&l, f, &c, whole).unwrap();
        let Request::Files(jobs) = &p.0[0].0 else { panic!() };
        assert_eq!((p.files(), p.0.len(), jobs.iter().map(|j| j.file.clone()).collect::<Vec<_>>()), (3, 1, paths(&p)));
        run(&mut l, 1, p, 1);
        l.over(1);
        l.files[2].state = State::Failed("No".into());
        assert_eq!(paths(&plan(&l, f, &c, whole).unwrap()), [PathBuf::from(r"C:\c.mp4"), r"C:\d.mp4".into()]);
        let why = |l: &List, f, c: &Choice| plan(l, f, c, whole).err();
        assert_eq!(why(&list(&["b.png"]), f, &c), Some(String::new()));
        assert_eq!(why(&l, f, &Choice { level: "99".into(), ..c }), Some("CRF: 0-51".into()));
    }

    #[test]
    fn a_row_keeps_the_settings_it_was_started_with() {
        let mut l = list(&["a.mp4", "b.mp4"]);
        let f = Function::To(H264);
        let (first, other) = (Choice::new(f), Choice { level: "30".into(), ..Choice::new(f) });
        let p = plan(&l, f, &first, whole).unwrap();
        run(&mut l, 1, p, 1);
        // b still runs: only a is made again, and only with something else.
        assert_eq!(plan(&l, f, &first, whole).err(), Some(String::new()));
        let p = plan(&l, f, &other, whole).unwrap();
        assert_eq!(paths(&p), [PathBuf::from(r"C:\a.mp4")]);
        assert!(super::plan(&l, f, &first, &SaveTo::Downloads, whole).is_ok());
        run(&mut l, 2, p, 0);
        let goals = [0, 1].map(|i| l.files[i].asked().unwrap().job().unwrap().goal);
        assert_eq!(goals, [Goal::Level(30), Goal::Level(18)]);
        assert_eq!(plan(&l, f, &other, whole).err(), Some(String::new()));
    }

    #[test]
    fn a_new_pdf_is_combined_with_those_that_were() {
        let mut l = list(&["a.pdf", "b.pdf"]);
        let c = Choice::new(Function::Combine);
        let p = plan(&l, Function::Combine, &c, whole).unwrap();
        run(&mut l, 1, p, 1);
        l.over(1);
        assert_eq!(plan(&l, Function::Combine, &c, whole).err(), Some(String::new()));
        l.add(vec![Found { path: r"C:\c.pdf".into(), size: 1, modified: None }]);
        assert_eq!(plan(&l, Function::Combine, &c, whole).unwrap().files(), 3);
    }

    #[test]
    fn a_trim_is_for_the_trimmed_files() {
        let l = list(&["a.mp4", "b.mp4"]);
        let c = Choice::new(Function::Trim);
        assert_eq!(plan(&l, Function::Trim, &c, whole).err(), Some("No trim set".into()));
        let edit = |f: &PathBuf| {
            let mut e = Edit::default();
            e.trim = f.ends_with("b.mp4").then_some((1., 2.));
            e
        };
        let p = plan(&l, Function::Trim, &c, edit).unwrap();
        assert_eq!(paths(&p), [PathBuf::from(r"C:\b.mp4")]);
    }

    #[test]
    fn pdfs_are_one_request_together_or_one_each() {
        let mut l = list(&["b.pdf", "x.png", "a.pdf"]);
        let c = Choice::new(Function::Combine);
        let p = plan(&l, Function::Combine, &c, whole).unwrap();
        assert_eq!(p.0[0].0, Request::Combine(vec![r"C:\b.pdf".into(), r"C:\a.pdf".into()]));
        assert_eq!(plan(&list(&["b.pdf"]), Function::Combine, &c, whole).err(), Some("Combine needs 2 PDFs".into()));

        let p = plan(&l, Function::Split, &c, whole).unwrap();
        assert_eq!(p.0.iter().map(|p| p.0.clone()).collect::<Vec<_>>(), [Request::Separate(r"C:\b.pdf".into(), None), Request::Separate(r"C:\a.pdf".into(), None)]);
        l.files[0].known = Known::Pages(4);
        let ranges = |pages: &str| plan(&l, Function::Split, &Choice { ranges: true, pages: pages.into(), ..c.clone() }, whole);
        assert_eq!(ranges("1-3").unwrap().0[0].0, Request::Separate(r"C:\b.pdf".into(), Some("1-3".into())));
        assert_eq!(ranges("5").err(), Some("Pages as 1-3, 5, within 1-4".into()));
        assert!(ranges("").is_err());
    }

    #[test]
    fn a_window_goes_on_with_what_was_last_made_of_such_files() {
        let files = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let mut m = Memory::default();
        let h264 = Function::To(H264);
        assert_eq!(m.function(&files(&["a.jpg"]), h264, false), Function::To(WebP));
        // What the user chose stays, if it's for any of them.
        assert_eq!(m.function(&files(&["a.jpg", "a.mp4"]), h264, true), h264);
        assert_eq!(m.function(&files(&["a.wav"]), h264, true), Function::To(Mp3));
        m.last.insert(What::Video, Function::To(ProRes));
        assert_eq!(m.function(&files(&["a.mp4"]), Function::To(WebP), false), Function::To(ProRes));
        m.last.insert(What::Pdf, Function::Combine);
        assert_eq!(m.function(&files(&["a.pdf"]), h264, false), Function::Split);
    }

    #[test]
    fn batches_have_ids_of_their_own() {
        let ids: Vec<u64> = (0..50).map(|_| next_id()).collect();
        assert!(ids[0] > 0 && ids.is_sorted_by(|a, b| a < b));
    }
}
