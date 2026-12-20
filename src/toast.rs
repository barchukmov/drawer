//! Drawer's on-screen status card: a small toast in the bottom-right
//! corner of the monitor under the mouse, in the Settings window's colours
//! (light or dark, following Windows). It never takes focus (so a paste
//! into the user's app is unaffected) and is drawn by us, so it shows even
//! when Windows notifications are muted.

use std::cell::{Cell, RefCell};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "DrawerToast";
const TIMER_HIDE: usize = 1;
const TIMER_DOTS: usize = 2;
const DONE_MS: u32 = 2200;
const ERROR_MS: u32 = 6000;
/// News nobody is waiting for needs longer to be noticed.
const NEWS_MS: u32 = 6000;
/// Logo size, at 96 dpi.
const LOGO: i32 = 20;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// Work in progress: stays up, with animated dots, until replaced.
    Progress,
    Done,
    /// Something that happened by itself (an update).
    News,
    Error,
}

thread_local! {
    static HWND_: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static TEXT: RefCell<String> = const { RefCell::new(String::new()) };
    static KIND: Cell<Kind> = const { Cell::new(Kind::Done) };
    static DOTS: Cell<u32> = const { Cell::new(0) };
    static FONT: Cell<HFONT> = const { Cell::new(std::ptr::null_mut()) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn scale(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

fn label() -> String {
    let t = TEXT.with_borrow(|t| t.clone());
    if KIND.get() == Kind::Progress {
        let t = t.trim_end_matches('…').to_string();
        format!("{t}{}", ".".repeat(1 + DOTS.get() as usize % 3))
    } else {
        t
    }
}

unsafe fn font(dpi: u32) -> HFONT {
    if FONT.get().is_null() {
        let face = wide("Segoe UI");
        FONT.set(CreateFontW(-scale(15, dpi), 0, 0, 0, FW_MEDIUM as i32, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0, face.as_ptr()));
    }
    FONT.get()
}

/// Whether Windows apps are in light mode (the Settings window follows the same switch).
fn light_mode() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut v: u32 = 0;
    let mut n = std::mem::size_of::<u32>() as u32;
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut v as *mut u32 as *mut _, &mut n) } == 0;
    ok && v != 0
}

/// `0xRRGGBB` to a GDI `COLORREF` (`0x00BBGGRR`).
const fn rgb(c: u32) -> u32 {
    ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
}

/// The Settings window's colours (gpui-kit's default theme, neutral palette):
/// background, border, text, error text.
fn colors() -> (u32, u32, u32, u32) {
    if light_mode() {
        (rgb(0xFFFFFF), rgb(0xE5E5E5), rgb(0x0A0A0A), rgb(0xDC2626))
    } else {
        (rgb(0x0A0A0A), rgb(0x262626), rgb(0xFAFAFA), rgb(0xF87171))
    }
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rc);
    let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96);
    let (bg_color, border_color, text_color, error_color) = colors();
    // The card: background with a 1px border, rounded like the window region.
    let bg = CreateSolidBrush(bg_color);
    let pen = CreatePen(PS_SOLID, 1, border_color);
    let (old_brush, old_pen) = (SelectObject(hdc, bg), SelectObject(hdc, pen));
    let r = scale(10, dpi);
    RoundRect(hdc, 0, 0, rc.right, rc.bottom, r, r);
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    DeleteObject(bg);
    DeleteObject(pen);
    // drawer's logo, then the text (errors in a soft red)
    let s = scale(LOGO, dpi);
    let pad = scale(12, dpi);
    let icon = crate::ui::make_icon(s, crate::ui::BLUE);
    DrawIconEx(hdc, pad, (rc.bottom - s) / 2, icon, s, s, 0, std::ptr::null_mut(), DI_NORMAL);
    DestroyIcon(icon);
    let old = SelectObject(hdc, font(dpi));
    SetBkMode(hdc, TRANSPARENT as i32);
    SetTextColor(hdc, if KIND.get() == Kind::Error { error_color } else { text_color });
    let text = wide(&label());
    let mut tr = RECT { left: pad + s + scale(10, dpi), top: 0, right: rc.right - scale(16, dpi), bottom: rc.bottom };
    DrawTextW(hdc, text.as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
    SelectObject(hdc, old);
    EndPaint(hwnd, &ps);
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_TIMER if wp == TIMER_HIDE => {
            hide();
            0
        }
        WM_TIMER if wp == TIMER_DOTS => {
            DOTS.set(DOTS.get() + 1);
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        // Clicking the toast dismisses it.
        WM_LBUTTONUP => {
            hide();
            0
        }
        WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn window() -> HWND {
    if HWND_.get().is_null() {
        let inst = GetModuleHandleW(std::ptr::null());
        let class = wide(CLASS);
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(proc);
        wc.hInstance = inst;
        wc.lpszClassName = class.as_ptr();
        wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_HAND);
        RegisterClassW(&wc);
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        HWND_.set(CreateWindowExW(ex, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 10, 10, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null()));
    }
    HWND_.get()
}

/// Shows (or updates) the toast.
pub fn show(text: &str, kind: Kind) {
    unsafe {
        let hwnd = window();
        if hwnd.is_null() {
            return;
        }
        TEXT.set(text.to_string());
        KIND.set(kind);
        DOTS.set(0);
        // Size to the text, on the monitor under the mouse.
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        windows_sys::Win32::UI::HiDpi::GetDpiForMonitor(mon, windows_sys::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let dpi = dpi_x.max(96);
        let dc = GetDC(hwnd);
        let old = SelectObject(dc, font(dpi));
        let measure = wide(&format!("{text}..."));
        let mut tr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        DrawTextW(dc, measure.as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_CALCRECT | DT_NOPREFIX);
        SelectObject(dc, old);
        ReleaseDC(hwnd, dc);
        let w = (tr.right + scale(LOGO + 50, dpi)).clamp(scale(200, dpi), scale(560, dpi));
        let h = scale(44, dpi);
        let margin = scale(20, dpi);
        let x = mi.rcWork.right - w - margin;
        let y = mi.rcWork.bottom - h - margin;
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        if kind == Kind::News {
            crate::log!("toast {text:?} at {x},{y} {w}x{h}, visible: {}", IsWindowVisible(hwnd) != 0);
        }
        let r = scale(10, dpi);
        SetWindowRgn(hwnd, CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r), 1);
        InvalidateRect(hwnd, std::ptr::null(), 1);
        UpdateWindow(hwnd);
        KillTimer(hwnd, TIMER_HIDE);
        KillTimer(hwnd, TIMER_DOTS);
        match kind {
            Kind::Progress => {
                SetTimer(hwnd, TIMER_DOTS, 400, None);
            }
            Kind::Done => {
                SetTimer(hwnd, TIMER_HIDE, DONE_MS, None);
            }
            Kind::News => {
                SetTimer(hwnd, TIMER_HIDE, NEWS_MS, None);
            }
            Kind::Error => {
                SetTimer(hwnd, TIMER_HIDE, ERROR_MS, None);
            }
        }
    }
}

/// Hides the toast if it is showing progress (the job ended without a result
/// worth announcing, e.g. a cancelled snip).
pub fn end_progress() {
    if KIND.get() == Kind::Progress {
        hide();
    }
}

pub fn hide() {
    let hwnd = HWND_.get();
    if !hwnd.is_null() {
        unsafe {
            KillTimer(hwnd, TIMER_HIDE);
            KillTimer(hwnd, TIMER_DOTS);
            ShowWindow(hwnd, SW_HIDE);
        }
    }
    KIND.set(Kind::Done);
}

#[cfg(test)]
mod tests {
    /// Shows the toast briefly and saves a screenshot of the corner it's in.
    #[test]
    #[ignore]
    fn render_preview() {
        use windows_sys::Win32::Graphics::Gdi::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe { windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let out = std::env::var("TOAST_PREVIEW_DIR").unwrap();
        for (i, (text, kind)) in [("Reading text…", super::Kind::Progress), ("✓ Read, cleaned and copied (288 characters)", super::Kind::Done), ("Vision: API key not valid. Please pass a valid API key.", super::Kind::Error)].into_iter().enumerate() {
            super::show(text, kind);
            crate::pump_for(250);
            unsafe {
                let h = super::HWND_.get();
                let mut r: windows_sys::Win32::Foundation::RECT = std::mem::zeroed();
                GetWindowRect(h, &mut r);
                let (w, hh) = (r.right - r.left + 40, r.bottom - r.top + 40);
                let screen = GetDC(std::ptr::null_mut());
                let dc = CreateCompatibleDC(screen);
                let bmp = CreateCompatibleBitmap(screen, w, hh);
                let old = SelectObject(dc, bmp);
                BitBlt(dc, 0, 0, w, hh, screen, r.left - 20, r.top - 20, SRCCOPY);
                SelectObject(dc, old);
                DeleteDC(dc);
                ReleaseDC(std::ptr::null_mut(), screen);
                let png = crate::ocr::hbitmap_to_png(bmp).unwrap();
                std::fs::write(format!("{out}/toast{i}.png"), png).unwrap();
            }
        }
        super::hide();
    }
}
