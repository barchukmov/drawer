//! Tray icon and the settings window (plain Win32 controls).

use crate::settings::{self, Engine, Hotkey, Secret, Settings};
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
const ID_CLEAN: i32 = 109;
const ID_OCR: i32 = 110;
const ID_OCR_CLEAN: i32 = 111;
const ID_TERMINAL: i32 = 112;
const ID_EVERYTHING: i32 = 113;
const ID_ZIP: i32 = 114;
const ID_VISION_KEY: i32 = 120;
const ID_VISION_LANGS: i32 = 121;
const ID_VISION_LIMIT: i32 = 122;
const ID_ENGINE: i32 = 123;
const ID_LLAMA: i32 = 124;
const ID_MODEL: i32 = 125;
const ID_IDLE: i32 = 126;
const ID_GEMINI_KEY: i32 = 127;
const ID_GEMINI_MODEL: i32 = 128;
const ID_ANTHROPIC_KEY: i32 = 129;
const ID_ANTHROPIC_MODEL: i32 = 130;
const ID_EVERYTHING_EXE: i32 = 131;
const ID_SEVEN_ZIP: i32 = 132;
const ID_TERMINAL_SKIP: i32 = 133;
/// Browse buttons: the path field's id + this.
const BROWSE: i32 = 100;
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
const ES_PASSWORD_: u32 = 0x20;
const ES_AUTOHSCROLL_: u32 = 0x80;
const CBS_DROPDOWNLIST_: u32 = 0x3;
const CB_ADDSTRING_: u32 = 0x143;
const CB_GETCURSEL_: u32 = 0x147;
const CB_SETCURSEL_: u32 = 0x14E;
const BLUE: (u32, u32, u32) = (0x25, 0x63, 0xEB);
const ORANGE: (u32, u32, u32) = (0xEA, 0x58, 0x0C);

thread_local! {
    static SETTINGS_WND: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static MAIN_WND: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static ICON: Cell<HICON> = const { Cell::new(std::ptr::null_mut()) };
    static BUSY_ICON: Cell<HICON> = const { Cell::new(std::ptr::null_mut()) };
    static BUSY_TEXT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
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
fn make_icon(size: i32, (bg_r, bg_g, bg_b): (u32, u32, u32)) -> HICON {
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

fn fill(dst: &mut [u16], text: &str) {
    let max = dst.len() - 1;
    for (d, c) in dst.iter_mut().zip(text.encode_utf16().take(max).chain([0])) {
        *d = c;
    }
}

pub fn add_tray(hwnd: HWND) {
    MAIN_WND.set(hwnd);
    if ICON.get().is_null() {
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
        ICON.set(make_icon(size, BLUE));
        BUSY_ICON.set(make_icon(size, ORANGE));
    }
    let s = settings::get();
    let busy = BUSY_TEXT.with_borrow(|b| b.clone());
    let tip = match &busy {
        Some(t) => format!("langswap — {t}"),
        None => format!("langswap — {} language, {} caps", settings::describe(s.lang), settings::describe(s.caps)),
    };
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = if busy.is_some() { BUSY_ICON.get() } else { ICON.get() };
        fill(&mut nid.szTip, &tip);
        if Shell_NotifyIconW(NIM_MODIFY, &nid) == 0 {
            Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }
}

/// Shows progress: orange icon + tooltip text. None = idle again.
pub fn set_busy(text: Option<&str>) {
    let changed = BUSY_TEXT.with_borrow_mut(|b| {
        let new = text.map(str::to_string);
        std::mem::replace(b, new.clone()) != new
    });
    if changed && !MAIN_WND.get().is_null() {
        add_tray(MAIN_WND.get());
    }
}

#[derive(Clone, Copy)]
pub enum Kind {
    Info,
    Error,
}

/// A tray balloon (a notification on Windows 10/11).
pub fn notify(text: &str, kind: Kind) {
    let hwnd = MAIN_WND.get();
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ID;
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = match kind {
            Kind::Info => NIIF_INFO | NIIF_NOSOUND,
            Kind::Error => NIIF_ERROR,
        };
        fill(&mut nid.szInfoTitle, "langswap");
        fill(&mut nid.szInfo, text);
        Shell_NotifyIconW(NIM_MODIFY, &nid);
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
        let mut rc = RECT { left: 0, top: 0, right: scale(900), bottom: scale(560) };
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
    // left column: shortcuts and timings; right column: OCR, cleanup, tools
    let label = |text: &str, x: i32, y: i32, w: i32| child(hwnd, "STATIC", text, 0, 0, -1, x, y + 3, w, 20);
    let number = |id: i32, v: u64, x: i32, y: i32| child(hwnd, "EDIT", &v.to_string(), WS_TABSTOP | ES_NUMBER_, WS_EX_CLIENTEDGE, id, x, y, 80, 24);
    let hotkey = |id: i32, h: Hotkey, y: i32| {
        let c = child(hwnd, "msctls_hotkey32", "", WS_TABSTOP, WS_EX_CLIENTEDGE, id, 200, y, 200, 24);
        SendMessageW(c, HKM_SETHOTKEY, to_control(h), 0);
    };
    let text = |id: i32, v: &str, y: i32, w: i32, extra: u32| child(hwnd, "EDIT", v, WS_TABSTOP | ES_AUTOHSCROLL_ | extra, WS_EX_CLIENTEDGE, id, 600, y, w, 24);
    let path = |id: i32, v: &str, y: i32| {
        text(id, v, y, 250, 0);
        child(hwnd, "BUTTON", "…", WS_TABSTOP, 0, id + BROWSE, 854, y, 30, 24);
    };

    let mut y = 16;
    for (id, h, name) in [
        (ID_LANG, s.lang, "Language swap"),
        (ID_CAPS, s.caps, "Caps swap"),
        (ID_CLEAN, s.clean, "Clean up selection"),
        (ID_OCR, s.ocr, "Snip + OCR"),
        (ID_OCR_CLEAN, s.ocr_clean, "Snip + OCR + cleanup"),
        (ID_TERMINAL, s.terminal, "Terminal in Explorer folder"),
        (ID_EVERYTHING, s.everything, "Everything"),
        (ID_ZIP, s.zip, "7-Zip extract / zip"),
    ] {
        label(name, 16, y, 180);
        hotkey(id, h, y);
        y += 32;
    }
    y += 10;
    label("Copy timeout (ms)", 16, y, 240);
    number(ID_COPY, s.copy_ms, 260, y);
    y += 32;
    label("Wait for app before paste, max (ms)", 16, y, 240);
    number(ID_READY, s.ready_ms, 260, y);
    y += 32;
    label("Wait after paste if read early (ms)", 16, y, 240);
    number(ID_POST, s.post_ms, 260, y);
    y += 34;
    let check = child(hwnd, "BUTTON", "Check the clipboard right before pasting", WS_TABSTOP | BS_AUTOCHECKBOX_, 0, ID_CHECK, 16, y, 384, 22);
    SendMessageW(check, BM_SETCHECK_, s.clipboard_check as usize, 0);

    let x = 440;
    let mut y = 16;
    label("Google Vision API key", x, y, 155);
    text(ID_VISION_KEY, &s.vision_key.0, y, 284, ES_PASSWORD_);
    y += 32;
    label("OCR languages", x, y, 155);
    text(ID_VISION_LANGS, &s.vision_langs, y, 284, 0);
    y += 32;
    label(&format!("Vision calls/month ({} used)", crate::ocr::used_this_month()), x, y, 160);
    number(ID_VISION_LIMIT, s.vision_limit as u64, 600, y);
    y += 40;
    label("Cleanup engine", x, y, 155);
    let combo = child(hwnd, "COMBOBOX", "", WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST_, 0, ID_ENGINE, 600, y, 284, 120);
    for e in ["auto (Hebrew → cloud if a key is set)", "local model only", "cloud only"] {
        let w = wide(e);
        SendMessageW(combo, CB_ADDSTRING_, 0, w.as_ptr() as LPARAM);
    }
    SendMessageW(combo, CB_SETCURSEL_, Engine::ALL.iter().position(|&e| e == s.engine).unwrap_or(0), 0);
    y += 32;
    label("llama-server.exe", x, y, 155);
    path(ID_LLAMA, &s.llama_server, y);
    y += 32;
    label("Local model (.gguf)", x, y, 155);
    path(ID_MODEL, &s.fluid_model, y);
    y += 32;
    label("Unload model after (min)", x, y, 160);
    number(ID_IDLE, s.fluid_idle_min as u64, 600, y);
    y += 32;
    label("Gemini API key", x, y, 155);
    text(ID_GEMINI_KEY, &s.gemini_key.0, y, 284, ES_PASSWORD_);
    y += 32;
    label("Gemini model", x, y, 155);
    text(ID_GEMINI_MODEL, &s.gemini_model, y, 284, 0);
    y += 32;
    label("Anthropic API key", x, y, 155);
    text(ID_ANTHROPIC_KEY, &s.anthropic_key.0, y, 284, ES_PASSWORD_);
    y += 32;
    label("Claude model", x, y, 155);
    text(ID_ANTHROPIC_MODEL, &s.anthropic_model, y, 284, 0);
    y += 40;
    label("Everything.exe", x, y, 155);
    path(ID_EVERYTHING_EXE, &s.everything_exe, y);
    y += 32;
    label("7-Zip (7zG.exe)", x, y, 155);
    path(ID_SEVEN_ZIP, &s.seven_zip, y);
    y += 32;
    label("Apps keeping terminal key", x, y, 160);
    text(ID_TERMINAL_SKIP, &s.terminal_skip, y, 284, 0);

    // Two lines tall: several "already used" errors can show at once.
    child(hwnd, "STATIC", "Click a shortcut box and press the keys. Backspace clears it. API keys are saved in langswap.ini.", 0, 0, ID_STATUS, 16, 476, 868, 40);
    child(hwnd, "BUTTON", "Calibrate…", WS_TABSTOP, 0, ID_CALIBRATE, 16, 520, 100, 28);
    child(hwnd, "BUTTON", "Save", WS_TABSTOP | BS_DEFPUSHBUTTON_, 0, ID_SAVE, 710, 520, 84, 28);
    child(hwnd, "BUTTON", "Cancel", WS_TABSTOP, 0, ID_CANCEL, 800, 520, 84, 28);
    SetFocus(GetDlgItem(hwnd, ID_LANG));
}

unsafe fn read_text(hwnd: HWND, id: i32) -> String {
    let mut buf = vec![0u16; 2048];
    let n = GetWindowTextW(GetDlgItem(hwnd, id), buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string()
}

unsafe fn read_number(hwnd: HWND, id: i32, max: u64) -> Option<u64> {
    read_text(hwnd, id).parse().ok().filter(|&v| v <= max)
}

unsafe fn status(hwnd: HWND, text: &str) {
    let t = wide(text);
    SetWindowTextW(GetDlgItem(hwnd, ID_STATUS), t.as_ptr());
}

unsafe fn browse(hwnd: HWND, id: i32) {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let filter: Vec<u16> = if id == ID_MODEL { "Models (*.gguf)\0*.gguf\0All files\0*.*\0\0" } else { "Programs (*.exe)\0*.exe\0All files\0*.*\0\0" }.encode_utf16().collect();
    let mut file = vec![0u16; 1024];
    let cur = read_text(hwnd, id);
    for (d, c) in file.iter_mut().zip(cur.encode_utf16().take(1023)) {
        *d = c;
    }
    let mut ofn: OPENFILENAMEW = std::mem::zeroed();
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = hwnd;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = file.as_mut_ptr();
    ofn.nMaxFile = file.len() as u32;
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    if GetOpenFileNameW(&mut ofn) != 0 {
        SetWindowTextW(GetDlgItem(hwnd, id), file.as_ptr());
    }
}

unsafe fn save(hwnd: HWND) {
    let old = settings::get();
    let (Some(copy_ms), Some(ready_ms), Some(post_ms)) =
        (read_number(hwnd, ID_COPY, 5000), read_number(hwnd, ID_READY, 5000), read_number(hwnd, ID_POST, 5000))
    else {
        status(hwnd, "Timings must be whole numbers from 0 to 5000.");
        return;
    };
    let (Some(vision_limit), Some(idle)) = (read_number(hwnd, ID_VISION_LIMIT, 1_000_000), read_number(hwnd, ID_IDLE, 100_000)) else {
        status(hwnd, "The Vision limit and unload minutes must be whole numbers.");
        return;
    };
    let hk = |id: i32| from_control(SendMessageW(GetDlgItem(hwnd, id), HKM_GETHOTKEY, 0, 0) as u32);
    let or = |id: i32, default: String| Some(read_text(hwnd, id)).filter(|v| !v.is_empty()).unwrap_or(default);
    let defaults = Settings::default();
    let new = Settings {
        lang: hk(ID_LANG),
        caps: hk(ID_CAPS),
        clean: hk(ID_CLEAN),
        ocr: hk(ID_OCR),
        ocr_clean: hk(ID_OCR_CLEAN),
        terminal: hk(ID_TERMINAL),
        everything: hk(ID_EVERYTHING),
        zip: hk(ID_ZIP),
        copy_ms,
        ready_ms,
        post_ms,
        clipboard_check: SendMessageW(GetDlgItem(hwnd, ID_CHECK), BM_GETCHECK_, 0, 0) == 1,
        vision_key: Secret(read_text(hwnd, ID_VISION_KEY)),
        vision_langs: read_text(hwnd, ID_VISION_LANGS),
        vision_limit: vision_limit as u32,
        engine: Engine::ALL[(SendMessageW(GetDlgItem(hwnd, ID_ENGINE), CB_GETCURSEL_, 0, 0).max(0) as usize).min(2)],
        llama_server: read_text(hwnd, ID_LLAMA),
        fluid_model: or(ID_MODEL, defaults.fluid_model),
        fluid_port: old.fluid_port,
        fluid_idle_min: idle as u32,
        gemini_key: Secret(read_text(hwnd, ID_GEMINI_KEY)),
        gemini_model: or(ID_GEMINI_MODEL, defaults.gemini_model),
        anthropic_key: Secret(read_text(hwnd, ID_ANTHROPIC_KEY)),
        anthropic_model: or(ID_ANTHROPIC_MODEL, defaults.anthropic_model),
        everything_exe: or(ID_EVERYTHING_EXE, defaults.everything_exe),
        seven_zip: or(ID_SEVEN_ZIP, defaults.seven_zip),
        terminal_skip: read_text(hwnd, ID_TERMINAL_SKIP),
    };
    let keys: Vec<Hotkey> = crate::hotkey_list(&new).iter().map(|h| h.1).filter(|h| h.vk != 0).collect();
    if (1..keys.len()).any(|i| keys[..i].contains(&keys[i])) {
        status(hwnd, "Each shortcut must be different.");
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
                id if [ID_LLAMA, ID_MODEL, ID_EVERYTHING_EXE, ID_SEVEN_ZIP].contains(&(id - BROWSE)) => browse(hwnd, id - BROWSE),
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
