//! The search window: one window with three panes. Search finds apps, files and
//! actions; History is what was copied and what was dictated; Convert makes
//! other files of files. They're drawn with the same parts (`chrome`); the shell
//! holds them, shows one, gives it the keys and tells it when the window opens
//! and closes ([`Pane`]).
//!
//! A [`Mode`] is what the window is asked to show. Two are for the History: all
//! of it, or only the dictations in it.
//!
//! Switching redraws the same window, so nothing blinks: no window hides while
//! another one shows.

use super::bar::{self, Bar};
use super::chrome::{HEIGHT, WIDTH};
use super::control::{self, Mode};
use super::convert::{self, Convert};
use crate::base::messages::{to_tray, List, SendResult, ToTray, ToWindow};
use crate::ui::history::pane::History;
use crate::ui::history::{Filter, Source};
use futures::StreamExt as _;
use gpui_kit::component::Theme;
use gpui_kit::*;
use std::time::Duration;

// Launch completions run on this UI thread but may outlive their pane.
thread_local! {
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub struct Session(u64);

pub fn session() -> Session {
    Session(GENERATION.get())
}

impl Session {
    pub fn is_current(&self) -> bool {
        GENERATION.get() == self.0
    }
}

fn next_session() {
    GENERATION.set(GENERATION.get().wrapping_add(1));
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn launch_only_controls_its_own_opening() {
    let first = session();
    assert!(first.is_current());
    next_session();
    let second = session();
    assert!(!first.is_current());
    assert!(second.is_current());
    next_session();
    assert!(!second.is_current());
}

/// What shows one or more modes in the window.
pub(crate) trait Pane: Render + Sized {
    /// The window opened in this mode, or switched to it.
    fn opened(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>);
    /// The window closed, or switched to another mode.
    fn closed(&mut self, window: &mut Window, cx: &mut Context<Self>);
    /// Every key, before the widgets get it.
    fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>);
    /// The window's size, for what it shows now.
    fn size(&self) -> (f32, f32);
}

impl Pane for Bar {
    fn opened(&mut self, _: Mode, window: &mut Window, cx: &mut Context<Self>) {
        Bar::opened(self, window, cx);
    }

    fn closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Bar::closed(self, window, cx);
    }

    fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        Bar::on_key(self, ks, window, cx);
    }

    fn size(&self) -> (f32, f32) {
        Bar::size(self)
    }
}

impl Pane for Convert {
    fn opened(&mut self, _: Mode, window: &mut Window, cx: &mut Context<Self>) {
        Convert::opened(self, window, cx);
    }

    fn closed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        Convert::closed(self, cx);
    }

    fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        Convert::on_key(self, ks, window, cx);
    }

    fn size(&self) -> (f32, f32) {
        (WIDTH, convert::HEIGHT)
    }
}

/// A [`Pane`], whichever it is.
trait AnyPane {
    fn opened(&self, mode: Mode, window: &mut Window, cx: &mut App);
    fn closed(&self, window: &mut Window, cx: &mut App);
    fn on_key(&self, ks: &Keystroke, window: &mut Window, cx: &mut App);
    fn size(&self, cx: &App) -> (f32, f32);
    fn view(&self) -> AnyElement;
}

impl<P: Pane> AnyPane for Entity<P> {
    fn opened(&self, mode: Mode, window: &mut Window, cx: &mut App) {
        self.update(cx, |p, cx| p.opened(mode, window, cx));
    }

    fn closed(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |p, cx| p.closed(window, cx));
    }

    fn on_key(&self, ks: &Keystroke, window: &mut Window, cx: &mut App) {
        self.update(cx, |p, cx| p.on_key(ks, window, cx));
    }

    fn size(&self, cx: &App) -> (f32, f32) {
        self.read(cx).size()
    }

    fn view(&self) -> AnyElement {
        self.clone().into_any_element()
    }
}

/// Whether the window, `on` this mode, shows what `mode` is for. The user may
/// have gone to another `filter` of the History since it opened.
fn is_shown(on: Mode, filter: Filter, mode: Mode) -> bool {
    match on {
        Mode::History | Mode::Dictations => filter.shows(mode),
        Mode::Search | Mode::Convert => on == mode,
    }
}

pub struct Shell {
    /// What it was last asked for, and opens with.
    mode: Mode,
    search: Entity<Bar>,
    history: Entity<History>,
    convert: Entity<Convert>,
    /// The change of size under way.
    fitting: Option<((f32, f32), Task<()>)>,
    _subs: Vec<Subscription>,
}

/// The shell and its window, for the panes and the tray's requests.
struct Current(WeakEntity<Shell>, AnyWindowHandle);
impl Global for Current {}

/// From a pane: shows `mode`. Deferred, so it can be called
/// from inside a pane's update.
pub fn switch_to(mode: Mode, window: &mut Window, cx: &mut App) {
    let Some(shell) = cx.try_global::<Current>().and_then(|c| c.0.upgrade()) else { return };
    window.defer(cx, move |window, cx| shell.update(cx, |s, cx| s.switch(mode, window, cx)));
}

/// The window is done with (files were dragged out of it): as if it was
/// clicked away from. Not from inside an update of it.
pub fn leave(cx: &mut App) {
    let Some((shell, handle)) = cx.try_global::<Current>().and_then(|c| Some((c.0.upgrade()?, c.1))) else { return };
    let _ = handle.update(cx, |_, window, cx| shell.update(cx, |s, cx| s.left(window, cx)));
}

/// The Convert command, on files: shows Convert with these ticked, in this order.
/// Deferred as [`switch_to`], whatever shows now.
pub fn convert_files(files: Vec<std::path::PathBuf>, window: &mut Window, cx: &mut App) {
    let Some(shell) = cx.try_global::<Current>().and_then(|c| c.0.upgrade()) else { return };
    window.defer(cx, move |window, cx| {
        shell.update(cx, |s, cx| {
            s.convert.update(cx, |c, _| c.give(files));
            if s.mode == Mode::Convert && window.is_window_active() {
                s.opened(window, cx); // it shows, so there's nothing to switch
            } else {
                s.switch(Mode::Convert, window, cx);
            }
        });
    });
}

impl Shell {
    fn new(mode: Mode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.set_global(Current(cx.weak_entity(), window.window_handle()));
        let search = cx.new(|cx| Bar::new(window, cx));
        let history = cx.new(|cx| History::new(window, cx));
        let convert = cx.new(|cx| Convert::new(window, cx));
        let id = window.window_handle().window_id();
        let shell = cx.weak_entity();
        let subs = vec![
            // Results came or went: the window's height follows.
            cx.observe(&search, |this, _, cx| this.fit(cx)),
            // Before the key bindings of gpui-kit's widgets, which would take
            // some of ours (Tab moves the focus). Not in an update of the
            // shell: a pane may switch the mode.
            cx.intercept_keystrokes(move |ev, window, cx| {
                if window.window_handle().window_id() != id {
                    return;
                }
                if crate::drag::busy() {
                    return cx.stop_propagation(); // Esc ends the drag, not this
                }
                let Some(shell) = shell.upgrade() else { return };
                shell.read(cx).pane().on_key(&ev.keystroke, window, cx);
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if crate::drag::busy() {
                    // Dragging over a taskbar button, say. It stays as it is
                    // until the drag ends (`leave`).
                } else if window.is_window_active() {
                    this.opened(window, cx);
                } else {
                    this.left(window, cx); // clicked away or opened something
                }
            }),
        ];
        // Apply a launcher's initial hidden state to the popup now, before
        // Windows can apply it to the first Settings window instead.
        super::hide();
        Shell { mode, search, history, convert, fitting: None, _subs: subs }
    }

    /// The one that shows.
    fn pane(&self) -> Box<dyn AnyPane> {
        match self.mode {
            Mode::Search => Box::new(self.search.clone()),
            Mode::History | Mode::Dictations => Box::new(self.history.clone()),
            Mode::Convert => Box::new(self.convert.clone()),
        }
    }

    fn shows(&self, mode: Mode, cx: &App) -> bool {
        is_shown(self.mode, self.history.read(cx).filter(), mode)
    }

    /// Gets out of the way.
    fn left(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        next_session();
        self.pane().closed(window, cx);
        super::hide();
    }

    fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        next_session();
        self.pane().opened(self.mode, window, cx);
    }

    fn switch(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let active = window.is_window_active();
        // A hidden History opens with the filter of its mode, whichever it had.
        if mode == self.mode && (!active || self.shows(mode, cx)) {
            return;
        }
        let from = self.mode;
        super::edits::later(move || crate::log!("search window: {from:?} → {mode:?}"));
        self.pane().closed(window, cx);
        self.mode = mode;
        if active {
            self.opened(window, cx); // else when the window activates
        }
        self.fit(cx);
        cx.notify();
    }

    /// The tray changed a list.
    fn changed(&mut self, list: List, window: &mut Window, cx: &mut Context<Self>) {
        let of = match list {
            List::Clipboard => Source::Clipboard,
            List::Dictations => Source::Dictation,
        };
        self.history.update(cx, |h, cx| h.changed(of, window, cx));
    }

    /// The window's size in this mode, for what it shows now.
    fn wanted(&self, cx: &App) -> (f32, f32) {
        self.pane().size(cx)
    }

    /// Sizes the window to what it shows, over a few frames. From a task,
    /// outside any update: SetWindowPos sends WM_SIZE at once, and GPUI takes
    /// the app to handle it, which an update already has.
    fn fit(&mut self, cx: &mut Context<Self>) {
        let wanted = self.wanted(cx);
        if self.fitting.as_ref().is_some_and(|(to, _)| *to == wanted) {
            return; // on its way there
        }
        let task = cx.spawn(async move |this, cx| {
            super::glide(wanted, cx.background_executor().clone()).await;
            let _ = this.update(cx, |this, _| {
                if let Some((_, task)) = this.fitting.take() {
                    task.detach(); // this one, at its end
                }
            });
        });
        self.fitting = Some((wanted, task));
    }

    /// The tray's shortcut for `mode`: hides the window if it shows that
    /// already, else switches to it. Whether the window should show now.
    fn asked(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let h = super::find();
        let shown = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(h) } != 0 && window.is_window_active();
        let current = shown.then_some(self.mode);
        super::edits::later(move || crate::log!("search window asked for {mode:?}: showing {current:?}"));
        if shown && self.shows(mode, cx) {
            super::hide();
            return false;
        }
        self.switch(mode, window, cx);
        if !shown {
            self.fitting = None; // it shows at its size
            if matches!(mode, Mode::History | Mode::Dictations) {
                self.history.update(cx, |h, cx| h.start(mode, window, cx)); // and with its filter
            }
        }
        !shown
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.pane().view())
        .child(crate::drag::watcher())
    }
}

/// Tells the tray, which keeps what the user asked for until it hears this: so
/// again after a `pause` for as long as it's there but has no time to listen.
/// Hearing it twice does nothing.
async fn say_ready<P: std::future::Future<Output = ()>>(mut tell: impl FnMut() -> SendResult, pause: impl Fn() -> P) {
    while tell() == SendResult::Refused {
        pause().await;
    }
}

/// `drawer.exe --spotlight [--show | --show-history | --show-dictations | --show-convert]`:
/// runs the search window, hidden unless a flag says which mode to show, until the tray
/// closes it.
pub fn run(show: Option<Mode>) {
    if !super::find().is_null() {
        return; // already running
    }
    // The tray starts this once the files are moved. Before, some could be the
    // new ones and some the old.
    if crate::base::gate::here().is_ok_and(|dir| crate::base::gate::busy(&dir)) {
        crate::log!("search window: the saved items are being moved, so not now");
        return;
    }
    crate::settings::set(crate::settings::load());
    // What takes long to read (the installed apps) is ready by the first search.
    super::sources::registered().prepare_search();
    let mode = show.unwrap_or(Mode::Search);
    application().with_assets(crate::icons::Assets).run(move |cx| {
        init(cx);
        cx.on_window_closed(|cx, id| {
            if cx.try_global::<Current>().is_some_and(|shell| shell.1.window_id() == id) {
                super::edits::quit(cx);
            } else {
                crate::settings_ui::closed(id, cx);
            }
        }).detach();
        let mut asked = control::listen();
        super::watch_focus();
        let (w, h) = match mode {
            Mode::Search => (bar::WIDTH, bar::height(0, false)),
            Mode::History | Mode::Dictations => (WIDTH, HEIGHT),
            Mode::Convert => (WIDTH, convert::HEIGHT),
        };
        let start = size(px(w), px(h));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, start, cx))),
            titlebar: Some(TitlebarOptions { title: Some(super::TITLE.into()), appears_transparent: true, traffic_light_position: None }),
            kind: WindowKind::PopUp,
            // We show it ourselves (`super::show`), under the mouse.
            focus: false,
            show: false,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            // Every size it's given is drawn at once (`super::glide`). Without the
            // focus, or saving power, GPUI would leave out some of those frames.
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            ..Default::default()
        };
        let opening = open_window(options, cx, move |window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
            window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
            // A window opened hidden is created at Windows' default size
            // (CW_USEDEFAULT, most of the screen wide); GPUI only applies the
            // bounds asked for above when it activates the window itself.
            window.resize(start);
            cx.new(|cx| Shell::new(mode, window, cx))
        });
        cx.spawn(async move |cx| {
            // A request before the window is there would be dropped below.
            if let Err(e) = opening.await {
                super::edits::later(move || crate::log!("search window: could not open: {e:#}"));
                return;
            }
            if show.is_some() {
                // Once the window exists; it's made on this thread.
                for _ in 0..300 {
                    let found = !super::find().is_null();
                    // A tick more, for the resize asked for above.
                    cx.background_executor().timer(Duration::from_millis(10)).await;
                    if found {
                        let size = cx.update(|cx| cx.try_global::<Current>().and_then(|c| c.0.upgrade()).map(|s| s.read(cx).wanted(cx)));
                        if let Some(size) = size {
                            super::appear(size, cx.background_executor().clone()).await;
                            break;
                        }
                    }
                }
            }
            // On a worker: the tray may take a while to answer. The requests wait.
            let timer = cx.background_executor().clone();
            cx.background_executor().spawn(async move {
                say_ready(|| to_tray(&ToTray::WindowReady), || timer.timer(Duration::from_secs(1))).await;
            }).await;
            // The tray's shortcuts. The window shows after the mode switched,
            // outside the update: GPUI draws it as it shows.
            while let Some(request) = asked.next().await {
                let Some((shell, handle)) = cx.update(|cx| cx.try_global::<Current>().and_then(|c| Some((c.0.upgrade()?, c.1)))) else { continue };
                match request {
                    ToWindow::Settings(page) => cx.update(|cx| crate::settings_ui::open(page, cx)).await,
                    ToWindow::Changed(list) => {
                        let _ = handle.update(cx, |_, window, cx| shell.update(cx, |s, cx| s.changed(list, window, cx)));
                    }
                    ToWindow::Toggle(mode) => {
                        let show = handle.update(cx, |_, window, cx| shell.update(cx, |s, cx| s.asked(mode, window, cx).then(|| s.wanted(cx))));
                        if let Ok(Some(size)) = show {
                            super::appear(size, cx.background_executor().clone()).await;
                        }
                    }
                }
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{is_shown, say_ready, Filter, Mode, SendResult};
    use std::cell::Cell;

    /// The History's shortcut and that of its dictations, while the window shows.
    #[test]
    fn a_shortcut_hides_the_window_only_if_it_shows_that() {
        use Mode::*;
        for (on, filter, hides) in [
            (Search, Filter::All, vec![Search]),
            (Convert, Filter::Dictations, vec![Convert]),
            // As they open.
            (History, Filter::All, vec![History]),
            (Dictations, Filter::Dictations, vec![Dictations]),
            // The user went to another filter meanwhile.
            (History, Filter::Dictations, vec![Dictations]),
            (Dictations, Filter::Images, vec![History]),
            (Dictations, Filter::All, vec![History]),
        ] {
            assert!(on != History || Filter::of(on) == Filter::All);
            let now: Vec<Mode> = Mode::ALL.into_iter().filter(|m| is_shown(on, filter, *m)).collect();
            assert_eq!(now, hides, "{on:?} {filter:?}");
        }
    }

    #[test]
    fn a_busy_tray_is_told_again_that_the_window_is_ready() {
        use SendResult::*;
        for (answers, pauses) in [(&[Accepted][..], 0), (&[NotRunning], 0), (&[Refused, Refused, Accepted], 2), (&[Refused, NotRunning], 1)] {
            let (told, paused) = (Cell::new(0), Cell::new(0));
            let tell = || answers[told.replace(told.get() + 1)];
            let pause = || {
                paused.set(paused.get() + 1);
                std::future::ready(())
            };
            futures::executor::block_on(say_ready(tell, pause));
            assert_eq!((told.get(), paused.get()), (answers.len(), pauses), "{answers:?}");
        }
    }

    /// Reads the code: the window's thread waits for no tray and no log file.
    /// The one line that's written at once is from before there's a window.
    #[test]
    fn telling_the_tray_and_the_log_is_for_other_threads() {
        let code = include_str!("shell.rs").split("mod tests {").next().unwrap();
        let code = code.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(code.matches("to_tray(").count(), 1);
        let ready = code.find("to_tray(").unwrap();
        assert!(code[..ready].trim_end().ends_with("background_executor().spawn(async move { say_ready(||"));
        let direct = code.matches("log!(").count() - code.matches("edits::later(move || crate::log!(").count();
        assert_eq!(direct, 1);
    }

    /// Reads the code: the tray sends what the user asked for as soon as it
    /// hears this, so only the request loop says it, right before it starts.
    #[test]
    fn only_the_request_loop_says_that_the_window_is_ready() {
        let source = include_str!("shell.rs");
        let places = |what: &str| source.match_indices(what).map(|(at, _)| at).collect::<Vec<_>>();
        let said = places(concat!("ToTray::", "WindowReady"));
        let (opened, takes) = (places(concat!("opening", ".await")), places(concat!("asked", ".next().await")));
        assert_eq!((said.len(), opened.len(), takes.len()), (1, 1, 1));
        assert!(opened[0] < said[0] && said[0] < takes[0]);
        for other in [include_str!("mod.rs"), include_str!("bar.rs"), include_str!("control.rs")] {
            assert!(!other.contains(concat!("ToTray::", "WindowReady")));
        }
    }
}
