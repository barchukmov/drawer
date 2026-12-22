//! drawer's settings window, built with GPUI and gpui-kit.
//!
//! It runs in its own process (`drawer.exe --settings-ui`), started by the
//! tray, so GPUI's event loop never mixes with the tray's clipboard and
//! hotkey message pumping. Every change is saved to `drawer.ini` at once and
//! the tray is told to reload it, so it applies immediately. While a shortcut
//! box is recording, the tray's shortcuts are paused so the keys reach us.
//!
//! One page per tool (`tools`), plus `shortcuts` and `search`. Every text in
//! the window is a title, or the label or value of a control: nothing here
//! explains. A control that needs explaining needs a better label.

mod fields;
mod picker;
mod rows;
mod search;
mod shortcuts;
mod title_bar;
mod tools;

use crate::settings::{self, Settings};
use crate::tell_tray;
use gpui_kit::component::{
    setting::{Settings as SettingsPanel, SettingsState},
    v_flex, ActiveTheme as _, Theme,
};
use gpui_kit::*;

struct Current(Settings);
impl Global for Current {}

fn cfg(cx: &App) -> &Settings {
    &cx.global::<Current>().0
}

/// Applies a change and saves it right away. The change goes onto a fresh
/// read of drawer.ini, so edits made elsewhere meanwhile aren't overwritten.
fn update(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    let mut s = settings::load();
    f(&mut s);
    if let Err(e) = settings::save(&s) {
        crate::log!("saving settings failed: {e}");
    }
    cx.set_global(Current(s));
    tell_tray(crate::WM_RELOAD_SETTINGS, 0);
    cx.refresh_windows();
}

/// The panel's state (page shown, its search), to bring a row into view.
struct Panel(Entity<SettingsState>);
impl Global for Panel {}

/// Scrolls to the row with this `SettingItem::id`, clearing a search that
/// hides it.
fn reveal(id: SharedString, cx: &mut App) {
    let state = cx.global::<Panel>().0.clone();
    state.update(cx, |s, cx| s.reveal_item(id, cx));
}

struct SettingsView {
    panel: Entity<SettingsState>,
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        shortcuts::frame_starts(cx);
        let pages = [shortcuts::page(cx), search::page(cx), tools::clipboard(), tools::dictation(), tools::language(), tools::cleanup(), tools::ocr(), tools::open_here(), tools::zip(), tools::drawer()];
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(title_bar::title_bar(window, cx))
            .child(div().flex_1().min_h_0().child(SettingsPanel::new("drawer-settings").state(&self.panel).sidebar_width(px(200.)).pages(pages)))
            // Last, so it paints once every row has been drawn.
            .child(shortcuts::watch_recording())
    }
}

pub fn run() {
    // Read the installed apps now, so they're ready by the first pick.
    crate::spotlight::sources::apps::prewarm();
    application().with_assets(crate::icons::Assets).run(|cx| {
        init(cx);
        cx.set_global(Current(settings::load()));
        shortcuts::init(cx);
        search::init(cx);
        cx.on_window_closed(|cx, _| {
            shortcuts::window_closed(cx);
            cx.quit();
        })
        .detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(920.), px(640.)), cx)),
            // Hide the system caption; `title_bar` draws ours.
            titlebar: Some(TitlebarOptions { title: None, appears_transparent: true, traffic_light_position: None }),
            ..Default::default()
        };
        open_window(options, cx, |window, cx| {
            // The tray finds this window by its title (to focus or close it).
            window.set_window_title(crate::SETTINGS_TITLE);
            // Light or dark, following Windows, live.
            Theme::sync_system_appearance(Some(window), cx);
            window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
            let panel = cx.new(|cx| SettingsState::new(window, cx));
            cx.set_global(Panel(panel.clone()));
            cx.new(|cx| {
                // In another window the keys aren't ours: stop recording.
                cx.observe_window_activation(window, |_, window, cx| {
                    if !window.is_window_active() {
                        shortcuts::stop(window, cx);
                    }
                })
                .detach();
                SettingsView { panel }
            })
        })
        .detach_and_log_err(cx);
    });
}
