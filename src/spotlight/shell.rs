//! The search window: one window, four modes. Search finds apps, files and
//! actions; Clipboard is the clipboard history; Dictation what was dictated; Convert makes other files of files. Each mode is its own pane
//! (`bar::Bar`, `clipboard::window::Clipboard`) drawn with the same parts
//! (`chrome`); the shell holds the one that shows, gives it the keys and
//! tells it when the window opens and closes.
//!
//! Switching modes redraws the same window, so nothing blinks: no window
//! hides while another one shows.

use super::bar::{self, Bar};
use super::chrome::{HEIGHT, WIDTH};
use super::control::{self, Mode};
use super::convert::{self, Convert};
use crate::base::messages::{to_tray, List, SendResult, ToTray, ToWindow};
use crate::clipboard::window::Clipboard;
use crate::dictation::window::Dictation;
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

pub struct Shell {
    mode: Mode,
    search: Entity<Bar>,
    clip: Entity<Clipboard>,
    dictation: Entity<Dictation>,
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

/// From Search: shows Convert with this file ticked.
pub fn convert_file(file: std::path::PathBuf, window: &mut Window, cx: &mut App) {
    if let Some(shell) = cx.try_global::<Current>().and_then(|c| c.0.upgrade()) {
        shell.read(cx).convert.clone().update(cx, |c, _| c.give(file));
        switch_to(Mode::Convert, window, cx);
    }
}

impl Shell {
    fn new(mode: Mode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.set_global(Current(cx.weak_entity(), window.window_handle()));
        let search = cx.new(|cx| Bar::new(window, cx));
        let clip = cx.new(|cx| Clipboard::new(window, cx));
        let dictation = cx.new(|cx| Dictation::new(window, cx));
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
                let s = shell.read(cx);
                let (mode, search, clip, dictation, convert) = (s.mode, s.search.clone(), s.clip.clone(), s.dictation.clone(), s.convert.clone());
                match mode {
                    Mode::Search => search.update(cx, |b, cx| b.on_key(&ev.keystroke, window, cx)),
                    Mode::Clipboard => clip.update(cx, |c, cx| c.on_key(&ev.keystroke, window, cx)),
                    Mode::Dictation => dictation.update(cx, |d, cx| d.on_key(&ev.keystroke, window, cx)),
                    Mode::Convert => convert.update(cx, |c, cx| c.on_key(&ev.keystroke, window, cx)),
                }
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
        Shell { mode, search, clip, dictation, convert, fitting: None, _subs: subs }
    }

    /// Gets out of the way.
    fn left(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        next_session();
        self.search.update(cx, |b, cx| b.closed(window, cx));
        self.clip.update(cx, |c, _| c.closed());
        self.dictation.update(cx, |d, _| d.closed());
        if self.mode == Mode::Convert {
            self.convert.update(cx, |c, cx| c.closed(cx));
        }
        super::hide();
    }

    fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        next_session();
        match self.mode {
            Mode::Search => self.search.update(cx, |b, cx| b.opened(window, cx)),
            Mode::Clipboard => self.clip.update(cx, |c, cx| c.opened(window, cx)),
            Mode::Dictation => self.dictation.update(cx, |d, cx| d.opened(window, cx)),
            Mode::Convert => self.convert.update(cx, |c, cx| c.opened(window, cx)),
        }
    }

    fn switch(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if mode == self.mode {
            return;
        }
        crate::log!("search window: {:?} → {mode:?}", self.mode);
        match self.mode {
            Mode::Search => self.search.update(cx, |b, cx| b.closed(window, cx)),
            Mode::Clipboard => self.clip.update(cx, |c, _| c.closed()),
            Mode::Dictation => self.dictation.update(cx, |d, _| d.closed()),
            Mode::Convert => self.convert.update(cx, |c, cx| c.closed(cx)),
        }
        self.mode = mode;
        if window.is_window_active() {
            self.opened(window, cx); // else when the window activates
        }
        self.fit(cx);
        cx.notify();
    }

    /// The tray changed a list. One that doesn't show is read when it does.
    fn changed(&mut self, list: List, cx: &mut Context<Self>) {
        match (list, self.mode) {
            (List::Clipboard, Mode::Clipboard) => self.clip.update(cx, |c, cx| c.changed(cx)),
            (List::Dictations, Mode::Dictation) => self.dictation.update(cx, |d, cx| d.changed(cx)),
            _ => {}
        }
    }

    /// The window's size in this mode, for what it shows now.
    fn wanted(&self, cx: &App) -> (f32, f32) {
        match self.mode {
            Mode::Search => self.search.read(cx).size(),
            Mode::Clipboard | Mode::Dictation => (WIDTH, HEIGHT),
            Mode::Convert => (WIDTH, convert::HEIGHT),
        }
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
        crate::log!("search window asked for {mode:?}: showing {:?}", shown.then_some(self.mode));
        if shown && mode == self.mode {
            super::hide();
            return false;
        }
        self.switch(mode, window, cx);
        if !shown {
            self.fitting = None; // it shows at its size
        }
        !shown
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(match self.mode {
            Mode::Search => self.search.clone().into_any_element(),
            Mode::Clipboard => self.clip.clone().into_any_element(),
            Mode::Dictation => self.dictation.clone().into_any_element(),
            Mode::Convert => self.convert.clone().into_any_element(),
        })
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

/// `drawer.exe --spotlight [--show | --show-clipboard | --show-dictation]`:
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
    // Read the installed apps now, so they're ready by the first search.
    super::sources::apps::prewarm();
    let mode = show.unwrap_or(Mode::Search);
    application().with_assets(crate::icons::Assets).run(move |cx| {
        init(cx);
        cx.on_window_closed(|cx, id| {
            if cx.try_global::<Current>().is_some_and(|shell| shell.1.window_id() == id) {
                // The last letters typed in Settings.
                crate::features::saved::finish();
                cx.quit();
            } else {
                crate::settings_ui::closed(id, cx);
            }
        }).detach();
        let mut asked = control::listen();
        super::watch_focus();
        let (w, h) = match mode {
            Mode::Search => (bar::WIDTH, bar::height(0, false)),
            Mode::Clipboard | Mode::Dictation => (WIDTH, HEIGHT),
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
                crate::log!("search window: could not open: {e:#}");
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
            let timer = cx.background_executor().clone();
            say_ready(|| to_tray(&ToTray::WindowReady), || timer.timer(Duration::from_secs(1))).await;
            // The tray's shortcuts. The window shows after the mode switched,
            // outside the update: GPUI draws it as it shows.
            while let Some(request) = asked.next().await {
                let Some((shell, handle)) = cx.update(|cx| cx.try_global::<Current>().and_then(|c| Some((c.0.upgrade()?, c.1)))) else { continue };
                match request {
                    ToWindow::Settings(page) => cx.update(|cx| crate::settings_ui::open(page, cx)).await,
                    ToWindow::Changed(list) => {
                        let _ = handle.update(cx, |_, window, cx| {
                            // Else it's read when the window activates.
                            if window.is_window_active() {
                                shell.update(cx, |s, cx| s.changed(list, cx));
                            }
                        });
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
    use super::{say_ready, SendResult};
    use std::cell::Cell;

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
