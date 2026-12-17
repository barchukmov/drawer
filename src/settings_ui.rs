//! drawer's settings window, built with GPUI and gpui-kit.
//!
//! It runs in its own process (`drawer.exe --settings-ui`), started by the
//! tray, so GPUI's event loop never mixes with the tray's clipboard and
//! hotkey message pumping. Every change is saved to `drawer.ini` at once and
//! the tray is told to reload it, so it applies immediately. While a shortcut
//! box is recording, the tray's shortcuts are paused so the keys reach us.

use crate::settings::{self, Engine, Hotkey, Secret, Settings};
use gpui_kit::component::{
    ActiveTheme as _, Theme, WindowExt as _,
    button::{Button, ButtonVariants as _},
    Disableable as _, Sizable as _,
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

use crate::icons::icon;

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
        8 => &mut s.spotlight,
        _ => &mut s.zed,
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

// ------------------------------------------------------- search page ----

use crate::spotlight::{bias, history};

/// Saves a change to the bias list and redraws; a failure is logged and shown.
fn change(window: &mut Window, cx: &mut App, f: impl FnOnce(&mut bias::Bias)) {
    if let Err(e) = bias::update(f) {
        crate::log!("search bias: {e}");
        window.push_notification(Notification::error(e), cx);
    }
    window.refresh();
}

/// A pin being dragged: its place in the list.
#[derive(Clone)]
struct DragPin(usize, SharedString);

impl Render for DragPin {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().px_3().py_1().rounded(cx.theme().radius).border_1().border_color(cx.theme().ring).bg(cx.theme().background).text_sm().child(self.1.clone())
    }
}

/// A small icon-only button.
fn tool(id: String, name: &str, tip: &str) -> Button {
    Button::new(SharedString::from(id)).ghost().small().icon(icon(name)).tooltip(tip.to_string())
}

/// A list row: title, a muted line under it, optional tags, buttons at the end.
fn list_row(title: String, sub: String, tags: Vec<String>, buttons: Vec<Button>) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().text_sm().truncate().child(title))
                .when(!sub.is_empty(), |d| d.child(div().text_xs().truncate().text_color(gpui::hsla(0., 0., 0.5, 1.)).child(sub)))
                .when(!tags.is_empty(), |d| {
                    d.child(h_flex().gap_1().flex_wrap().children(tags.into_iter().map(|t| {
                        div().px_1p5().rounded_sm().bg(gpui::hsla(0., 0., 0.5, 0.2)).text_xs().child(t)
                    })))
                }),
        )
        .children(buttons)
}

fn empty_note(text: &'static str) -> SettingItem {
    SettingItem::render(move |_, _, cx| div().text_sm().text_color(cx.theme().muted_foreground).child(text))
}

/// The folder picker (native dialog); `add` gets the chosen folder.
fn pick_folder(window: &mut Window, cx: &mut App, add: fn(&mut bias::Bias, &str)) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
    window
        .spawn(cx, async move |cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.first() {
                    let p = p.display().to_string();
                    let _ = cx.update(|window, cx| change(window, cx, |b| add(b, &p)));
                }
            }
        })
        .detach();
}

fn add_favorite(b: &mut bias::Bias, p: &str) {
    if !b.is_favorite_folder(p) {
        b.toggle_favorite_folder(p);
    }
}

/// The "Search" page: the bias list, as the search bar and this page edit it.
fn search_page() -> SettingPage {
    let b = bias::current();

    let pinned: Vec<SettingItem> = if b.pinned.is_empty() {
        vec![empty_note("Nothing pinned yet. Select a result in the search bar and press Ctrl+P.")]
    } else {
        let last = b.pinned.len() - 1;
        b.pinned
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let (title, id, sub) = (p.title.clone(), p.id.clone(), p.id.clone());
                let tags: Vec<String> = b.nicks_of(&p.id).map(str::to_string).collect();
                SettingItem::render(move |_, _, _| {
                    let row = list_row(
                        format!("{}. {}", i + 1, title),
                        sub.clone(),
                        tags.clone(),
                        vec![
                            tool(format!("pin-up-{id}"), "arrow-up", "Move up").disabled(i == 0).on_click(move |_, w, cx| change(w, cx, |b| b.move_pin(i, i - 1))),
                            tool(format!("pin-down-{id}"), "arrow-down", "Move down").disabled(i == last).on_click(move |_, w, cx| change(w, cx, |b| b.move_pin(i, i + 1))),
                            tool(format!("pin-off-{id}"), "pin-off", "Unpin").on_click({
                                let item = bias::current().pinned.get(i).cloned();
                                move |_, w, cx| {
                                    if let Some(item) = item.clone() {
                                        change(w, cx, |b| b.toggle_pin(item));
                                    }
                                }
                            }),
                        ],
                    );
                    div()
                        .id(SharedString::from(format!("pin-row-{id}")))
                        .w_full()
                        .on_drag(DragPin(i, SharedString::from(title.clone())), |d, _, _, cx| cx.new(|_| d.clone()))
                        .on_drop(move |d: &DragPin, w, cx| {
                            let from = d.0;
                            change(w, cx, |b| b.move_pin(from, i));
                        })
                        .child(row)
                })
            })
            .collect()
    };

    let nicks: Vec<SettingItem> = if b.nicks.is_empty() {
        vec![empty_note("No nicknames yet. Select a result in the search bar and press Ctrl+N.")]
    } else {
        b.nicks
            .iter()
            .map(|n| {
                let (nick, title, id) = (n.nick.clone(), n.item.title.clone(), n.item.id.clone());
                SettingItem::render(move |_, _, _| {
                    let nick2 = nick.clone();
                    list_row(
                        format!("{nick} \u{2192} {title}"),
                        id.clone(),
                        vec![],
                        vec![tool(format!("nick-rm-{nick}"), "x", "Remove nickname").on_click(move |_, w, cx| change(w, cx, |b| b.remove_nick(&nick2)))],
                    )
                })
            })
            .collect()
    };

    let folder_rows = |list: &[String], prefix: &'static str, remove: fn(&mut bias::Bias, usize)| -> Vec<SettingItem> {
        list.iter()
            .enumerate()
            .map(|(i, f)| {
                let f = f.clone();
                SettingItem::render(move |_, _, _| {
                    list_row(f.clone(), String::new(), vec![], vec![tool(format!("{prefix}-{i}-{f}"), "x", "Remove").on_click(move |_, w, cx| change(w, cx, |b| remove(b, i)))])
                })
            })
            .collect()
    };

    let mut favorites = folder_rows(&b.favorite_folders, "fav-rm", |b, i| {
        if i < b.favorite_folders.len() {
            b.favorite_folders.remove(i);
        }
    });
    if favorites.is_empty() {
        favorites.push(empty_note("No favorite folders. Results inside them rise."));
    }
    favorites.push(SettingItem::render(|_, _, _| {
        h_flex().justify_end().child(Button::new("fav-add").outline().icon(icon("folder-plus")).label("Add folder\u{2026}").on_click(|_, w, cx| pick_folder(w, cx, add_favorite)))
    }));

    let mut buried = folder_rows(&b.buried_folders, "bury-rm", |b, i| {
        if i < b.buried_folders.len() {
            b.buried_folders.remove(i);
        }
    });
    if buried.is_empty() {
        buried.push(empty_note("No folders pushed down."));
    }
    buried.push(SettingItem::render(|_, window, cx| {
        let input = window.use_keyed_state(SharedString::from("bury-pattern"), cx, |window, cx| cx.new(|cx| InputState::new(window, cx).placeholder("node_modules or %TEMP%"))).read(cx).clone();
        let field = input.clone();
        h_flex()
            .gap_2()
            .justify_end()
            .child(Input::new(&input).w_64())
            .child(Button::new("bury-add-text").outline().label("Add").on_click(move |_, w, cx| {
                let v = field.read(cx).value().trim().to_string();
                if !v.is_empty() {
                    field.update(cx, |st, cx| st.set_value("", w, cx));
                    change(w, cx, |b| b.add_buried_folder(&v));
                }
            }))
            .child(Button::new("bury-add-folder").outline().icon(icon("folder-plus")).label("Add folder\u{2026}").on_click(|_, w, cx| pick_folder(w, cx, |b, p| b.add_buried_folder(p))))
            .child(Button::new("bury-defaults").outline().icon(icon("rotate-ccw")).label("Restore defaults").on_click(|_, w, cx| {
                change(w, cx, |b| b.buried_folders = bias::DEFAULT_BURIED.iter().map(|s| s.to_string()).collect())
            }))
    }));

    let items: Vec<SettingItem> = if b.buried_items.is_empty() {
        vec![empty_note("Nothing pushed down. Select a result in the search bar and press Ctrl+B.")]
    } else {
        b.buried_items
            .iter()
            .map(|s| {
                let (title, id) = (s.title.clone(), s.id.clone());
                SettingItem::render(move |_, _, _| {
                    let id2 = id.clone();
                    list_row(
                        title.clone(),
                        id.clone(),
                        vec![],
                        vec![tool(format!("item-unbury-{id}"), "x", "Bring back").on_click(move |_, w, cx| change(w, cx, |b| b.buried_items.retain(|s| s.id != id2)))],
                    )
                })
            })
            .collect()
    };

    SettingPage::new("Search")
        .icon(icon("search"))
        .description("Pin, nickname and push down items from the search bar itself: select a result and press Ctrl+P (pin), Ctrl+N (nickname), Ctrl+B (push down) or Ctrl+R (reset its rank). Here you reorder and remove.")
        .groups([
            SettingGroup::new().title("Pinned").description("Hard favorites: they stay on top while what you type still matches them. Drag a row or use the arrows to reorder.").items(pinned),
            SettingGroup::new().title("Nicknames").description("Type a nickname in full and its item comes first.").items(nicks),
            SettingGroup::new().title("Favorite folders").description("Results inside these folders rise.").items(favorites),
            SettingGroup::new()
                .title("Pushed-down folders")
                .description("Results inside these folders sink. A plain name matches a folder of that name anywhere; a path or a %VAR% matches that folder.")
                .items(buried),
            SettingGroup::new().title("Pushed-down items").description("Single items that sink in the results.").items(items),
            SettingGroup::new().title("Ranking").description("Every item you pick ranks a little higher next time.").items([SettingItem::render(|_, _, _| {
                h_flex().justify_end().child(Button::new("reset-ranks").outline().icon(icon("rotate-ccw")).label("Reset all ranks").on_click(|_, w, cx| {
                    history::reset_all();
                    w.refresh();
                    let _ = cx;
                }))
            })]),
        ])
}

// ------------------------------------------------------ admin launch ----

/// Runs the elevated setup (or removal) off the UI thread: it waits on the
/// UAC prompt and the setup process. Then reports and redraws.
fn admin_setup(window: &mut Window, cx: &mut App, remove: bool) {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(crate::elevate::run_elevated(remove));
    });
    window
        .spawn(cx, async move |cx| {
            let r = rx.await.unwrap_or_else(|_| Err("The setup stopped unexpectedly".into()));
            let _ = cx.update(|window, cx| {
                match r {
                    Ok(()) if remove => window.push_notification(Notification::success("Removed. Zed and Terminal ask UAC again."), cx),
                    Ok(()) => window.push_notification(Notification::success("Set up. Zed and Terminal now open without a UAC prompt."), cx),
                    Err(e) if e == "Cancelled" => {}
                    Err(e) => window.push_notification(Notification::error(e), cx),
                }
                window.refresh();
            });
        })
        .detach();
}

/// Settings → Tools: the one-time setup that opens Zed and Windows Terminal
/// as administrator without a UAC prompt each time.
fn admin_launch_group() -> SettingGroup {
    use crate::elevate::Status;
    SettingGroup::new()
        .title("Open as administrator without a prompt")
        .description(
            "Zed and Windows Terminal run as administrator, so each shortcut asks UAC. Set this up once (one UAC prompt) and Drawer opens them \
             elevated without asking: it installs a small helper in Program Files and a scheduled task that opens only a genuine Zed (signed by \
             Zed Industries) or Windows Terminal, with existing files and folders. The trade-off: any program running as you can use it too, to \
             open Zed or Terminal as administrator on a folder it picks, and a folder can carry settings that run tools (such as a Zed language \
             server). So it's close to leaving those two apps elevated for anything on this account.",
        )
        .items([SettingItem::render(|_, _, cx| {
            let status = crate::elevate::status();
            let note = match status {
                Status::Off => "Not set up: Zed and Terminal ask UAC each time.",
                Status::Outdated => "Drawer was updated and the helper needs setting up again; until then they ask UAC.",
                Status::Ready => "Set up: Zed and Terminal open without a UAC prompt.",
            };
            let setup = Button::new("admin-setup")
                .outline()
                .label(if status == Status::Off { "Set up admin launching\u{2026}" } else { "Set up again\u{2026}" })
                .on_click(|_, w, cx| admin_setup(w, cx, false));
            let remove = Button::new("admin-remove").outline().label("Remove\u{2026}").on_click(|_, w, cx| admin_setup(w, cx, true));
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(div().flex_1().text_sm().text_color(cx.theme().muted_foreground).child(note))
                .when(status != Status::Ready, |d| d.child(setup))
                .when(status != Status::Off, |d| d.child(remove))
        })])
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
                hotkey_field(9, "Zed in the active Explorer folder, or with the selected files"),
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
        search_page(),
        SettingPage::new("Tools").icon(icon("wrench")).groups([SettingGroup::new().items([
            path_field("Everything", |s| s.everything_exe.clone(), |s, v| s.everything_exe = v),
            path_field("7-Zip (7zG.exe)", |s| s.seven_zip.clone(), |s, v| s.seven_zip = v),
            path_field("Zed", |s| s.zed_exe.clone(), |s, v| s.zed_exe = v),
            text_field("Apps that keep the terminal shortcut", |s| s.terminal_skip.clone(), |s, v| s.terminal_skip = v)
                .description("Comma-separated exe names, e.g. AfterFX.exe"),
            // The tray icon has no menu (a click opens this window), so
            // quitting lives here.
            SettingItem::render(|_, _, _| {
                h_flex().justify_end().child(Button::new("quit").label("Quit Drawer").on_click(|_, window, _| {
                    let h = crate::find_running();
                    if !h.is_null() {
                        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h, windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE, 0, 0) };
                    }
                    window.remove_window();
                }))
            }),
        ]), admin_launch_group()]),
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
    application().with_assets(crate::icons::Assets).run(|cx| {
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
