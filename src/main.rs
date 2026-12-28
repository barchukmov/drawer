#![windows_subsystem = "windows"]

mod actions;
mod base;
mod bindings;
mod calibrate;
mod cleanup;
mod clip;
mod clipboard;
mod collections;
#[cfg(test)]
mod command_tests;
mod convert;
mod converting;
mod core;
mod dictation;
mod drag;
mod elevate;
mod features;
mod http;
mod icons;
mod jobs;
mod keys;
mod log;
mod media;
mod ocr;
mod patterns;
mod pdf;
mod platform;
mod player;
mod programs;
mod saved_texts;
mod search;
mod settings;
mod settings_ui;
mod snip;
mod spotlight;
mod startup;
mod tasks;
mod toast;
mod tools;
mod tray;
mod ui;
mod update;
mod youtube;
mod zoom;

use base::messages::{self, to_tray, SendResult, ToTray};
use core::registry::{self, Registry};
use features::layout;

// Settings' picker knows it by the crate's root, where it used to be. New code
// names its own module.
pub use crate::platform::window::process_name;

/// From the command line: asks the Drawer that runs, if one does. Whether
/// there was one.
fn ask_running(message: ToTray) -> bool {
    let answer = to_tray(&message);
    if answer == SendResult::Refused {
        log!("the running Drawer didn't take a request from the command line");
    }
    answer != SendResult::NotRunning
}

/// Every command there is; each owner registers its own. Tests fill a list of
/// their own with this.
pub(crate) fn register_commands(to: &Registry) {
    actions::register(to);
    patterns::register(to);
    spotlight::keys::register(to);
}

fn main() {
    log::init();
    log::catch_panics();
    settings::tell_with(settings_ui::tell);
    // In every process, before any reads the settings: they hold the shortcuts,
    // and go by the commands there are.
    register_commands(registry::shared());
    settings::commands_from(registry::shared());
    let args: Vec<String> = std::env::args().skip(1).collect();

    // The speech engine, the admin-launch helper and its setup: no window, no
    // tray, just the job.
    match args.first().map(String::as_str) {
        Some(dictation::engine::FLAG) => std::process::exit(dictation::engine::child_main(&args[1..])),
        Some(elevate::LAUNCH) => std::process::exit(elevate::helper_main()),
        Some(flag @ (elevate::SETUP | elevate::REMOVE)) => {
            let r = if flag == elevate::SETUP { elevate::setup(args.get(1).map(String::as_str)) } else { elevate::remove() };
            log!("{flag}: {}", r.as_ref().map(|_| "done".to_string()).unwrap_or_else(|e| e.clone()));
            std::process::exit(if r.is_ok() { 0 } else { 1 });
        }
        _ => {}
    }

    let has = |flag: &str| args.iter().any(|a| a == flag);
    if has("--spotlight") {
        spotlight::run(spotlight::control::Mode::ALL.into_iter().find(|m| has(m.flag())));
        return;
    }
    if has("--import-copyq") {
        if clipboard::ask(clipboard::Do::ImportCopyq, "").is_err() {
            log!("--import-copyq: Drawer isn't running, or didn't take it");
            std::process::exit(1);
        }
        return;
    }
    if has("--quit") {
        ask_running(ToTray::Quit);
        return;
    }
    // One that's quitting takes no request, and has its files until it's gone.
    if messages::is_quitting(messages::find_tray()) {
        update::wait_for_old(|| !messages::find_tray().is_null());
    }
    let settings = has("--settings") || has("--settings-ui");
    if settings {
        // open the running instance's settings window, or start and open it
        if ask_running(ToTray::OpenSettings) {
            return;
        }
    }
    let calibrate = has("--calibrate");
    if calibrate {
        // calibrate against whatever has focus, saving the result (for scripts)
        if ask_running(ToTray::Calibrate { interactive: false }) {
            return;
        }
    }
    if has("--dump") {
        for hkl in layout::installed() {
            let l = layout::Layout::load(hkl);
            for (shift, caps, name) in [(false, false, "plain"), (true, false, "shift"), (false, true, "caps"), (true, true, "caps+shift")] {
                log!("{:08X} {name:<10} {}", hkl as usize, l.row(shift, caps));
            }
        }
        return;
    }
    // Started by hand (Start menu, double-click), Drawer opens Settings; the
    // sign-in Run entry passes --background so it starts quietly in the tray.
    let background = has("--background");
    let open_settings = settings || (!background && !calibrate);
    if has(update::AFTER_UPDATE) {
        update::wait_for_old(|| !messages::find_tray().is_null());
    }
    // This one's until its process has ended. One that just quit may still be
    // ending, and of several that waited for that, one goes on.
    let only = if messages::find_tray().is_null() { platform::process::others::only("DrawerTray", std::time::Duration::from_secs(5)) } else { None };
    if only.is_none() {
        log!("already running");
        if open_settings {
            ask_running(ToTray::OpenSettings);
        }
        return;
    }

    std::mem::forget(only); // Windows lets go of it, once no thread of ours runs any more

    // Before anything reads the settings, or can write a file.
    let moved = saved_texts::migration::at_startup(|dir| platform::process::others::wait_until_alone(dir, std::time::Duration::from_secs(10), spotlight::close));
    if matches!(moved, saved_texts::migration::Outcome::Elsewhere) {
        return;
    }

    tray::window::run(tray::window::Start { open_settings, calibrate, background, updated: has(update::AFTER_UPDATE), moved });
}
