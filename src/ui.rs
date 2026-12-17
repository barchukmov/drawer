//! Tray icon, notifications, and starting the settings window (a separate
//! GPUI process, see `settings_ui`).

use crate::settings;
use std::cell::Cell;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const WM_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;
const CMD_SETTINGS: usize = 10;
const CMD_QUIT: usize = 11;
const CMD_CALIBRATE: usize = 12;
/// Polls whether the settings process has exited.
pub const TIMER_SETTINGS: usize = 2;
pub const BLUE: (u32, u32, u32) = (0x25, 0x63, 0xEB);
const ORANGE: (u32, u32, u32) = (0xEA, 0x58, 0x0C);

thread_local! {
    static MAIN_WND: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static ICON: Cell<HICON> = const { Cell::new(std::ptr::null_mut()) };
    static BUSY_ICON: Cell<HICON> = const { Cell::new(std::ptr::null_mut()) };
    static BUSY_TEXT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// The running settings process, if any.
    static SETTINGS_PROC: Cell<HANDLE> = const { Cell::new(std::ptr::null_mut()) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

// ---------------------------------------------------------------- icon ----

// Tray icons are drawn at runtime from `logo_pixels`.
/// drawer's logo, a white "D" on a rounded tile, as top-down 0xAARRGGBB
/// pixels. The same drawing is the tray icon, the exe/taskbar icon
/// (assets/drawer.ico, made by the `write_logo_assets` test) and the toast's.
pub fn logo_pixels(size: i32, (bg_r, bg_g, bg_b): (u32, u32, u32)) -> Vec<u32> {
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
        let font = CreateFontW(-(size * 4 / 5), 0, 0, 0, FW_BOLD as i32, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, ANTIALIASED_QUALITY as u32, 0, face.as_ptr());
        let oldf = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FFFFFF);
        let mut rc = RECT { left: 0, top: 0, right: size, bottom: size - size / 16 };
        let glyph = wide("D");
        DrawTextW(dc, glyph.as_ptr(), -1, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        GdiFlush();
        let px = std::slice::from_raw_parts(bits as *const u32, (size * size) as usize);
        let r = size as f32 / 4.0;
        let mut out = vec![0u32; px.len()];
        for y in 0..size {
            for x in 0..size {
                let i = (y * size + x) as usize;
                let cov = (px[i] >> 8) & 0xFF;
                // rounded corners, with a softened edge
                let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                let dx = (r - cx).max(cx - (size as f32 - r)).max(0.0);
                let dy = (r - cy).max(cy - (size as f32 - r)).max(0.0);
                let edge = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                if edge <= 0.0 {
                    continue;
                }
                let a = (edge * 255.0) as u32;
                let mix = |bg: u32| (bg * (255 - cov) + 255 * cov) / 255;
                out[i] = (a << 24) | (mix(bg_r) << 16) | (mix(bg_g) << 8) | mix(bg_b);
            }
        }
        SelectObject(dc, oldf);
        DeleteObject(font);
        SelectObject(dc, old);
        DeleteObject(color);
        DeleteDC(dc);
        out
    }
}

/// The logo as an icon handle (alpha-blended edges).
pub fn make_icon(size: i32, bg: (u32, u32, u32)) -> HICON {
    let px = logo_pixels(size, bg);
    unsafe {
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = size;
        bi.bmiHeader.biHeight = -size;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(std::ptr::null_mut(), &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
        let mask = CreateBitmap(size, size, 1, 1, std::ptr::null());
        let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info);
        DeleteObject(mask);
        DeleteObject(color);
        icon
    }
}

#[cfg(test)]
mod logo_tests {
    /// Regenerates assets/drawer.ico (embedded in the exe by build.rs) and
    /// assets/logo-*.rgba from the same drawing as the tray icon.
    /// Run: cargo test write_logo_assets -- --ignored
    #[test]
    #[ignore]
    fn write_logo_assets() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        std::fs::create_dir_all(&dir).unwrap();
        let sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256];
        // ICO with 32-bit BMP entries
        let mut ico = Vec::new();
        ico.extend([0u8, 0, 1, 0]);
        ico.extend((sizes.len() as u16).to_le_bytes());
        let mut images = Vec::new();
        for &s in &sizes {
            let px = super::logo_pixels(s, super::BLUE);
            let mut img = Vec::new();
            img.extend(40u32.to_le_bytes());
            img.extend((s as i32).to_le_bytes());
            img.extend((s as i32 * 2).to_le_bytes());
            img.extend(1u16.to_le_bytes());
            img.extend(32u16.to_le_bytes());
            img.extend([0u8; 24]);
            for y in (0..s).rev() {
                for x in 0..s {
                    img.extend(px[(y * s + x) as usize].to_le_bytes());
                }
            }
            let row = ((s + 31) / 32 * 4) as usize;
            img.extend(vec![0u8; row * s as usize]); // AND mask: alpha decides
            images.push((s, img));
        }
        let mut offset = 6 + 16 * sizes.len() as u32;
        for (s, img) in &images {
            let d = if *s >= 256 { 0 } else { *s as u8 };
            ico.extend([d, d, 0, 0]);
            ico.extend(1u16.to_le_bytes());
            ico.extend(32u16.to_le_bytes());
            ico.extend((img.len() as u32).to_le_bytes());
            ico.extend(offset.to_le_bytes());
            offset += img.len() as u32;
        }
        for (_, img) in &images {
            ico.extend(img);
        }
        std::fs::write(dir.join("drawer.ico"), ico).unwrap();
        // raw pixels for the PNG used in the settings header
        let px = super::logo_pixels(128, super::BLUE);
        let bytes: Vec<u8> = px.iter().flat_map(|p| p.to_le_bytes()).collect();
        std::fs::write(std::env::temp_dir().join("drawer-logo-128.bgra"), bytes).unwrap();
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
        Some(t) => format!("Drawer — {t}"),
        None => format!("Drawer — {} language, {} caps", settings::describe(s.lang), settings::describe(s.caps)),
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
    if text.is_none() {
        crate::toast::end_progress();
    }
}

#[derive(Clone, Copy)]
pub enum Kind {
    Info,
    Error,
}

/// A result or error, as drawer's on-screen toast (Windows notifications
/// are easy to miss or muted).
pub fn notify(text: &str, kind: Kind) {
    crate::toast::show(text, match kind {
        Kind::Info => crate::toast::Kind::Done,
        Kind::Error => crate::toast::Kind::Error,
    });
}

/// A step of a job in progress: tray icon turns orange and the toast says it.
pub fn progress(text: &str) {
    set_busy(Some(text));
    crate::toast::show(text, crate::toast::Kind::Progress);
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

fn focus_settings_window() {
    let title = wide(crate::SETTINGS_TITLE);
    let h = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if !h.is_null() {
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            SetForegroundWindow(h);
        }
    }
}

/// Opens the settings window (`drawer.exe --settings-ui`). It pauses our
/// shortcuts while it records one and asks us to reload after each change.
pub fn open_settings() {
    if !SETTINGS_PROC.get().is_null() {
        focus_settings_window();
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd: Vec<u16> = format!("\"{}\" --settings-ui", exe.display()).encode_utf16().chain([0]).collect();
    unsafe {
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        if CreateProcessW(std::ptr::null(), cmd.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, 0, std::ptr::null(), std::ptr::null(), &si, &mut pi) == 0 {
            crate::log!("starting the settings window failed ({})", GetLastError());
            notify("Could not open the settings window", Kind::Error);
            return;
        }
        CloseHandle(pi.hThread);
        // Let the new process take the foreground.
        AllowSetForegroundWindow(pi.dwProcessId);
        SETTINGS_PROC.set(pi.hProcess);
        SetTimer(MAIN_WND.get(), TIMER_SETTINGS, 300, None);
    }
}

/// Closes the settings window when drawer quits: asks it to close (every
/// change is already saved), and ends it if it hasn't within a second and a half.
pub fn close_settings() {
    let title = wide(crate::SETTINGS_TITLE);
    let h = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if !h.is_null() {
        unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
    }
    let p = SETTINGS_PROC.get();
    if p.is_null() {
        return;
    }
    unsafe {
        if WaitForSingleObject(p, 1500) != WAIT_OBJECT_0 {
            TerminateProcess(p, 0);
        }
        CloseHandle(p);
    }
    SETTINGS_PROC.set(std::ptr::null_mut());
}

/// WM_TIMER: once the settings window has closed, make sure shortcuts are on
/// (it may have closed mid-recording) and load what it saved.
pub fn check_settings_closed() {
    let p = SETTINGS_PROC.get();
    if p.is_null() || unsafe { WaitForSingleObject(p, 0) } != WAIT_OBJECT_0 {
        return;
    }
    unsafe {
        CloseHandle(p);
        KillTimer(MAIN_WND.get(), TIMER_SETTINGS);
    }
    SETTINGS_PROC.set(std::ptr::null_mut());
    crate::resume_hotkeys();
    crate::reload_settings(MAIN_WND.get());
}
