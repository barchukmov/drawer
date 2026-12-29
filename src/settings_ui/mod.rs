//! drawer's settings window, built with GPUI and gpui-kit.
//!
//! Settings opens on demand in Search's GPUI process. Every change is saved to `drawer.ini` at once and
//! the tray is told to reload it, so it applies immediately. While a shortcut
//! box is recording, the tray's shortcuts are paused so the keys reach us.
//!
//! One page per tool (`tools`), plus `shortcuts` and `search`. A
//! control says what it does in its label. What Drawer does by itself, with no
//! control for it, is said in a short note (`fields::note`).

mod fields;
mod microphone;
mod openers;
mod picker;
mod ranking;
mod rows;
mod search;
mod shortcuts;
mod texts;
pub(crate) mod title_bar;
mod tools;

use crate::base::messages::{find_tray, to_tray, SendResult, ToTray, NOT_APPLIED};
use crate::features::saved::Listed;
use crate::optional::Feature;
use crate::settings::Settings;
use crate::spotlight::control::Page;
use gpui_kit::component::{
    setting::{SelectIndex, SettingPage, Settings as SettingsPanel, SettingsState},
    v_flex, ActiveTheme as _, Theme,
};
use gpui_kit::*;
use std::sync::atomic::{AtomicU64, Ordering};

/// The window's title, used to find and focus it.
pub const TITLE: &str = "Drawer Settings";

/// What the window shows of the settings. A change shows at once, and is saved
/// and told to the tray off this thread (`edits`), one after another.
struct Current {
    /// With the changes that are still to be saved.
    shown: Settings,
    /// As they were last read or saved.
    saved: Settings,
    warning: Option<String>,
    /// How many changes are still to be saved.
    waiting: usize,
    /// What went wrong with one while others were waiting.
    wrong: Option<String>,
    /// Which window's: one that was closed may still have changes to be saved.
    window: u64,
}
impl Global for Current {}

impl Current {
    fn new(s: Settings, warning: Option<String>) -> Current {
        static WINDOWS: AtomicU64 = AtomicU64::new(0);
        Current { shown: s.clone(), saved: s, warning, waiting: 0, wrong: None, window: WINDOWS.fetch_add(1, Ordering::Relaxed) }
    }

    /// Shows a change that is now to be saved, unless it can't be made.
    fn ask<T>(&mut self, change: impl Fn(&mut Settings) -> Result<T, String>) -> bool {
        let mut s = self.shown.clone();
        match change(&mut s) {
            Ok(_) => {
                self.shown = s;
                self.waiting += 1;
                true
            }
            Err(e) => {
                self.warning = Some(not_saved(&e));
                if self.waiting > 0 {
                    self.wrong = self.warning.clone(); // stays after they're saved
                }
                false
            }
        }
    }

    /// The next change was saved, maybe with a warning, or wasn't. After the last
    /// one the window shows what's in the file, whatever it showed before.
    fn came(&mut self, now: Result<(Settings, Option<String>), String>) {
        let wrong = match now {
            Ok((s, warning)) => {
                self.saved = s;
                warning
            }
            Err(e) => Some(not_saved(&e)),
        };
        if wrong.is_some() {
            (self.warning, self.wrong) = (wrong.clone(), wrong);
        }
        self.waiting -= 1;
        if self.waiting == 0 {
            (self.shown, self.warning) = (self.saved.clone(), self.wrong.take());
        }
    }
}

fn not_saved(why: &str) -> String {
    format!("Change not saved. {why}")
}

fn cfg(cx: &App) -> &Settings {
    &cx.global::<Current>().shown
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
        SendResult::Refused | SendResult::NotRunning => Some("Saved. Restart Drawer to apply the change.".into()),
    }
}

/// Changes the settings: what's shown at once, then those in the file as they are
/// by then. `done` gets what `change` did there, once it's saved. False if it can't
/// be made.
fn commit<T: Send + 'static>(cx: &mut App, change: impl Fn(&mut Settings) -> Result<T, String> + Send + 'static, done: impl FnOnce(T, &mut App) + 'static) -> bool {
    let now = cx.global_mut::<Current>();
    let (recorded, warned, window) = (now.shown.keeps_copies(), now.warning.is_some(), now.window);
    let made = now.ask(&change);
    retitle(cx);
    if !made {
        crate::spotlight::edits::log("settings change failed"); // why may name a saved item
        return false;
    }
    let confirm = move |s: &Settings| warned || s.keeps_copies() != recorded;
    let saving = crate::spotlight::edits::change_settings(confirm, change);
    cx.spawn(async move |cx| {
        let saved = saving.await.map(|(s, value, told)| {
            let warning = if confirm(&s) { unconfirmed(told) } else { told.or_warn(NOT_APPLIED) };
            (s, warning, value)
        });
        cx.update(|cx| {
            let (now, value) = match saved {
                Ok((s, warning, value)) => (Ok((s, warning)), Some(value)),
                Err(e) => (Err(e), None),
            };
            if cx.try_global::<Current>().is_some_and(|c| c.window == window) {
                cx.global_mut::<Current>().came(now);
                retitle(cx);
            } else if let Some(why) = now.map_or_else(|e| Some(not_saved(&e)), |(_, warning)| warning) {
                crate::spotlight::edits::tell(&why);
            }
            if let Some(value) = value {
                done(value, cx);
            }
        });
    })
    .detach();
    true
}

/// Once other settings or other saved items are shown: the shortcuts of saved items
/// get the names those have now. The file has the ones from when each was set.
fn retitle(cx: &mut App) {
    if let Some(Current { shown, .. }) = cx.try_global::<Current>() {
        let mut bindings = shown.bindings.clone();
        for b in &mut bindings {
            if let Some(t) = texts::now(cx).of_ref(&b.item.id) {
                b.item.title = t.name.clone();
            }
        }
        cx.global_mut::<Current>().shown.bindings = bindings;
    }
    cx.refresh_windows();
}

/// Another of this process's windows changed the saved items.
pub fn saved_changed(listed: Option<Listed>, cx: &mut App) {
    texts::changed(listed, None, cx);
}

fn update(cx: &mut App, f: impl Fn(&mut Settings) + Send + 'static) {
    commit(cx, move |s| Ok(f(s)), |(), _| ());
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
        let pages = shown(cfg(cx)).into_iter().map(|p| page(p, cx)).collect::<Vec<_>>();
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(title_bar::title_bar("Settings", window, cx))
            .children(cx.global::<Current>().warning.clone().into_iter().chain(texts::problems(cx)).map(|e| div().px_3().py_2().text_color(cx.theme().danger).child(crate::base::redact::text(&e))))
            .child(div().flex_1().min_h_0().child(SettingsPanel::new("drawer-settings").state(&self.panel).sidebar_width(px(210.)).sidebar_size_range(px(210.)..px(360.)).pages(pages)))
            // Last, so it paints once every row has been drawn.
            .child(shortcuts::watch_recording())
    }
}

/// The pages there are, in their order: a feature's only while it's on.
fn shown(s: &Settings) -> Vec<Page> {
    Page::ALL.into_iter().filter(|p| Feature::of_page(*p).is_none_or(|f| s.is_on(f))).collect()
}

fn page(page: Page, cx: &mut App) -> SettingPage {
    match page {
        Page::Features => tools::features(),
        Page::Shortcuts => shortcuts::page(cx),
        Page::Search => search::page(cx),
        Page::History => tools::history(),
        Page::Saved => tools::saved(cx),
        Page::Dictation => tools::dictation(cfg(cx)),
        Page::Language => tools::language(),
        Page::Refinement => tools::cleanup(),
        Page::Ocr => tools::ocr(),
        Page::Screenshots => tools::screenshots(),
        Page::OpenWith => openers::page(cx),
        Page::Zip => tools::zip(),
        Page::Downloads => tools::downloads(),
        Page::Convert => tools::convert(),
        Page::Programs => tools::programs(cfg(cx)),
        Page::Drawer => tools::drawer(),
    }
}

/// Where a page is. For one that isn't there, where to turn it on.
fn at(page: Page, s: &Settings) -> SelectIndex {
    let shown = shown(s);
    let place = |page| shown.iter().position(|p| *p == page);
    SelectIndex { page_ix: place(page).or_else(|| place(Page::Features)).unwrap_or(0), group_ix: None }
}

/// The request loop waits for this task, so a second click focuses the
/// existing window even if the first click is still creating it.
pub fn open(page: Option<Page>, cx: &mut App) -> Task<()> {
    if let Some((panel, handle)) = cx.try_global::<Panel>().map(|p| (p.0.clone(), p.1)) {
        if let Some(page) = page {
            let at = at(page, cfg(cx));
            panel.update(cx, |s, cx| s.set_selected_index(at, cx));
        }
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        return Task::ready(());
    }
    let show = move |read: Result<Settings, String>, window: &mut Window, cx: &mut App| {
        window.set_window_title(TITLE);
        Theme::sync_system_appearance(Some(window), cx);
        window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
        cx.set_global(match read {
            Ok(s) => Current::new(s, None),
            Err(e) => Current::new(Settings { clip_history: false, ..Settings::default() }, Some(e)),
        });
        let keys = shortcuts::init(window.window_handle().window_id(), cx);
        search::init(cx);
        texts::init(cx);
        let panel = cx.new(|cx| {
            let mut state = SettingsState::new(window, cx);
            if let Some(page) = page {
                state.set_selected_index(at(page, cfg(cx)), cx);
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
    };
    let read = crate::spotlight::edits::settings();
    cx.spawn(async move |cx| {
        let read = read.await;
        let opening = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(920.), px(640.)), cx)),
                titlebar: Some(TitlebarOptions { title: None, appears_transparent: true, traffic_light_position: None }),
                ..Default::default()
            };
            open_window(options, cx, move |window, cx| show(read, window, cx))
        });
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
            assert!(super::unconfirmed(answer).is_some_and(|w| w.contains("Restart Drawer")), "{answer:?}");
        }
    }

    #[test]
    fn a_change_shows_at_once_and_ends_as_the_file_has_it() {
        use super::{Current, Settings};
        let with = |keep: u32, dictation: u32| Settings { clip_keep: keep, dictation_keep: dictation, ..Settings::default() };
        let keep = |n: u32| move |s: &mut Settings| { s.clip_keep = n; Ok(()) };
        let sees = |c: &Current| (c.shown.clip_keep, c.shown.dictation_keep, c.warning.clone());
        let mut now = Current::new(with(100, 7), None);
        // Typed faster than it's saved: what was typed last stays shown.
        assert!(now.ask(keep(1)) && now.ask(keep(12)));
        assert_eq!(sees(&now), (12, 7, None));
        now.came(Ok((with(1, 7), None)));
        assert_eq!(sees(&now), (12, 7, None));
        // Another window changed the other meanwhile.
        now.came(Ok((with(12, 8), None)));
        assert_eq!(sees(&now), (12, 8, None));

        // One that isn't saved is told of, and isn't shown as if it was.
        assert!(now.ask(keep(13)));
        now.came(Err("The disk is full.".into()));
        assert_eq!(sees(&now), (12, 8, Some("Change not saved. The disk is full.".into())));
        // Also if a later one is; then the next clears it.
        assert!(now.ask(keep(14)) && now.ask(|s| { s.dictation_keep = 9; Ok(()) }));
        now.came(Err("The disk is full.".into()));
        now.came(Ok((with(12, 9), None)));
        assert_eq!(sees(&now), (12, 9, Some("Change not saved. The disk is full.".into())));
        assert!(now.ask(keep(15)));
        now.came(Ok((with(15, 9), None)));
        assert_eq!(sees(&now), (15, 9, None));

        // One that can't be made changes nothing, and there's nothing to wait for.
        assert!(!now.ask(|s| { s.clip_keep = 1; Err::<(), _>("No such key.".to_string()) }));
        assert_eq!((sees(&now), now.waiting), ((15, 9, Some("Change not saved. No such key.".into())), 0));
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
            let mut opens = crate::openers::Older { zoom_room: "https://meet.example.com".into(), ..Default::default() }.list();
            opens.push(crate::openers::Opener::program("action:open-1".into(), r"C:\Program Files\Viewer\viewer.exe"));
            crate::register_commands(crate::core::registry::shared());
            crate::tray::actions::openers(crate::core::registry::shared(), &opens);
            let wrong = Settings { seven_zip: r"C:\gone\7zG.exe".into(), openers: opens, ..Settings::default() };
            cx.set_global(Current::new(wrong, None));
            let made = std::rc::Rc::new(std::cell::RefCell::new(None));
            let put = made.clone();
            open_window(options, cx, move |window, cx| {
                let keys = shortcuts::init(window.window_handle().window_id(), cx);
                search::init(cx);
                texts::init(cx);
                let panel = cx.new(|cx| {
                    let mut state = SettingsState::new(window, cx);
                    state.set_selected_index(at(Page::Programs, cfg(cx)), cx);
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
                let shot = |name: &str| crate::platform::shot::shot(h, size, &dir.join(name));
                wait(2000).await;
                shot("wrong.png");
                // As if changed on the tool's own page.
                cx.update(|cx| {
                    cx.global_mut::<Current>().shown.seven_zip = String::new();
                    cx.refresh_windows();
                });
                wait(1500).await;
                shot("found.png");
                cx.update(|cx| panel.update(cx, |s, cx| { let at = at(Page::Refinement, cfg(cx)); s.set_selected_index(at, cx) }));
                wait(1500).await;
                shot("tool.png");
                for (page, name) in [(Page::Shortcuts, "shortcuts.png"), (Page::Features, "features.png"), (Page::Saved, "texts.png"), (Page::History, "history.png"), (Page::Convert, "convert.png"), (Page::Screenshots, "screenshots.png"), (Page::Drawer, "drawer.png"), (Page::Dictation, "dictation.png"), (Page::Language, "language.png"), (Page::Ocr, "ocr.png"), (Page::OpenWith, "open-with.png"), (Page::Zip, "zip.png"), (Page::Downloads, "downloads.png")] {
                    cx.update(|cx| panel.update(cx, |s, cx| { let at = at(page, cfg(cx)); s.set_selected_index(at, cx) }));
                    wait(1500).await;
                    shot(name);
                    if page == Page::OpenWith {
                        cx.update(|cx| super::reveal("opener-add".into(), cx));
                        wait(700).await;
                        shot("open-with-end.png");
                    }
                }

                // With most of them off, their pages and shortcuts are gone.
                cx.update(|cx| {
                    let few = |f: &Feature| ![Feature::Search, Feature::Zip].contains(f);
                    cx.global_mut::<Current>().shown.features_off = Feature::ALL.into_iter().filter(few).collect();
                    crate::core::registry::shared().turn_off(&cfg(cx).features_off);
                });
                for (page, name) in [(Page::Features, "few-features.png"), (Page::Shortcuts, "few-shortcuts.png"), (Page::Programs, "few-programs.png")] {
                    cx.update(|cx| panel.update(cx, |s, cx| { let at = at(page, cfg(cx)); s.set_selected_index(at, cx) }));
                    wait(1200).await;
                    shot(name);
                }
                cx.update(|cx| {
                    cx.global_mut::<Current>().shown.features_off.clear();
                    crate::core::registry::shared().turn_off(&[]);
                });
                let handle = cx.update(|cx| {
                    panel.update(cx, |s, cx| { let at = at(Page::Saved, cfg(cx)); s.set_selected_index(at, cx) });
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
                cx.update(|cx| panel.update(cx, |s, cx| { let at = at(Page::Search, cfg(cx)); s.set_selected_index(at, cx) }));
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
