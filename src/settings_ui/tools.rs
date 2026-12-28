//! The pages of Drawer's tools, one each.

use super::fields::{button_row, look_again, looked, number_field, program_field, secret_field, text_field};
use super::{cfg, update};
use crate::base::messages::{to_tray, ToTray};
use crate::icons::icon;
use crate::programs;
use crate::settings::{Engine, Secret};
use gpui_kit::component::{
    button::Button,
    h_flex,
    notification::Notification,
    switch::Switch,
    setting::{SettingField, SettingGroup, SettingItem, SettingPage},
    Disableable as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// What `looked` looks at.
const ADMIN: &str = "admin";
const STARTUP: &str = "startup";

/// What Clear does, said before it does.
const CLEARS: &str = "What you kept stays. All other copies, dictations and their recordings are deleted, and can't be brought back.";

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
                dialog.confirm().title("Clear the History?").description(CLEARS).ok_text("Clear").on_ok(|_, window, cx| {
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
        SettingItem::new("Remember what's copied", SettingField::switch(|cx| cfg(cx).clip_history, |v, cx| update(cx, move |s| s.clip_history = v))),
        number_field("Copies to keep", 5000., |s| s.clip_keep as u64, |s, v| s.clip_keep = v as u32),
        number_field("Dictations to keep", 5000., |s| s.dictation_keep as u64, |s, v| s.dictation_keep = v as u32),
        clear.keywords(["Clear history", "clipboard", "dictations", "recordings"]),
    ]);
    SettingPage::new("History").icon(icon("clipboard-list")).groups([entries, super::texts::group(cx)])
}

pub fn dictation() -> SettingPage {
    SettingPage::new("Dictation").icon(icon("mic")).groups([
        SettingGroup::new().item(SettingItem::new("Clean up dictated text", SettingField::switch(|cx| cfg(cx).dictation_clean, |v, cx| update(cx, move |s| s.dictation_clean = v)))),
        SettingGroup::new().title("Speech engine").items([
            program_field(&programs::SPEECH_ENGINE),
            program_field(&programs::SPEECH_MODEL),
        ]),
    ])
}

pub fn language() -> SettingPage {
    SettingPage::new("Reverse language").icon(icon("languages")).groups([SettingGroup::new().title("Timing").items([
        number_field("Copy timeout (ms)", 5000., |s| s.copy_ms, |s, v| s.copy_ms = v),
        number_field("Wait for app before paste, max (ms)", 5000., |s| s.ready_ms, |s, v| s.ready_ms = v),
        number_field("Wait after paste if read early (ms)", 5000., |s| s.post_ms, |s, v| s.post_ms = v),
        // The tray runs it against the app that gets focus next.
        SettingItem::render(|_, _, _| {
            button_row(Button::new("calibrate").outline().label("Calibrate timings…").on_click(|_, window, _| ask_and_close(&ToTray::Calibrate { interactive: true }, window)))
        })
        .keywords(["Calibrate timings"]),
    ])])
}

pub fn cleanup() -> SettingPage {
    SettingPage::new("Text refinement").icon(icon("sparkles")).groups([
        SettingGroup::new().items([SettingItem::new(
            "Engine",
            SettingField::dropdown(
                // Which texts leave the PC has to show in the choice itself.
                vec![("auto".into(), "Auto (cloud for Hebrew)".into()), ("fluid".into(), "Local model only".into()), ("cloud".into(), "Cloud only".into())],
                |cx| cfg(cx).engine.name().into(),
                |v: SharedString, cx| update(cx, move |s| s.engine = Engine::ALL.into_iter().find(|e| e.name() == v.as_ref()).unwrap_or(Engine::Auto)),
            ),
        )]),
        SettingGroup::new().title("Local model").items([
            program_field(&programs::LLAMA_SERVER),
            program_field(&programs::CLEANUP_MODEL),
            number_field("Unload after (minutes, 0 = never)", 1440., |s| s.fluid_idle_min as u64, |s, v| s.fluid_idle_min = v as u32),
        ]),
        SettingGroup::new().title("Cloud").items([
            secret_field("Gemini API key", |s| &s.gemini_key, |s, v| s.gemini_key = Secret(v)),
            text_field("Gemini model", "", |s| s.gemini_model.clone(), |s, v| s.gemini_model = v),
            secret_field("Anthropic API key", |s| &s.anthropic_key, |s, v| s.anthropic_key = Secret(v)),
            text_field("Claude model", "", |s| s.anthropic_model.clone(), |s, v| s.anthropic_model = v),
        ]),
    ])
}

pub fn ocr() -> SettingPage {
    SettingPage::new("OCR").icon(icon("scan-text")).groups([SettingGroup::new().title("Google Cloud Vision").items([
        secret_field("API key", |s| &s.vision_key, |s, v| s.vision_key = Secret(v)),
        text_field("Languages", "Detected automatically", |s| s.vision_langs.clone(), |s, v| s.vision_langs = v),
        number_field("Monthly limit", 1_000_000., |s| s.vision_limit as u64, |s, v| s.vision_limit = v as u32),
        SettingItem::new("Used this month", SettingField::render(|_, _, cx| {
            div().text_sm().child(match looked("vision", || crate::ocr::used_this_month().ok(), cx) {
                Some(Some(n)) => format!("{n} / {}", cfg(cx).vision_limit),
                Some(None) => "Usage unavailable".into(),
                None => String::new(),
            })
        })),
    ])])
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
                    Ok(()) if remove => window.push_notification(Notification::success("Removed. Zed and Terminal ask UAC again."), cx),
                    Ok(()) => window.push_notification(Notification::success("Set up. Zed and Terminal now open without a UAC prompt."), cx),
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
                "Drawer installs a helper in Program Files and a scheduled task that open only a genuine Zed or Windows Terminal, without a UAC \
                 prompt. The trade-off: any program running as you can use them too, to open Zed or Terminal as administrator on a folder it \
                 picks, and a folder's settings can run tools. That's close to leaving both apps elevated for anything on this account.",
            )
            .ok_text("Set up")
            .on_ok(|_, window, cx| {
                admin_setup(window, cx, false);
                true
            })
    });
}

pub fn open_here() -> SettingPage {
    use crate::elevate::Status;
    SettingPage::new("Open program here").icon(icon("square-terminal")).groups([SettingGroup::new().items([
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
}

pub fn zip() -> SettingPage {
    SettingPage::new("Zip and unzip").icon(icon("file-archive")).groups([SettingGroup::new().item(program_field(&programs::SEVEN_ZIP))])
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
}

#[cfg(test)]
mod tests {
    #[test]
    fn clearing_says_first_what_stays() {
        assert!(super::CLEARS.starts_with("What you kept stays."));
    }

    #[test]
    fn one_clear_is_for_copies_and_dictations() {
        use crate::base::messages::{asked, ClipboardVerb, DictationVerb, Request, ToTray};
        asked();
        assert!(super::clear_history().is_empty());
        let id = String::new;
        assert_eq!(asked(), [ToTray::Clipboard(Request { what: ClipboardVerb::Clear, id: id() }), ToTray::Dictation(Request { what: DictationVerb::Clear, id: id() })]);
    }
}
