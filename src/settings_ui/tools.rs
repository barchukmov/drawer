//! The pages of Drawer's tools, one each.

use super::fields::{
    button_row, choice_field, folder_field, look_again, looked, number_between, number_field, program_field, prompt_field, says, secret_field, switch_field, text_field,
};
use super::rows::{chips, tool};
use super::{cfg, picker, update};
use crate::base::messages::{to_tray, ToTray};
use crate::icons::icon;
use crate::programs;
use crate::settings::{Cloud, Corner, Engine, MessageTime, Secret, LOWEST_PORT};
use gpui_kit::component::{
    button::Button,
    h_flex,
    notification::Notification,
    switch::Switch,
    setting::{SettingField, SettingGroup, SettingItem, SettingPage},
    v_flex, ActiveTheme as _, Disableable as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// What `looked` looks at.
const LEARNED: &str = "Learned for each app";
const ADMIN: &str = "admin";
const STARTUP: &str = "startup";

/// What Clear does, said before it does.
const CLEARS: &str = "Deletes all copied items, dictations and recordings that aren't pinned.";

/// Asks the tray, then closes this window, also if the tray is gone.
fn ask_and_close(message: &ToTray, window: &mut Window) {
    to_tray(message);
    window.remove_window();
}

/// Asks for the whole History to be cleared: it's two lists on disk, and each
/// is asked whatever the other says. Returns why not.
fn clear_history() -> Vec<String> {
    [crate::clipboard::ask(crate::clipboard::Do::Clear, ""), crate::dictation::ask(crate::dictation::Do::Clear, "")].into_iter().filter_map(Result::err).collect()
}

pub fn history(cx: &App) -> SettingPage {
    let clear = SettingItem::render(|_, _, _| {
        button_row(Button::new("clear-history").outline().label("Clear history…").on_click(|_, window, cx| {
            window.open_alert_dialog(cx, |dialog, _, _| {
                dialog.confirm().title("Clear history?").description(CLEARS).ok_text("Clear").on_ok(|_, window, cx| {
                    let asked = cx.background_executor().spawn(async { clear_history() });
                    window
                        .spawn(cx, async move |cx| {
                            // The same for both, if the tray is gone.
                            let mut problems = asked.await;
                            problems.dedup();
                            let _ = cx.update(|window, cx| {
                                for e in problems {
                                    window.push_notification(Notification::error(crate::base::redact::text(&e)), cx);
                                }
                            });
                        })
                        .detach();
                    true
                })
            });
        }))
    });
    let entries = SettingGroup::new().items([
        SettingItem::new("Save clipboard history", SettingField::switch(|cx| cfg(cx).clip_history, |v, cx| update(cx, move |s| s.clip_history = v))),
        number_field("Copied items to keep", 5000., |s| s.clip_keep as u64, |s, v| s.clip_keep = v as u32),
        number_field("Dictations to keep", 5000., |s| s.dictation_keep as u64, |s, v| s.dictation_keep = v as u32),
        clear.keywords(["Clear history", "clipboard", "dictations", "recordings"]),
    ]);
    let limits = SettingGroup::new().title("Limits").items([
        never_kept(),
        number_between("Images (MB)", 50., 1_000_000., |s| s.clip_image_mb as u64, |s, v| s.clip_image_mb = v as u32),
    ]);
    SettingPage::new("History").icon(icon("clipboard-list")).groups([entries, limits, super::texts::group(cx)])
}

/// The programs whose copies aren't kept.
fn never_kept() -> SettingItem {
    const TITLE: &str = "Never keep copies from";
    SettingItem::render(|_, _, cx| {
        let programs = cfg(cx).clip_skip.clone();
        let add = tool("skip-add", "ban", "Add program").on_click(|_, window, cx| {
            picker::pick_program(window, cx, |exe, _, cx| {
                update(cx, move |s| {
                    if !s.skips_copies_of(&exe) {
                        s.clip_skip.push(exe.clone());
                    }
                });
            });
        });
        let none = programs.is_empty().then(|| div().text_xs().text_color(cx.theme().muted_foreground).child("No programs"));
        let names = chips(programs, "Remove", |exe, _, cx| {
            let exe = exe.to_string();
            update(cx, move |s| s.clip_skip.retain(|e| *e != exe));
        }, cx);
        h_flex().w_full().gap_1().items_center().child(v_flex().flex_1().min_w_0().gap_1().child(div().text_sm().child(TITLE)).children(none).children(names)).child(add)
    })
    .id("never-kept")
    .keywords([TITLE, "program", "exclude", "private"])
}

pub fn dictation() -> SettingPage {
    SettingPage::new("Dictation").icon(icon("mic")).groups([
        SettingGroup::new().item(SettingItem::new("Clean up dictated text", SettingField::switch(|cx| cfg(cx).dictation_clean, |v, cx| update(cx, move |s| s.dictation_clean = v)))),
        SettingGroup::new().title("Recording").items([
            number_between("Hold time (ms)", 200., 3000., |s| s.dictation_hold_ms as u64, |s, v| s.dictation_hold_ms = v as u32),
            number_between("Longest recording (minutes)", 1., 60., |s| s.dictation_minutes as u64, |s, v| s.dictation_minutes = v as u32),
            switch_field("Paste the text", |s| s.dictation_paste, |s, v| s.dictation_paste = v),
        ]),
        SettingGroup::new().title("Speech engine").items([
            program_field(&programs::SPEECH_ENGINE),
            program_field(&programs::SPEECH_MODEL),
        ]),
    ])
}

pub fn language() -> SettingPage {
    SettingPage::new("Keyboard layout").icon(icon("languages")).group(layouts()).groups([SettingGroup::new().title("Copy and paste timing").items([
        number_field("Copy timeout (ms)", 5000., |s| s.copy_ms, |s, v| s.copy_ms = v),
        number_field("Longest wait before pasting (ms)", 5000., |s| s.ready_ms, |s, v| s.ready_ms = v),
        number_field("Wait after pasting (ms)", 5000., |s| s.post_ms, |s, v| s.post_ms = v),
        SettingItem::render(|_, _, cx| {
            let text = looked(LEARNED, crate::core::timing::says, cx).unwrap_or_default();
            v_flex().w_full().gap_1().child(div().text_sm().child(LEARNED)).child(div().w_full().text_sm().text_color(cx.theme().muted_foreground).child(text))
        })
        .keywords([LEARNED]),
        SettingItem::render(|_, _, _| {
            button_row(Button::new("forget-timings").outline().label("Reset learned timings").on_click(|_, _, cx| {
                crate::core::timing::forget();
                look_again(LEARNED, cx);
            }))
        })
        .keywords(["Reset learned timings"]),
        // The tray runs it against the app that gets focus next.
        SettingItem::render(|_, _, _| {
            button_row(Button::new("calibrate").outline().label("Calibrate timings…").on_click(|_, window, _| ask_and_close(&ToTray::Calibrate { interactive: true }, window)))
        })
        .keywords(["Calibrate timings"]),
    ])])
}

fn layouts() -> SettingGroup {
    SettingGroup::new().title("Keyboard layouts").items([
        says("English and Hebrew", crate::features::layout::says_pair),
    ])
}

pub fn cleanup() -> SettingPage {
    SettingPage::new("Text cleanup").icon(icon("sparkles")).groups([
        SettingGroup::new().items([SettingItem::new(
            "Model to use",
            SettingField::dropdown(
                // Which texts leave the PC has to show in the choice itself.
                vec![("auto".into(), "Auto".into()), ("fluid".into(), "Local model only".into()), ("cloud".into(), "Cloud only".into())],
                |cx| cfg(cx).engine.name().into(),
                |v: SharedString, cx| update(cx, move |s| s.engine = Engine::ALL.into_iter().find(|e| e.name() == v.as_ref()).unwrap_or(Engine::Auto)),
            ),
        )])
        .items([
            switch_field("Send Hebrew to the cloud", |s| s.hebrew_cloud, |s, v| s.hebrew_cloud = v),
        ]),
        SettingGroup::new().title("Local model").items([
            program_field(&programs::LLAMA_SERVER),
            program_field(&programs::CLEANUP_MODEL),
            number_field("Unload when idle (minutes)", 1440., |s| s.fluid_idle_min as u64, |s, v| s.fluid_idle_min = v as u32),
            number_between("Local model port", LOWEST_PORT as f64, 65535., |s| s.fluid_port as u64, |s, v| s.fluid_port = v as u16),
            prompt_field("Prompt for the local model", crate::cleanup::FLUID_PROMPT, |s| s.local_prompt.clone(), |s, v| s.local_prompt = v),
        ]),
        SettingGroup::new().title("Cloud").items([
            secret_field("Gemini API key", |s| &s.gemini_key, |s, v| s.gemini_key = Secret(v)),
            text_field("Gemini model", "", |s| s.gemini_model.clone(), |s, v| s.gemini_model = v),
            secret_field("Anthropic API key", |s| &s.anthropic_key, |s, v| s.anthropic_key = Secret(v)),
            text_field("Claude model", "", |s| s.anthropic_model.clone(), |s, v| s.anthropic_model = v),
            choice_field("With both keys, use", &[(Cloud::Gemini, "Gemini"), (Cloud::Claude, "Claude")], |s| s.cloud_first, |s, v| s.cloud_first = v),
            prompt_field("Prompt for the cloud", crate::cleanup::CLEANUP_PROMPT, |s| s.cloud_prompt.clone(), |s, v| s.cloud_prompt = v),
        ]),
    ])
}

pub fn ocr() -> SettingPage {
    SettingPage::new("OCR").icon(icon("scan-text")).groups([SettingGroup::new().title("Google Cloud Vision").items([
        secret_field("API key", |s| &s.vision_key, |s, v| s.vision_key = Secret(v)),
        text_field("Language codes", "Auto", |s| s.vision_langs.clone(), |s, v| s.vision_langs = v),
        number_field("Monthly limit (images)", 1_000_000., |s| s.vision_limit as u64, |s, v| s.vision_limit = v as u32),
        SettingItem::new("Used this month", SettingField::render(|_, _, cx| {
            div().text_sm().child(match looked("vision", || crate::ocr::used_this_month().ok(), cx) {
                Some(Some(n)) => format!("{n} / {}", cfg(cx).vision_limit),
                Some(None) => "Usage unavailable".into(),
                None => String::new(),
            })
        })),
    ])])
    .group(SettingGroup::new().title("Screenshot").items([
        switch_field("Save as files", |s| s.screenshot_save, |s, v| s.screenshot_save = v),
        folder_field("Folder", "Pictures\\Screenshots", |s| s.screenshot_folder.clone(), |s, v| s.screenshot_folder = v),
    ]))
}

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
                    Ok(()) if remove => window.push_notification(Notification::success("Removed"), cx),
                    Ok(()) => window.push_notification(Notification::success("Set up"), cx),
                    Err(e) if e == "Cancelled" => {}
                    Err(e) => window.push_notification(Notification::error(crate::base::redact::text(&e)), cx),
                }
                look_again(ADMIN, cx);
            });
        })
        .detach();
}

/// Setup weakens a protection, so what it opens up is said before it runs.
fn confirm_admin_setup(window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, |dialog, _, _| {
        dialog
            .confirm()
            .title("Open Zed and Terminal as administrator without asking?")
            .description(
                "Any program on this account will be able to open Zed and Terminal as administrator.",
            )
            .ok_text("Set up")
            .on_ok(|_, window, cx| {
                admin_setup(window, cx, false);
                true
            })
    });
}

fn what_opens() -> SettingGroup {
    SettingGroup::new().title("Terminal").items([
        folder_field("Default folder", "Your user folder", |s| s.terminal_folder.clone(), |s, v| s.terminal_folder = v),
    ])
}

pub fn open_here() -> SettingPage {
    use crate::elevate::Status;
    SettingPage::new("Zed and Terminal").icon(icon("square-terminal")).group(what_opens()).groups([SettingGroup::new().items([
        program_field(&programs::ZED),
        // Its buttons say whether it's set up.
        SettingItem::new(
            "Open as administrator without a prompt",
            SettingField::render(|_, _, cx| {
                let Some(status) = looked(ADMIN, crate::elevate::status, cx) else { return h_flex() };
                let setup = Button::new("admin-setup")
                    .outline()
                    .label(if status == Status::Off { "Set up…" } else { "Set up again…" })
                    .on_click(|_, window, cx| confirm_admin_setup(window, cx));
                let remove = Button::new("admin-remove").outline().label("Remove…").on_click(|_, window, cx| admin_setup(window, cx, true));
                h_flex().gap_2().when(status != Status::Ready, |d| d.child(setup)).when(status != Status::Off, |d| d.child(remove))
            }),
        )
        .keywords(["UAC", "elevated", "Zed", "Terminal"]),
    ])])
    .group(SettingGroup::new().title("Zoom room").items([
        text_field("Address", "https://…", |s| s.zoom_room.clone(), |s, v| s.zoom_room = v),
    ]))
}

pub fn zip() -> SettingPage {
    SettingPage::new("Zip or unzip").icon(icon("file-archive")).groups([SettingGroup::new().item(program_field(&programs::SEVEN_ZIP))])
}

pub fn downloads() -> SettingPage {
    SettingPage::new("Downloads").icon(icon("download")).groups([
        SettingGroup::new().items([
            says("Video", || crate::download::asked_for(true)),
            says("Audio", || crate::download::asked_for(false)),
            folder_field("Download folder", "Windows' Downloads folder", |s| s.download_dir.clone(), |s, v| s.download_dir = v),
        ]),
        SettingGroup::new().title("Programs").items([program_field(&programs::YT_DLP), program_field(&programs::FFMPEG)]),
    ])
}

/// Every program Drawer uses, also those on their tool's page.
pub fn programs() -> SettingPage {
    let group = |(title, programs): &(&'static str, &'static [&'static programs::Program])| SettingGroup::new().title(*title).items(programs.iter().map(|p| program_field(p)));
    SettingPage::new("Programs").icon(icon("app-window")).groups(programs::ALL.iter().map(group))
}

/// A click on the tray icon opens this window, and its menu has only what may be in
/// a hurry, so quitting lives here.
pub fn drawer() -> SettingPage {
    let quit = SettingItem::render(|_, _, _| button_row(Button::new("quit").outline().label("Quit Drawer").on_click(|_, window, _| ask_and_close(&ToTray::Quit, window))));
    let start = SettingItem::new(
        "Start with Windows",
        SettingField::render(|_, _, cx| {
            let now = looked(STARTUP, crate::startup::enabled, cx);
            Switch::new("startup").accessibility_label("Start with Windows").checked(now == Some(true)).disabled(now.is_none()).on_click(|on, window, cx| {
                let on = *on;
                let set = cx.background_executor().spawn(async move { crate::startup::set(on).inspect_err(|_| crate::log!("could not change startup registration")) });
                window
                    .spawn(cx, async move |cx| {
                        let set = set.await;
                        let _ = cx.update(|window, cx| {
                            if let Err(e) = set {
                                window.push_notification(Notification::error(crate::base::redact::text(&e)), cx);
                            }
                            look_again(STARTUP, cx);
                        });
                    })
                    .detach();
            })
        }),
    );
    SettingPage::new("Drawer").icon(icon("settings")).groups([SettingGroup::new().item(start.keywords(["startup", "sign in", "autostart", "boot"])).item(quit.keywords(["Quit Drawer", "exit"]))])
        .group(SettingGroup::new().title("Messages").items([
            choice_field("How long messages stay", &[(MessageTime::Short, "1.6 s, errors 3.6 s"), (MessageTime::Normal, "2.6 s, errors 6 s"), (MessageTime::Long, "5.2 s, errors 12 s")], |s| s.message_time, |s, v| s.message_time = v),
            choice_field(
                "Where messages show",
                &[(Corner::BottomRight, "Bottom right"), (Corner::BottomLeft, "Bottom left"), (Corner::TopRight, "Top right"), (Corner::TopLeft, "Top left")],
                |s| s.message_corner,
                |s, v| s.message_corner = v,
            ),
        ]))
        .group(SettingGroup::new().title("Updates").items([
            says("Source", || crate::update::source().map_or("None".into(), |p| p.display().to_string())),
        ]))
}

#[cfg(test)]
mod tests {
    #[test]
    fn one_clear_is_for_copies_and_dictations() {
        use crate::base::messages::{asked, ClipboardVerb, DictationVerb, Request, ToTray};
        asked();
        assert!(super::clear_history().is_empty());
        let id = String::new;
        assert_eq!(asked(), [ToTray::Clipboard(Request { what: ClipboardVerb::Clear, id: id() }), ToTray::Dictation(Request { what: DictationVerb::Clear, id: id() })]);
    }
}
