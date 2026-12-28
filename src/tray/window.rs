//! The tray's window: hidden, it owns the clipboard, gets the shortcuts and the
//! requests, and anchors the tray icon. It only passes on what it's told.

use super::{exclusive, hotkeys, requests};
use crate::base::messages::{self, ToTray, WM_CLIPBOARD_ASKED, WM_DICTATION, WM_LAUNCH_FAILED, WM_TASK};
use crate::core::{held, registry};
use crate::platform::wide;
use crate::saved_texts::migration;
use crate::{cleanup, clip, clipboard, dictation, log, settings, spotlight, tasks, toast, ui, update};
use std::cell::Cell;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Checks whether the cleanup model has been idle long enough to stop it.
const TIMER_IDLE: usize = 1;
const TIMER_UPDATE: usize = 0x5550;

thread_local! {
    /// What Explorer sends once it has restarted.
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static QUITTING: Cell<bool> = const { Cell::new(false) };
}

/// How the tray was started.
pub struct Start {
    /// Opens Settings.
    pub open_settings: bool,
    /// Calibrates against the window in front.
    pub calibrate: bool,
    /// At sign-in, rather than by hand.
    pub background: bool,
    /// By the build that this one replaces.
    pub updated: bool,
    /// What became of the saved items' move to their own list.
    pub moved: migration::Outcome,
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => quit(hwnd),
        WM_RENDERFORMAT => clip::render(wp as u32),
        WM_RENDERALLFORMATS => clip::render_all(hwnd),
        // From here on it's only there for the clipboard, and to be found.
        WM_COPYDATA if QUITTING.get() => return (messages::received(lp) == Some(ToTray::Quit)) as LRESULT,
        _ if QUITTING.get() => return DefWindowProcW(hwnd, msg, wp, lp),
        WM_HOTKEY if dictation::session::is_escape(wp as i32) => {
            if exclusive::waiting_for_user().is_some() {
                exclusive::cancel_wait(); // the snip is up, and is what it's meant for
            } else {
                dictation::session::on_escape(hwnd, exclusive::busy());
            }
        }
        WM_HOTKEY => hotkeys::on_hotkey(hwnd, wp as i32, lp),
        WM_COPYDATA => return messages::received(lp).is_some_and(|m| requests::accept(hwnd, registry::shared(), m)) as LRESULT,
        requests::WM_ASKED => requests::on_asked(hwnd),
        WM_CLIPBOARD_ASKED => requests::on_clipboard(hwnd),
        WM_DICTATION => requests::on_dictation(hwnd),
        requests::WM_HELD => requests::on_held(hwnd),
        WM_TASK => requests::on_task_news(hwnd),
        WM_LAUNCH_FAILED => requests::on_launch_failed(hwnd),
        WM_TIMER if on_timer(hwnd, wp) => {}
        ui::WM_TRAY => ui::on_tray(hwnd, lp),
        _ if msg == TASKBAR_CREATED.get() => ui::add_tray(hwnd), // Explorer restarted
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

/// Lets go of everything the user would notice, and has `run` end, once the job
/// that may be running has. The window stays until then: another Drawer goes by
/// it, and mustn't begin on the same files before this one is done with them.
fn quit(hwnd: HWND) {
    if QUITTING.replace(true) {
        return;
    }
    messages::mark_quitting(hwnd);
    clipboard::stop();
    if exclusive::waiting_for_user().is_some() {
        exclusive::cancel_wait();
    }
    hotkeys::quit(hwnd);
    dictation::session::quit(hwnd);
    spotlight::close();
    cleanup::stop_server();
    dictation::engine::stop();
    ui::remove_tray(hwnd);
    unsafe { PostQuitMessage(0) };
}

/// False if it's none of ours.
fn on_timer(hwnd: HWND, id: usize) -> bool {
    match id {
        requests::TIMER_HELD => {
            unsafe { KillTimer(hwnd, id) };
            requests::on_held(hwnd);
        }
        hotkeys::TIMER_RECORDING => hotkeys::on_recording_timer(hwnd),
        dictation::session::TIMER_HOLD | dictation::session::TIMER_STATUS => dictation::session::on_timer(hwnd, id, exclusive::busy()),
        TIMER_UPDATE => {
            if tasks::has_news() {
                requests::on_task_news(hwnd); // its message got lost
            }
            // Restarting would lose what's being said, or cut off a job: this
            // timer runs inside one while it waits (a screen capture, say).
            // So would a result nobody has copied yet.
            if !exclusive::busy() && !dictation::session::busy() && !clipboard::importing() && !tasks::busy() && !held::any() {
                update::check(hwnd);
            }
        }
        TIMER_IDLE => {
            let s = settings::get();
            cleanup::idle_check(&s);
            dictation::engine::idle_check(&s);
        }
        _ => return false,
    }
    true
}

/// Makes the window, starts what the tray does, and stays until Drawer quits.
pub fn run(start: Start) {
    let hwnd = unsafe { open() };
    unsafe {
        SetTimer(hwnd, TIMER_IDLE, 60_000, None);
        SetTimer(hwnd, TIMER_UPDATE, update::INTERVAL_MS, None);
    }
    update::remove_old();
    if hotkeys::register_hotkeys(hwnd).is_err() {
        ui::open_settings(); // let the user pick a free shortcut
    }
    hotkeys::watch_focus(hwnd);
    spotlight::prewarm();
    clipboard::start();
    dictation::open_store();
    log!("drawer started");
    if start.updated {
        // The old copy quit for this one; say so, or the restart is silent.
        toast::show("Drawer updated", toast::Kind::News);
    } else if start.background {
        // At sign-in; started by hand, Settings opens instead.
        toast::show("Drawer Available", toast::Kind::News);
    }
    if let Some((text, kind)) = start.moved.notice() {
        ui::notify(text, kind);
    }
    if start.open_settings {
        ui::open_settings();
    }
    if start.calibrate {
        requests::calibrate_once(hwnd);
    }
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if !clipboard::finish_imports() {
        log!("an import was cut off");
    }
    ui::remove_tray(hwnd); // a job that ended meanwhile may have put it back
    unsafe { DestroyWindow(hwnd) };
    log!("drawer exiting");
}

/// This thread as the tray needs it, the settings, and the window with its icon.
unsafe fn open() -> HWND {
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::UI::Controls::{InitCommonControlsEx, ICC_HOTKEY_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX};
    use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE};
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
    let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_HOTKEY_CLASS | ICC_STANDARD_CLASSES };
    InitCommonControlsEx(&icc);
    let s = settings::load();
    // Launch threads each have their own COM apartment, but the first one
    // in a process also hosts other threads' old single-threaded objects:
    // make that this thread, which stays and always pumps messages.
    CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
    spotlight::prepare_shortcuts(&s.bindings);
    settings::set(s);

    let inst = GetModuleHandleW(std::ptr::null());
    let mut wc: WNDCLASSW = std::mem::zeroed();
    wc.lpfnWndProc = Some(wndproc);
    wc.hInstance = inst;
    wc.lpszClassName = messages::TRAY_CLASS;
    RegisterClassW(&wc);
    // A hidden top-level window (not message-only): it owns the clipboard,
    // receives the hotkeys, and anchors the tray menu.
    let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, messages::TRAY_CLASS, messages::TRAY_CLASS, WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
    let tc = wide("TaskbarCreated");
    TASKBAR_CREATED.set(RegisterWindowMessageW(tc.as_ptr()));
    ui::add_tray(hwnd);
    hwnd
}
