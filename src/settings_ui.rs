//! drawer's settings window, built with GPUI and gpui-kit.
//!
//! It runs in its own process (`drawer.exe --settings-ui`), started by the
//! tray, so GPUI's event loop never mixes with the tray's clipboard and
//! hotkey message pumping. Every change is saved to `drawer.ini` at once and
//! the tray is told to reload it, so it applies immediately. While a shortcut
//! box is recording, the tray's shortcuts are paused so the keys reach us.

use crate::settings::{self, Engine, Hotkey, Secret, Settings};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Theme, WindowExt as _,
    button::Button,
    h_flex, v_flex,
    input::{Input, InputEvent, InputState},
    notification::Notification,
    setting::{NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage, Settings as SettingsPanel},
};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::base::StyledExt as _;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// The shortcut box that is recording, or -1. While one is, the tray's
/// shortcuts are paused.
static RECORDING: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

fn tell_tray(msg: u32, wp: usize) {
    let h = crate::find_running();
    if !h.is_null() {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h, msg, wp, 0) };
    }
}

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
}

fn icon(name: &str) -> Icon {
    Icon::default().path(format!("icons/{name}.svg"))
}

// ------------------------------------------------------------ fields ----

type Get<T> = fn(&Settings) -> T;
type Set<T> = fn(&mut Settings, T);

fn text_field(title: &str, get: Get<String>, set: Set<String>) -> SettingItem {
    SettingItem::new(
        title.to_string(),
        SettingField::input(move |cx| get(cfg(cx)).into(), move |v: SharedString, cx| update(cx, |s| set(s, v.trim().to_string()))),
    )
}

fn number_field(title: &str, max: f64, get: Get<u64>, set: Set<u64>) -> SettingItem {
    SettingItem::new(
        title.to_string(),
        SettingField::number_input(
            NumberFieldOptions { min: 0., max, step: if max > 1000. { 50. } else { 1. } },
            move |cx| get(cfg(cx)) as f64,
            move |v, cx| update(cx, |s| set(s, v.max(0.).round() as u64)),
        ),
    )
}

/// An input bound to a setting, kept per page/group/item so typing isn't reset.
fn bound_input(key: String, value: String, masked: bool, set: Set<String>, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let state = window.use_keyed_state(SharedString::from(key), cx, move |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx).masked(masked).default_value(value));
        let sub = cx.subscribe(&input, move |_, input, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                let v = input.read(cx).value().trim().to_string();
                update(cx, |s| set(s, v));
            }
        });
        (input, sub)
    });
    state.read(cx).0.clone()
}

/// An API key: masked, with a reveal toggle.
fn secret_field(title: &'static str, get: fn(&Settings) -> &Secret, set: Set<String>) -> SettingItem {
    SettingItem::new(
        title,
        SettingField::render(move |opt, window, cx| {
            let key = format!("secret-{}-{}-{}", opt.page_ix(), opt.group_ix(), opt.item_ix());
            let input = bound_input(key, get(cfg(cx)).0.clone(), true, set, window, cx);
            Input::new(&input).mask_toggle().w_80()
        }),
    )
}

/// A file path with a Browse button (native open dialog).
fn path_field(title: &'static str, get: Get<String>, set: Set<String>) -> SettingItem {
    SettingItem::new(
        title,
        SettingField::render(move |opt, window, cx| {
            let key = format!("path-{}-{}-{}", opt.page_ix(), opt.group_ix(), opt.item_ix());
            let input = bound_input(key, get(cfg(cx)), false, set, window, cx);
            let target = input.clone();
            h_flex().gap_2().child(Input::new(&input).w_80()).child(Button::new(SharedString::from(format!("browse-{title}"))).outline().label("Browse…").on_click(
                move |_, window, cx| {
                    let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
                    let target = target.clone();
                    window
                        .spawn(cx, async move |cx| {
                            if let Ok(Ok(Some(paths))) = rx.await {
                                if let Some(p) = paths.first() {
                                    let p = p.display().to_string();
                                    let _ = cx.update(|window, cx| {
                                        // set_value doesn't emit Change, so store it ourselves
                                        target.update(cx, |st, cx| st.set_value(p.clone(), window, cx));
                                        update(cx, |s| set(s, p));
                                    });
                                }
                            }
                        })
                        .detach();
                },
            ))
        }),
    )
}

// ------------------------------------------------- shortcut recorder ----

/// Maps a GPUI key name to a Windows virtual key.
fn vk_for(key: &str) -> Option<u32> {
    let k = key.to_ascii_lowercase();
    if k.len() == 1 {
        let c = k.chars().next()?;
        if c.is_ascii_alphanumeric() {
            return Some(c.to_ascii_uppercase() as u32);
        }
        let scan = unsafe { VkKeyScanW(c as u16) };
        return (scan != -1).then_some((scan & 0xFF) as u32);
    }
    if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)) {
        return Some(VK_F1 as u32 + n - 1);
    }
    Some(match k.as_str() {
        "space" => VK_SPACE,
        "tab" => VK_TAB,
        "enter" => VK_RETURN,
        "insert" => VK_INSERT,
        "delete" => VK_DELETE,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "pause" => VK_PAUSE,
        _ => return None,
    } as u32)
}

/// Checks a shortcut against drawer's other shortcuts and other apps.
/// (drawer's own shortcuts are unregistered while this window is open.)
fn check_hotkey(h: Hotkey, id: usize, s: &Settings) -> Result<(), String> {
    if h.vk == 0 {
        return Ok(());
    }
    if let Some((_, _, name)) = crate::hotkey_list(s).iter().enumerate().find(|(i, (_, k, _))| *i != id && *k == h).map(|(_, x)| *x) {
        return Err(format!("{} is already used for {name}.", settings::describe(h)));
    }
    unsafe {
        if RegisterHotKey(std::ptr::null_mut(), 0xBFFF, h.mods | MOD_NOREPEAT, h.vk) == 0 {
            return Err(format!("{} is already used by another app.", settings::describe(h)));
        }
        UnregisterHotKey(std::ptr::null_mut(), 0xBFFF);
    }
    Ok(())
}

fn set_hotkey(s: &mut Settings, id: usize, h: Hotkey) {
    let slot = match id {
        0 => &mut s.lang,
        1 => &mut s.caps,
        2 => &mut s.clean,
        3 => &mut s.ocr,
        4 => &mut s.ocr_clean,
        5 => &mut s.terminal,
        6 => &mut s.everything,
        7 => &mut s.zip,
        _ => &mut s.spotlight,
    };
    *slot = h;
}

/// Click, then press the keys. Backspace / Delete turns it off, Esc cancels.
fn hotkey_field(id: usize, description: &'static str) -> SettingItem {
    let title = crate::hotkey_list(&Settings::default())[id].2;
    SettingItem::new(
        title,
        SettingField::render(move |_, window, cx| {
            let focus = window.use_keyed_state(SharedString::from(format!("hotkey-focus-{id}")), cx, |_, cx| cx.focus_handle()).read(cx).clone();
            let recording = focus.is_focused(window);
            // Focus changes re-render us: pause the tray's shortcuts while
            // this box records, resume when it loses focus for any reason.
            use std::sync::atomic::Ordering::SeqCst;
            let me = id as i32;
            if recording && RECORDING.swap(me, SeqCst) != me {
                tell_tray(crate::WM_PAUSE_HOTKEYS, 1);
            } else if !recording && RECORDING.compare_exchange(me, -1, SeqCst, SeqCst).is_ok() {
                tell_tray(crate::WM_PAUSE_HOTKEYS, 0);
            }
            let current = crate::hotkey_list(cfg(cx))[id].1;
            let theme = cx.theme();
            let label = if recording { "Press a shortcut…".to_string() } else { settings::describe(current) };
            div()
                .id(SharedString::from(format!("hotkey-{id}")))
                .track_focus(&focus)
                .w_64()
                .h_8()
                .px_3()
                .flex()
                .items_center()
                .rounded(theme.radius)
                .border_1()
                .border_color(if recording { theme.ring } else { theme.input })
                .bg(theme.background)
                .text_sm()
                .when(recording, |d| d.text_color(theme.muted_foreground))
                .cursor_pointer()
                .child(label)
                .on_click({
                    let focus = focus.clone();
                    move |_, window, cx| window.focus(&focus, cx)
                })
                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                    let ks = &ev.keystroke;
                    let m = &ks.modifiers;
                    cx.stop_propagation();
                    if matches!(ks.key.as_str(), "control" | "alt" | "shift" | "platform" | "function" | "capslock") {
                        return;
                    }
                    let plain = !(m.control || m.alt || m.shift || m.platform);
                    if plain && ks.key == "escape" {
                        window.blur(cx);
                        return;
                    }
                    let h = if plain && matches!(ks.key.as_str(), "backspace" | "delete") {
                        Hotkey { mods: 0, vk: 0 }
                    } else {
                        let Some(vk) = vk_for(&ks.key) else { return };
                        let mut mods = 0;
                        if m.control { mods |= MOD_CONTROL; }
                        if m.alt { mods |= MOD_ALT; }
                        if m.shift { mods |= MOD_SHIFT; }
                        if m.platform { mods |= MOD_WIN; }
                        if mods == 0 && !(VK_F1 as u32..=VK_F24 as u32).contains(&vk) {
                            window.push_notification(Notification::warning("Add Ctrl, Alt, Shift or Win to the key."), cx);
                            return;
                        }
                        Hotkey { mods, vk }
                    };
                    match check_hotkey(h, id, cfg(cx)) {
                        Ok(()) => {
                            update(cx, |s| set_hotkey(s, id, h));
                            window.blur(cx);
                        }
                        Err(e) => window.push_notification(Notification::error(e), cx),
                    }
                })
        }),
    )
    .description(description)
}

// ------------------------------------------------------------- pages ----

fn pages(cx: &App) -> Vec<SettingPage> {
    let used = crate::ocr::used_this_month();
    let limit = cfg(cx).vision_limit;
    vec![
        SettingPage::new("Shortcuts").icon(icon("keyboard")).description("Click a shortcut and press the new keys. Backspace turns it off.").groups([
            SettingGroup::new().title("Text").items([
                hotkey_field(0, "Retype the selection on the other layout (Hebrew ⇄ English)"),
                hotkey_field(1, "Retype the selection with Caps Lock flipped"),
                hotkey_field(2, "Clean up the selected text in place"),
            ]),
            SettingGroup::new().title("Screen text").items([
                hotkey_field(3, "Snip a region; its text goes to the clipboard"),
                hotkey_field(4, "Snip, read and clean up the text"),
            ]),
            SettingGroup::new().title("Explorer").items([
                hotkey_field(5, "Windows Terminal in the active Explorer folder"),
                hotkey_field(6, "Open or focus Everything"),
                hotkey_field(7, "Extract selected archives / zip selected folders with 7-Zip"),
            ]),
            SettingGroup::new().title("Search").items([hotkey_field(8, "Show or hide the search bar")]),
        ]),
        SettingPage::new("OCR").icon(icon("scan-text")).description("Google Cloud Vision reads typed and handwritten text.").groups([
            SettingGroup::new().title("Google Cloud Vision").items([
                secret_field("API key", |s| &s.vision_key, |s, v| s.vision_key = Secret(v))
                    .description("Cloud console → enable the Cloud Vision API → Credentials → API key."),
                text_field("Languages", |s| s.vision_langs.clone(), |s, v| s.vision_langs = v)
                    .description("Comma-separated hints, e.g. en,iw (Hebrew). Empty = detect."),
                number_field("Monthly limit", 1_000_000., |s| s.vision_limit as u64, |s, v| s.vision_limit = v as u32)
                    .description(format!("{used} of {limit} used this month. The first 1,000 images a month are free; Google bills after that.")),
            ]),
        ]),
        SettingPage::new("Cleanup").icon(icon("sparkles")).description("Fixes typos, punctuation and filler words.").groups([
            SettingGroup::new().items([SettingItem::new(
                "Engine",
                SettingField::dropdown(
                    vec![("auto".into(), "Auto".into()), ("fluid".into(), "Local model only".into()), ("cloud".into(), "Cloud only".into())],
                    |cx| cfg(cx).engine.name().into(),
                    |v: SharedString, cx| update(cx, |s| s.engine = Engine::ALL.into_iter().find(|e| e.name() == v.as_ref()).unwrap_or(Engine::Auto)),
                ),
            )
            .description("Auto uses the local model, but sends Hebrew to the cloud when a cloud key is set.")]),
            SettingGroup::new().title("Local model").description("llama.cpp's llama-server runs the model; Drawer starts it when needed.").items([
                path_field("llama-server.exe", |s| s.llama_server.clone(), |s, v| s.llama_server = v),
                path_field("Model (.gguf)", |s| s.fluid_model.clone(), |s, v| s.fluid_model = v),
                number_field("Unload after (minutes)", 1440., |s| s.fluid_idle_min as u64, |s, v| s.fluid_idle_min = v as u32)
                    .description("Frees the model's memory when idle. 0 = keep it loaded."),
            ]),
            SettingGroup::new().title("Cloud").items([
                secret_field("Gemini API key", |s| &s.gemini_key, |s, v| s.gemini_key = Secret(v)),
                text_field("Gemini model", |s| s.gemini_model.clone(), |s, v| s.gemini_model = v),
                secret_field("Anthropic API key", |s| &s.anthropic_key, |s, v| s.anthropic_key = Secret(v)),
                text_field("Claude model", |s| s.anthropic_model.clone(), |s, v| s.anthropic_model = v),
            ]),
        ]),
        SettingPage::new("Tools").icon(icon("wrench")).groups([SettingGroup::new().items([
            path_field("Everything", |s| s.everything_exe.clone(), |s, v| s.everything_exe = v),
            path_field("Everything CLI (es.exe)", |s| s.es_exe.clone(), |s, v| s.es_exe = v)
                .description("Used by the search bar. Empty = es.exe next to Everything.exe, or on PATH."),
            path_field("7-Zip (7zG.exe)", |s| s.seven_zip.clone(), |s, v| s.seven_zip = v),
            text_field("Apps that keep the terminal shortcut", |s| s.terminal_skip.clone(), |s, v| s.terminal_skip = v)
                .description("Comma-separated exe names, e.g. AfterFX.exe"),
        ])]),
        SettingPage::new("Timing").icon(icon("timer")).description("How long Drawer waits for apps to copy and paste.").groups([SettingGroup::new().items([
            number_field("Copy timeout (ms)", 5000., |s| s.copy_ms, |s, v| s.copy_ms = v),
            number_field("Wait for app before paste, max (ms)", 5000., |s| s.ready_ms, |s, v| s.ready_ms = v),
            number_field("Wait after paste if read early (ms)", 5000., |s| s.post_ms, |s, v| s.post_ms = v),
            SettingItem::new("Check the clipboard right before pasting", SettingField::switch(|cx| cfg(cx).clipboard_check, |v, cx| update(cx, |s| s.clipboard_check = v))),
            SettingItem::render(|_, _, _| {
                h_flex().justify_end().child(Button::new("calibrate").label("Calibrate timings…").on_click(|_, window, _| {
                    // The tray runs it against the app that gets focus next.
                    let h = crate::find_running();
                    if !h.is_null() {
                        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h, crate::WM_CALIBRATE, 0, 0) };
                    }
                    window.remove_window();
                }))
            }),
        ])]),
    ]
}

struct SettingsView;

/// The same logo as the tray and exe icon (assets/logo.png, made from
/// `ui::logo_pixels` by the `write_logo_assets` test).
static LOGO: std::sync::LazyLock<std::sync::Arc<Image>> =
    std::sync::LazyLock::new(|| std::sync::Arc::new(Image::from_bytes(ImageFormat::Png, include_bytes!("../assets/logo.png").to_vec())));

// The title bar, built the way Zed builds its Windows one
// (zed: crates/platform_title_bar): the system caption is hidden
// (`appears_transparent`), and every part we draw is tagged with a
// `WindowControlArea`, so Windows itself still drags, double-click maximizes,
// snaps, shows the system menu on right click, and pops Snap Layouts over
// the maximize button. The buttons use Windows' own icon font.

/// Zed's Windows title bar height.
const TITLE_BAR_HEIGHT: Pixels = px(32.);

/// Segoe Fluent Icons on Windows 11 (build 22000+), Segoe MDL2 Assets on 10.
fn caption_font() -> &'static str {
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
    }
    static FONT: std::sync::OnceLock<&str> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        let mut v: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
        v.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
        let ok = unsafe { RtlGetVersion(&mut v) } == 0;
        if ok && v.dwBuildNumber >= 22000 { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" }
    })
}

#[derive(Clone, Copy)]
enum Caption {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl Caption {
    fn render(self, cx: &App) -> impl IntoElement {
        let (id, glyph, area) = match self {
            Self::Minimize => ("minimize", "\u{e921}", WindowControlArea::Min),
            Self::Maximize => ("maximize", "\u{e922}", WindowControlArea::Max),
            Self::Restore => ("restore", "\u{e923}", WindowControlArea::Max),
            Self::Close => ("close", "\u{e8bb}", WindowControlArea::Close),
        };
        let (hover_bg, hover_fg, active_bg, active_fg) = match self {
            Self::Close => {
                // Windows' own close red.
                let red: Hsla = rgb(0xE81120).into();
                (red, white(), red.opacity(0.8), white().opacity(0.8))
            }
            _ => (cx.theme().secondary_hover, cx.theme().foreground, cx.theme().secondary_active, cx.theme().foreground),
        };
        h_flex()
            .id(id)
            .justify_center()
            .items_center()
            .occlude()
            .w(px(36.))
            .h_full()
            .text_size(px(10.))
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .active(move |s| s.bg(active_bg).text_color(active_fg))
            .window_control_area(area)
            .child(glyph)
    }
}

fn title_bar(window: &Window, cx: &App) -> impl IntoElement {
    let fg = if window.is_window_active() { cx.theme().foreground } else { cx.theme().muted_foreground };
    h_flex()
        .id("title-bar")
        .window_control_area(WindowControlArea::Drag)
        .flex_shrink_0()
        .w_full()
        .h(TITLE_BAR_HEIGHT)
        .justify_between()
        .items_center()
        // Same colour as the window and no rule under it, so the bar reads as
        // part of the page rather than a strip on top of it.
        .bg(cx.theme().background)
        .text_color(fg)
        .child(
            h_flex()
                .pl_3()
                .gap_2()
                .items_center()
                .child(img(LOGO.clone()).size(px(16.)))
                .child(div().text_xs().font_semibold().child("Drawer"))
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child("Settings")),
        )
        .child(
            h_flex()
                .h_full()
                .font_family(caption_font())
                .child(Caption::Minimize.render(cx))
                .child(if window.is_maximized() { Caption::Restore } else { Caption::Maximize }.render(cx))
                .child(Caption::Close.render(cx)),
        )
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(title_bar(window, cx))
            .child(div().flex_1().min_h_0().child(SettingsPanel::new("drawer-settings").sidebar_width(px(200.)).pages(pages(cx))))
    }
}

pub fn run() {
    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        cx.set_global(Current(settings::load()));
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(920.), px(640.)), cx)),
            // Hide the system caption; `title_bar` draws ours (see above).
            titlebar: Some(TitlebarOptions { title: None, appears_transparent: true, traffic_light_position: None }),
            ..Default::default()
        };
        open_window(options, cx, |window, cx| {
            // The tray finds this window by its title (to focus or close it).
            window.set_window_title(crate::SETTINGS_TITLE);
            // Light or dark, following Windows, live.
            Theme::sync_system_appearance(Some(window), cx);
            window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
            cx.new(|_| SettingsView)
        })
        .detach_and_log_err(cx);
    });
}
