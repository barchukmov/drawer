//! Tray icon and the settings window (plain Win32 controls).

use crate::settings::{self, Hotkey, Settings};
use std::cell::Cell;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const WM_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;
const CMD_SETTINGS: usize = 10;
const CMD_QUIT: usize = 11;
const CMD_CALIBRATE: usize = 12;

const SETTINGS_CLASS: &str = "LangSwapSettings";
const ID_LANG: i32 = 101;
const ID_CAPS: i32 = 102;
const ID_COPY: i32 = 103;
const ID_READY: i32 = 104;
const ID_POST: i32 = 105;
const ID_CHECK: i32 = 106;
const ID_STATUS: i32 = 107;
const ID_CALIBRATE: i32 = 108;
const ID_SAVE: i32 = 1; // IDOK, so Enter saves
const ID_CANCEL: i32 = 2; // IDCANCEL, so Esc cancels

// msctls_hotkey32 messages and modifier bits
const HKM_SETHOTKEY: u32 = WM_USER + 1;
const HKM_GETHOTKEY: u32 = WM_USER + 2;
const HOTKEYF_SHIFT: u32 = 0x01;
const HOTKEYF_CONTROL: u32 = 0x02;
const HOTKEYF_ALT: u32 = 0x04;
const HOTKEYF_EXT: u32 = 0x08;

const BM_GETCHECK_: u32 = 0x00F0;
const BM_SETCHECK_: u32 = 0x00F1;
const ES_NUMBER_: u32 = 0x2000;
const BS_AUTOCHECKBOX_: u32 = 0x3;
const BS_DEFPUSHBUTTON_: u32 = 0x1;

thread_local! {
    static SETTINGS_WND: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static MAIN_WND: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static ICON: Cell<HICON> = const { Cell::new(std::ptr::null_mut()) };
    static FONT: Cell<HFONT> = const { Cell::new(std::ptr::null_mut()) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn scale(v: i32) -> i32 {
    v * unsafe { GetDpiForSystem() } as i32 / 96
}

pub fn settings_window() -> HWND {
    SETTINGS_WND.get()
}

// ---------------------------------------------------------------- icon ----

/// A small rounded square with "א" — drawn at runtime, no resource file.
fn make_icon(size: i32) -> HICON {
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = size;
        bi.bmiHeader.biHeight = -size;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        let old = SelectObject(dc, color);
        // white glyph on black = coverage mask
        let face = wide("Segoe UI");
        let font = CreateFontW(-(size * 9 / 10), 0, 0, 0, FW_BOLD as i32, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, ANTIALIASED_QUALITY as u32, 0, face.as_ptr());
        let oldf = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FFFFFF);
        let mut rc = RECT { left: 0, top: 0, right: size, bottom: size - size / 10 };
        let glyph = wide("א");
        DrawTextW(dc, glyph.as_ptr(), -1, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        GdiFlush();
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
        let r = size as f32 / 4.0;
        let (bg_r, bg_g, bg_b) = (0x25u32, 0x63u32, 0xEBu32);
        for y in 0..size {
            for x in 0..size {
                let i = (y * size + x) as usize;
                let cov = (px[i] >> 8) & 0xFF;
                // rounded corners
                let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                let dx = (r - cx).max(cx - (size as f32 - r)).max(0.0);
                let dy = (r - cy).max(cy - (size as f32 - r)).max(0.0);
                let inside = (dx * dx + dy * dy).sqrt() <= r;
                if !inside {
                    px[i] = 0;
                    continue;
                }
                let mix = |bg: u32| (bg * (255 - cov) + 255 * cov) / 255;
                px[i] = 0xFF00_0000 | (mix(bg_r) << 16) | (mix(bg_g) << 8) | mix(bg_b);
            }
        }
        SelectObject(dc, oldf);
        DeleteObject(font);
        SelectObject(dc, old);
        DeleteDC(dc);
        let mask = CreateBitmap(size, size, 1, 1, std::ptr::null());
        let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info);
        DeleteObject(mask);
        DeleteObject(color);
        icon
    }
}

// ---------------------------------------------------------------- tray ----

pub fn add_tray(hwnd: HWND) {
    MAIN_WND.set(hwnd);
    if ICON.get().is_null() {
        ICON.set(make_icon(unsafe { GetSystemMetrics(SM_CXSMICON) }));
    }
    let s = settings::get();
    let tip = format!("langswap — {} language, {} caps", settings::describe(s.lang), settings::describe(s.caps));
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = ICON.get();
        for (d, c) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
            *d = c;
        }
        if Shell_NotifyIconW(NIM_MODIFY, &nid) == 0 {
            Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }
}

pub fn remove_tray(hwnd: HWND) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ID;
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// Handles WM_TRAY on the main window.
pub fn on_tray(hwnd: HWND, lp: LPARAM) {
    match lp as u32 & 0xFFFF {
        WM_LBUTTONDBLCLK => open_settings(),
        WM_RBUTTONUP | WM_CONTEXTMENU => unsafe {
            let menu = CreatePopupMenu();
            let (a, c, b) = (wide("Settings…"), wide("Calibrate timings…"), wide("Quit"));
            AppendMenuW(menu, MF_STRING, CMD_SETTINGS, a.as_ptr());
            AppendMenuW(menu, MF_STRING, CMD_CALIBRATE, c.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, CMD_QUIT, b.as_ptr());
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd); // required so the menu closes on outside click
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null());
            DestroyMenu(menu);
            match cmd as usize {
                CMD_SETTINGS => open_settings(),
                CMD_CALIBRATE => {
                    PostMessageW(hwnd, crate::WM_CALIBRATE, 0, 0); // after the menu is gone
                }
                CMD_QUIT => {
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
        },
        _ => {}
    }
}

// ------------------------------------------------------------ settings ----

fn to_control(h: Hotkey) -> usize {
    let mut f = 0;
    if h.mods & MOD_SHIFT != 0 { f |= HOTKEYF_SHIFT; }
    if h.mods & MOD_CONTROL != 0 { f |= HOTKEYF_CONTROL; }
    if h.mods & MOD_ALT != 0 { f |= HOTKEYF_ALT; }
    if matches!(h.vk as u16, VK_PRIOR | VK_NEXT | VK_END | VK_HOME | VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN | VK_INSERT | VK_DELETE) {
        f |= HOTKEYF_EXT;
    }
    (h.vk | f << 8) as usize
}

fn from_control(v: u32) -> Hotkey {
    let (vk, f) = (v & 0xFF, (v >> 8) & 0xFF);
    let mut mods = 0;
    if f & HOTKEYF_SHIFT != 0 { mods |= MOD_SHIFT; }
    if f & HOTKEYF_CONTROL != 0 { mods |= MOD_CONTROL; }
    if f & HOTKEYF_ALT != 0 { mods |= MOD_ALT; }
    Hotkey { mods, vk }
}

pub fn open_settings() {
    let existing = SETTINGS_WND.get();
    if !existing.is_null() {
        unsafe { SetForegroundWindow(existing) };
        return;
    }
    // While the window is open our shortcuts are off, so pressing the current
    // shortcut inside a shortcut box records it instead of triggering it.
    crate::unregister_hotkeys(MAIN_WND.get());
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        let class = wide(SETTINGS_CLASS);
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(settings_proc);
        wc.hInstance = inst;
        wc.lpszClassName = class.as_ptr();
        wc.hbrBackground = (COLOR_BTNFACE + 1) as usize as HBRUSH;
        wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
        wc.hIcon = ICON.get();
        RegisterClassW(&wc); // fails harmlessly if already registered

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let mut rc = RECT { left: 0, top: 0, right: scale(440), bottom: scale(320) };
        AdjustWindowRectEx(&mut rc, style, 0, 0);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        let x = (GetSystemMetrics(SM_CXSCREEN) - w) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - h) / 2;
        let title = wide("langswap settings");
        let hwnd = CreateWindowExW(0, class.as_ptr(), title.as_ptr(), style, x, y, w, h, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
        SETTINGS_WND.set(hwnd);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

unsafe fn child(parent: HWND, class: &str, text: &str, style: u32, ex: u32, id: i32, x: i32, y: i32, w: i32, h: i32) -> HWND {
    let (c, t) = (wide(class), wide(text));
    let hwnd = CreateWindowExW(ex, c.as_ptr(), t.as_ptr(), WS_CHILD | WS_VISIBLE | style, scale(x), scale(y), scale(w), scale(h), parent, id as isize as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
    SendMessageW(hwnd, WM_SETFONT, FONT.get() as WPARAM, 1);
    hwnd
}

fn ui_font() -> HFONT {
    if FONT.get().is_null() {
        unsafe {
            let mut ncm: NONCLIENTMETRICSW = std::mem::zeroed();
            ncm.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
            SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, ncm.cbSize, &mut ncm as *mut _ as *mut _, 0);
            FONT.set(CreateFontIndirectW(&ncm.lfMessageFont));
        }
    }
    FONT.get()
}

unsafe fn build(hwnd: HWND) {
    ui_font();
    let s = settings::get();
    let label = |text: &str, y: i32| child(hwnd, "STATIC", text, 0, 0, -1, 16, y + 3, 230, 20);
    let number = |id: i32, v: u64, y: i32| child(hwnd, "EDIT", &v.to_string(), WS_TABSTOP | ES_NUMBER_, WS_EX_CLIENTEDGE, id, 250, y, 80, 24);
    let hotkey = |id: i32, h: Hotkey, y: i32| {
        let c = child(hwnd, "msctls_hotkey32", "", WS_TABSTOP, WS_EX_CLIENTEDGE, id, 250, y, 174, 24);
        SendMessageW(c, HKM_SETHOTKEY, to_control(h), 0);
    };

    label("Language swap shortcut", 16);
    hotkey(ID_LANG, s.lang, 16);
    label("Caps swap shortcut", 50);
    hotkey(ID_CAPS, s.caps, 50);
    label("Copy timeout (ms)", 94);
    number(ID_COPY, s.copy_ms, 94);
    label("Wait for app before paste, max (ms)", 128);
    number(ID_READY, s.ready_ms, 128);
    label("Wait after paste if read early (ms)", 162);
    number(ID_POST, s.post_ms, 162);
    let check = child(hwnd, "BUTTON", "Check the clipboard right before pasting", WS_TABSTOP | BS_AUTOCHECKBOX_, 0, ID_CHECK, 16, 198, 400, 22);
    SendMessageW(check, BM_SETCHECK_, s.clipboard_check as usize, 0);
    // Two lines tall: both "already used" errors can show at once.
    child(hwnd, "STATIC", "Click a shortcut box and press the keys. Backspace clears it.", 0, 0, ID_STATUS, 16, 228, 408, 40);
    child(hwnd, "BUTTON", "Calibrate…", WS_TABSTOP, 0, ID_CALIBRATE, 16, 276, 100, 28);
    child(hwnd, "BUTTON", "Save", WS_TABSTOP | BS_DEFPUSHBUTTON_, 0, ID_SAVE, 250, 276, 84, 28);
    child(hwnd, "BUTTON", "Cancel", WS_TABSTOP, 0, ID_CANCEL, 340, 276, 84, 28);
    SetFocus(GetDlgItem(hwnd, ID_LANG));
}

unsafe fn read_number(hwnd: HWND, id: i32, max: u64) -> Option<u64> {
    let mut buf = [0u16; 16];
    let n = GetWindowTextW(GetDlgItem(hwnd, id), buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().parse().ok().filter(|&v| v <= max)
}

unsafe fn status(hwnd: HWND, text: &str) {
    let t = wide(text);
    SetWindowTextW(GetDlgItem(hwnd, ID_STATUS), t.as_ptr());
}

unsafe fn save(hwnd: HWND) {
    let old = settings::get();
    let (Some(copy_ms), Some(ready_ms), Some(post_ms)) =
        (read_number(hwnd, ID_COPY, 5000), read_number(hwnd, ID_READY, 5000), read_number(hwnd, ID_POST, 5000))
    else {
        status(hwnd, "Timings must be whole numbers from 0 to 5000.");
        return;
    };
    let new = Settings {
        lang: from_control(SendMessageW(GetDlgItem(hwnd, ID_LANG), HKM_GETHOTKEY, 0, 0) as u32),
        caps: from_control(SendMessageW(GetDlgItem(hwnd, ID_CAPS), HKM_GETHOTKEY, 0, 0) as u32),
        copy_ms,
        ready_ms,
        post_ms,
        clipboard_check: SendMessageW(GetDlgItem(hwnd, ID_CHECK), BM_GETCHECK_, 0, 0) == 1,
    };
    if new.lang.vk != 0 && new.lang == new.caps {
        status(hwnd, "The two shortcuts must be different.");
        return;
    }
    settings::set(new.clone());
    if let Err(e) = crate::register_hotkeys(MAIN_WND.get()) {
        crate::unregister_hotkeys(MAIN_WND.get());
        settings::set(old);
        status(hwnd, &e);
        return;
    }
    if let Err(e) = settings::save(&new) {
        crate::log!("saving settings failed: {e}");
    }
    crate::log!("settings saved: {new:?}");
    add_tray(MAIN_WND.get()); // refresh the tooltip
    DestroyWindow(hwnd);
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            build(hwnd);
            0
        }
        WM_COMMAND => {
            match (wp & 0xFFFF) as i32 {
                ID_SAVE => save(hwnd),
                ID_CALIBRATE => {
                    // Close first so the target app can take focus; calibration
                    // asks before saving its own timings.
                    DestroyWindow(hwnd);
                    PostMessageW(MAIN_WND.get(), crate::WM_CALIBRATE, 0, 0);
                }
                ID_CANCEL => {
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            SETTINGS_WND.set(std::ptr::null_mut());
            // Cancel / close: bring the (unchanged) shortcuts back.
            if let Err(e) = crate::register_hotkeys(MAIN_WND.get()) {
                crate::log!("{e}");
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
