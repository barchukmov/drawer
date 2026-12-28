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
mod ranking;
mod rows;
mod search;
mod shortcuts;
mod texts;
mod title_bar;
mod tools;

use crate::base::messages::{find_tray, to_tray, SendResult, ToTray, NOT_APPLIED};
use crate::features::saved::Listed;
use crate::settings::{self, Settings};
use crate::spotlight::control::Page;
use gpui_kit::component::{
    setting::{SelectIndex, Settings as SettingsPanel, SettingsState},
    v_flex, ActiveTheme as _, Theme,
};
use gpui_kit::*;

/// The window's title, used to find and focus it.
pub const TITLE: &str = "Drawer Settings";

struct Current(Settings, Option<String>);
impl Global for Current {}

fn cfg(cx: &App) -> &Settings {
    &cx.global::<Current>().0
}

/// How a saved change of the settings reaches the tray, in every process
/// (`settings::tell_with`). The tray's own changes don't go through a message:
/// it would be to itself.
pub fn tell(message: &ToTray) -> SendResult {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let tray = find_tray();
    if tray.is_null() || unsafe { GetWindowThreadProcessId(tray, std::ptr::null_mut()) } != unsafe { GetCurrentThreadId() } {
        return to_tray(message);
    }
    if crate::tray::requests::reload_settings(tray) { SendResult::Accepted } else { SendResult::Refused }
}

/// A privacy switch needs the capturing process to say that it follows it: the
/// tray accepts this only once what it loaded says the same. Other changes
/// (including every keystroke in a text field) can reload asynchronously.
fn unconfirmed(answer: SendResult) -> Option<String> {
    match answer {
        SendResult::Accepted => None,
        SendResult::Refused | SendResult::NotRunning => Some("Saved, but clipboard recording could not be confirmed. Restart Drawer to apply the change.".into()),
    }
}

fn commit<T>(cx: &mut App, change: impl FnOnce(&mut Settings) -> Result<T, String>) -> Option<T> {
    let (recorded, warned) = (cfg(cx).clip_history, cx.global::<Current>().1.is_some());
    let confirm = |s: &Settings| warned || s.clip_history != recorded;
    let result = match settings::edit_confirmed(confirm, change) {
        Ok((settings, value, told)) => {
            let warning = if confirm(&settings) { unconfirmed(told) } else { told.or_warn(NOT_APPLIED) };
            show(settings, warning, cx);
            Some(value)
        }
        Err(e) => {
            crate::log!("settings change failed"); // `e` may name a saved item
            cx.global_mut::<Current>().1 = Some(format!("Change not saved. {e}"));
            None
        }
    };
    cx.refresh_windows();
    result
}

/// The shortcuts of saved items get the names those have now: the file has the
/// ones from when each was set.
fn show(mut settings: Settings, warning: Option<String>, cx: &mut App) {
    let now = texts::now(cx);
    for b in &mut settings.bindings {
        if let Some(t) = now.of_ref(&b.item.id) {
            b.item.title = t.name.clone();
        }
    }
    cx.set_global(Current(settings, warning));
}

/// Once other saved items are shown.
fn retitle(cx: &mut App) {
    if let Some(Current(settings, warning)) = cx.try_global::<Current>() {
        show(settings.clone(), warning.clone(), cx);
    }
    cx.refresh_windows();
}

/// Another of this process's windows changed the saved items.
pub fn saved_changed(listed: Option<Listed>, cx: &mut App) {
    texts::changed(listed, None, cx);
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
        // In the order of `Page`.
        let pages = [shortcuts::page(cx), search::page(cx), tools::history(cx), tools::dictation(), tools::language(), tools::cleanup(), tools::ocr(), tools::open_here(), tools::zip(), tools::programs(), tools::drawer()];
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(title_bar::title_bar(window, cx))
            .children(cx.global::<Current>().1.clone().into_iter().chain(texts::problems(cx)).map(|e| div().px_3().py_2().text_color(cx.theme().danger).child(crate::base::redact::text(&e))))
            .child(div().flex_1().min_h_0().child(SettingsPanel::new("drawer-settings").state(&self.panel).sidebar_width(px(200.)).pages(pages)))
            // Last, so it paints once every row has been drawn.
            .child(shortcuts::watch_recording())
    }
}

fn at(page: Page) -> SelectIndex {
    SelectIndex { page_ix: page as usize, group_ix: None }
}

/// The request loop waits for this task, so a second click focuses the
/// existing window even if the first click is still creating it.
pub fn open(page: Option<Page>, cx: &mut App) -> Task<()> {
    if let Some((panel, handle)) = cx.try_global::<Panel>().map(|p| (p.0.clone(), p.1)) {
        if let Some(page) = page {
            panel.update(cx, |s, cx| s.set_selected_index(at(page), cx));
        }
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        return Task::ready(());
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(920.), px(640.)), cx)),
        titlebar: Some(TitlebarOptions { title: None, appears_transparent: true, traffic_light_position: None }),
        ..Default::default()
    };
    let opening = open_window(options, cx, move |window, cx| {
        window.set_window_title(TITLE);
        Theme::sync_system_appearance(Some(window), cx);
        window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
        cx.set_global(match settings::try_load() {
            Ok(s) => {
                settings::set(s.clone());
                Current(s, None)
            }
            Err(e) => Current(Settings { clip_history: false, ..Settings::default() }, Some(format!("{e} Showing defaults. Recording state unknown."))),
        });
        let keys = shortcuts::init(window.window_handle().window_id(), cx);
        search::init(cx);
        texts::init(cx);
        let panel = cx.new(|cx| {
            let mut state = SettingsState::new(window, cx);
            if let Some(page) = page {
                state.set_selected_index(at(page), cx);
            }
            state
        });
        cx.set_global(Panel(panel.clone(), window.window_handle()));
        cx.new(|cx| {
            cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    texts::load(cx);
                    search::load(cx);
                } else {
                    shortcuts::stop(window, cx);
                }
            })
            .detach();
            SettingsView { panel, _keys: keys }
        })
    });
    cx.spawn(async move |_| {
        if opening.await.is_err() {
            crate::log!("Could not open Settings");
        }
    })
}

pub fn closed(id: WindowId, cx: &mut App) {
    if cx.try_global::<Panel>().is_some_and(|p| p.1.window_id() == id) {
        shortcuts::window_closed(cx);
        search::closed(cx);
        texts::closed(cx);
        cx.remove_global::<Panel>();
        cx.remove_global::<Current>();
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use std::path::PathBuf;
    use std::time::Duration;

    /// Pictures of the Programs page and a tool's, in a window off the screen
    /// that never gets the focus; then types saved texts and opens the
    /// ranking. What that saves is next to the test's exe, and removed again.
    /// SHOTS is where to.
    /// Run: cargo test draws_programs -- --ignored
    /// The tray refuses if what it loaded says otherwise or couldn't be read,
    /// and a wait that runs out is a refusal too.
    #[test]
    fn only_the_trays_word_confirms_the_capture_switch() {
        use crate::base::messages::SendResult;
        assert_eq!(super::unconfirmed(SendResult::Accepted), None);
        for answer in [SendResult::Refused, SendResult::NotRunning] {
            assert!(super::unconfirmed(answer).is_some_and(|w| w.contains("could not be confirmed")), "{answer:?}");
        }
    }

    #[test]
    #[ignore = "opens a window"]
    fn draws_programs() {
        use super::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        const TITLE: &str = "Drawer settings shots";
        let dir = PathBuf::from(std::env::var("SHOTS").unwrap());
        application().with_assets(crate::icons::Assets).run(move |cx| {
            init(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(-3000.), px(100.)), size: size(px(920.), px(640.)) })),
                titlebar: Some(TitlebarOptions { title: Some(TITLE.into()), appears_transparent: true, traffic_light_position: None }),
                kind: WindowKind::PopUp,
                focus: false,
                show: false,
                ..Default::default()
            };
            let files = ["drawer.ini", "drawer-bias.tsv", "drawer-history.tsv"].map(|f| std::env::current_exe().unwrap().with_file_name(f));
            let saved_dir = crate::saved_texts::dir();
            assert!(files.iter().chain([&saved_dir]).all(|f| !f.exists()), "left from another run: {files:?}");
            let items = crate::saved_texts::tests::items(&[("notes", "https://notes.example.com/?key=abc123#and-a-long-end-that-does-not-fit-in-the-box"), ("work mail", "me@example.com")]);
            let notes = items[0].id.clone();
            std::fs::create_dir_all(&saved_dir).unwrap();
            std::fs::write(saved_dir.join("items.jsonl"), crate::collections::to_text::<crate::saved_texts::store::Saved>(items, &saved_dir).unwrap()).unwrap();
            let wrong = Settings { seven_zip: r"C:\gone\7zG.exe".into(), ..Settings::default() };
            cx.set_global(Current(wrong, None));
            let made = std::rc::Rc::new(std::cell::RefCell::new(None));
            let put = made.clone();
            open_window(options, cx, move |window, cx| {
                let keys = shortcuts::init(window.window_handle().window_id(), cx);
                search::init(cx);
                texts::init(cx);
                let panel = cx.new(|cx| {
                    let mut state = SettingsState::new(window, cx);
                    state.set_selected_index(at(Page::Programs), cx);
                    state
                });
                cx.set_global(Panel(panel.clone(), window.window_handle()));
                *put.borrow_mut() = Some(panel.clone());
                cx.new(|_| SettingsView { panel, _keys: keys })
            })
            .detach_and_log_err(cx);
            cx.spawn(async move |cx| {
                let ex = cx.background_executor().clone();
                let wait = |ms| ex.timer(Duration::from_millis(ms));
                wait(500).await;
                let panel = made.borrow().clone().unwrap();
                let h = crate::spotlight::find_titled(TITLE);
                let k = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(h) } as f32 / 96.;
                let size = ((920. * k) as i32, (640. * k) as i32);
                unsafe { SetWindowPos(h, std::ptr::null_mut(), -3000, 100, size.0, size.1, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOZORDER) };
                let shot = |name: &str| crate::spotlight::convert::tests::shot(h, size, &dir.join(name));
                wait(2000).await;
                shot("wrong.png");
                // As if changed on the tool's own page.
                cx.update(|cx| {
                    cx.global_mut::<Current>().0.seven_zip = String::new();
                    cx.refresh_windows();
                });
                wait(1500).await;
                shot("found.png");
                cx.update(|cx| panel.update(cx, |s, cx| s.set_selected_index(at(Page::Refinement), cx)));
                wait(1500).await;
                shot("tool.png");
                for (page, name) in [(Page::History, "texts.png"), (Page::Drawer, "drawer.png")] {
                    cx.update(|cx| panel.update(cx, |s, cx| s.set_selected_index(at(page), cx)));
                    wait(1500).await;
                    shot(name);
                }

                let handle = cx.update(|cx| {
                    panel.update(cx, |s, cx| s.set_selected_index(at(Page::History), cx));
                    cx.global::<Panel>().1
                });
                wait(800).await;
                fn press(handle: AnyWindowHandle, cx: &mut AsyncApp, key: &'static str) {
                    let key = Keystroke::parse(key).expect("a key");
                    handle
                        .update(cx, |_, window, cx| match key.key.as_str() {
                            // `dispatch_keystroke` would type a line end after it, which Windows doesn't.
                            "enter" => {
                                window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent { keystroke: key, is_held: false, prefer_character_input: false }), cx);
                            }
                            _ => {
                                window.dispatch_keystroke(key, cx);
                            }
                        })
                        .unwrap();
                }
                let texts_now = |cx: &mut AsyncApp| cx.update(|cx| texts::now(cx).items.iter().map(|t| format!("{}={}", t.name, t.text.0)).skip(2).collect::<Vec<_>>());
                handle.update(cx, |_, window, cx| texts::focus_draft(window, cx)).unwrap();
                wait(200).await;
                // Name, Enter, text: saved at its first letter; Enter goes on to the next empty row.
                for key in ["m", "a", "p", "enter", "h", "i", "enter"] {
                    press(handle, cx, key);
                    wait(120).await;
                }
                assert_eq!(texts_now(cx), ["map=hi"]);
                // The text first, then a name that is another's on the way ("notes").
                for key in ["enter", "z", "z", "enter", "n", "o", "t", "e", "s"] {
                    press(handle, cx, key);
                    wait(120).await;
                }
                assert_eq!(texts_now(cx), ["map=hi", "note=zz"]);
                press(handle, cx, "2");
                wait(300).await;
                assert_eq!(texts_now(cx), ["map=hi", "notes2=zz"]);
                shot("typed.png");
                // Shift+Enter is another line of the same text.
                for key in ["enter", "enter", "s", "i", "g", "enter", "a", "shift-enter", "b", "shift-enter", "c"] {
                    press(handle, cx, key);
                    wait(120).await;
                }
                assert_eq!(texts_now(cx), ["map=hi", "notes2=zz", "sig=a\nb\nc"]);
                // An image is saved under a name of its own, to type over.
                use crate::clipboard::store::{tests::picture_of, Copied};
                wait(300).await;
                handle.update(cx, |_, window, cx| texts::fill_draft(picture_of(include_bytes!("../../assets/logo.png")), window, cx)).unwrap();
                wait(1500).await;
                assert_eq!(texts_now(cx)[3..], ["Image="]);
                press(handle, cx, "l");
                wait(300).await;
                handle.update(cx, |_, window, cx| texts::fill_draft(Copied::Files(vec![r"C:\Windows\notepad.exe".into(), r"C:\Windows\win.ini".into()]), window, cx)).unwrap();
                wait(1500).await;
                assert_eq!(texts_now(cx)[3..], ["l=", "notepad.exe and 1 more="]);
                let on_disk = |cx: &mut AsyncApp| {
                    let (id, dir) = (cx.update(|cx| texts::now(cx).items[5].whole().unwrap().id.clone()), crate::saved_texts::dir());
                    ["png", "view.png", "icon.png"].map(|what| crate::clipboard::store::file(&dir, &id, what))
                };
                let picture = on_disk(cx);
                assert!(picture.iter().all(|f| f.exists()));
                assert!(crate::saved_texts::now().unwrap().items == cx.update(|cx| texts::now(cx).items.clone()));
                shot("items.png");
                let gone = cx.update(|cx| texts::now(cx).items[5].id.clone());
                let (done, listed) = crate::features::saved::change(move |s| s.remove(gone.as_str()).outcome.whole()).wait();
                done.unwrap();
                cx.update(|cx| saved_changed(listed, cx));
                wait(500).await;
                assert!(picture.iter().all(|f| !f.exists()));
                for nick in ["memo", "jot"] {
                    handle.update(cx, |_, window, _| texts::press_add_nick(&notes, window)).unwrap();
                    wait(300).await;
                    for key in nick.split("").filter(|k| !k.is_empty()) {
                        press(handle, cx, key);
                        wait(60).await;
                    }
                    press(handle, cx, "enter");
                    wait(300).await;
                }
                let bias = crate::spotlight::bias::current();
                assert_eq!(bias.nicks_of(&notes.to_ref()).collect::<Vec<_>>(), ["memo", "jot"]);
                shot("nicks.png");
                for (query, id, times) in [("no", &*notes.to_ref(), 4), ("memo", &notes.to_ref(), 2), ("set", "action:settings", 3), ("", r"C:\Windows\notepad.exe", 1), ("old", r"C:\gone\old.txt", 1)] {
                    (0..times).for_each(|_| crate::spotlight::history::record(query, id));
                }
                cx.update(|cx| panel.update(cx, |s, cx| s.set_selected_index(at(Page::Search), cx)));
                wait(800).await;
                handle.update(cx, |_, window, cx| ranking::show(window, cx)).unwrap();
                wait(5000).await;
                shot("ranking.png");
                for f in &files {
                    let _ = std::fs::remove_file(f);
                    let _ = std::fs::remove_file(f.with_extension("lock"));
                }
                crate::features::saved::finish();
                let _ = std::fs::remove_dir_all(&saved_dir);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}
