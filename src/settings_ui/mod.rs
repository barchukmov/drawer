//! drawer's settings window, built with GPUI and gpui-kit.
//!
//! Settings opens on demand in Search's GPUI process. Every change is saved to `drawer.ini` at once and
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

struct Current(Settings, Option<String>);
impl Global for Current {}

fn cfg(cx: &App) -> &Settings {
    &cx.global::<Current>().0
}

// A privacy switch needs acknowledgment from the capturing process. Other
// changes (including every keystroke in a text field) can reload asynchronously.
fn confirm_capture(enabled: bool) -> Option<String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let tray = crate::find_running();
    let mut reply = 0;
    let sent = !tray.is_null() && unsafe {
        SendMessageTimeoutW(tray, crate::WM_RELOAD_SETTINGS, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut reply)
    } != 0;
    if sent && reply == 1 + enabled as usize {
        None
    } else {
        Some("Saved, but clipboard recording could not be confirmed. Restart Drawer to apply the change.".into())
    }
}

fn commit<T>(cx: &mut App, change: impl FnOnce(&mut Settings) -> Result<T, String>) -> Option<T> {
    let result = match settings::edit(change) {
        Ok((settings, value)) => {
            let warning = if settings.clip_history != cfg(cx).clip_history || cx.global::<Current>().1.is_some() {
                confirm_capture(settings.clip_history)
            } else {
                tell_tray(crate::WM_RELOAD_SETTINGS, 0);
                None
            };
            cx.set_global(Current(settings, warning));
            Some(value)
        }
        Err(e) => {
            crate::log!("settings change failed: {e}");
            cx.global_mut::<Current>().1 = Some(format!("Change not saved. {e}"));
            None
        }
    };
    cx.refresh_windows();
    result
}

fn update(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    commit(cx, |s| Ok(f(s)));
}

/// The panel's state (page shown, its search), to bring a row into view.
struct Panel(Entity<SettingsState>, AnyWindowHandle);
impl Global for Panel {}

/// Scrolls to the row with this `SettingItem::id`, clearing a search that
/// hides it.
fn reveal(id: SharedString, cx: &mut App) {
    let state = cx.global::<Panel>().0.clone();
    state.update(cx, |s, cx| s.reveal_item(id, cx));
}

struct SettingsView {
    panel: Entity<SettingsState>,
    _keys: Subscription,
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        shortcuts::frame_starts(cx);
        let pages = [shortcuts::page(cx), search::page(cx), tools::clipboard(), tools::dictation(), tools::language(), tools::cleanup(), tools::ocr(), tools::open_here(), tools::zip(), tools::drawer()];
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(title_bar::title_bar(window, cx))
            .children(cx.global::<Current>().1.clone().map(|e| div().px_3().py_2().text_color(cx.theme().danger).child(e)))
            .child(div().flex_1().min_h_0().child(SettingsPanel::new("drawer-settings").state(&self.panel).sidebar_width(px(200.)).pages(pages)))
            // Last, so it paints once every row has been drawn.
            .child(shortcuts::watch_recording())
    }
}

/// The request loop waits for this task, so a second click focuses the
/// existing window even if the first click is still creating it.
pub fn open(cx: &mut App) -> Task<()> {
    if let Some(handle) = cx.try_global::<Panel>().map(|p| p.1) {
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        return Task::ready(());
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(920.), px(640.)), cx)),
        titlebar: Some(TitlebarOptions { title: None, appears_transparent: true, traffic_light_position: None }),
        ..Default::default()
    };
    let opening = open_window(options, cx, |window, cx| {
        window.set_window_title(crate::SETTINGS_TITLE);
        Theme::sync_system_appearance(Some(window), cx);
        window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
        cx.set_global(match settings::try_load() {
            Ok(s) => Current(s, None),
            Err(e) => Current(Settings { clip_history: false, ..Settings::default() }, Some(format!("{e} Showing defaults. Recording state unknown."))),
        });
        let keys = shortcuts::init(window.window_handle().window_id(), cx);
        search::init(cx);
        let panel = cx.new(|cx| SettingsState::new(window, cx));
        cx.set_global(Panel(panel.clone(), window.window_handle()));
        cx.new(|cx| {
            cx.observe_window_activation(window, |_, window, cx| {
                if !window.is_window_active() {
                    shortcuts::stop(window, cx);
                }
            })
            .detach();
            SettingsView { panel, _keys: keys }
        })
    });
    cx.spawn(async move |_| {
        if let Err(e) = opening.await {
            crate::log!("Could not open Settings: {e}");
        }
    })
}

pub fn closed(id: WindowId, cx: &mut App) {
    if cx.try_global::<Panel>().is_some_and(|p| p.1.window_id() == id) {
        shortcuts::window_closed(cx);
        search::closed(cx);
        cx.remove_global::<Panel>();
        cx.remove_global::<Current>();
    }
}
