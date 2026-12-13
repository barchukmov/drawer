//! drawer's own screen snip. The screen is captured the instant the shortcut
//! fires and shown frozen and dimmed over every monitor; the user drags a
//! rectangle (shown undimmed) and the pixels come straight from the capture.
//! No Snipping Tool start-up, and no clipboard round trip that can race with
//! clipboard managers.
//!
//! Esc, a right click, or a click without dragging cancels.

use std::cell::{Cell, RefCell};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "DrawerSnip";
/// How dark the frozen screen gets outside the selection (0-255).
const DIM: u8 = 110;
const HINT: &str = "Drag over the text to read  ·  Esc to cancel";

/// A memory DC with its own bitmap selected.
struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
}

impl Canvas {
    unsafe fn new(screen: HDC, w: i32, h: i32) -> Canvas {
        let dc = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bmp);
        Canvas { dc, bmp, old }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

struct Shot {
    /// Virtual-screen origin and size, in physical pixels.
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    /// The screen as captured.
    clear: Canvas,
    /// The same, dimmed.
    dim: Canvas,
    /// Back buffer for flicker-free painting.
    buf: Canvas,
    font: HFONT,
}

impl Drop for Shot {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.font) };
    }
}

thread_local! {
    static SHOT: RefCell<Option<Shot>> = const { RefCell::new(None) };
    /// Drag anchor and current point, in window coordinates.
    static DRAG: Cell<Option<(POINT, POINT)>> = const { Cell::new(None) };
    /// Set when the user is done: Some(rect) selected, None cancelled.
    static DONE: Cell<Option<Option<RECT>>> = const { Cell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

unsafe fn capture() -> Option<Shot> {
    let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
    let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if w <= 0 || h <= 0 {
        return None;
    }
    let screen = GetDC(std::ptr::null_mut());
    let clear = Canvas::new(screen, w, h);
    BitBlt(clear.dc, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT);
    let dim = Canvas::new(screen, w, h);
    BitBlt(dim.dc, 0, 0, w, h, clear.dc, 0, 0, SRCCOPY);
    let black = Canvas::new(screen, 1, 1);
    PatBlt(black.dc, 0, 0, 1, 1, BLACKNESS);
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: DIM, AlphaFormat: 0 };
    AlphaBlend(dim.dc, 0, 0, w, h, black.dc, 0, 0, 1, 1, blend);
    let buf = Canvas::new(screen, w, h);
    ReleaseDC(std::ptr::null_mut(), screen);
    let face = wide("Segoe UI");
    let font = CreateFontW(-22, 0, 0, 0, FW_SEMIBOLD as i32, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0, face.as_ptr());
    Some(Shot { x, y, w, h, clear, dim, buf, font })
}

fn selection() -> Option<RECT> {
    let (a, b) = DRAG.get()?;
    Some(RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) })
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    SHOT.with_borrow(|shot| {
        let Some(s) = shot else { return };
        let dc = s.buf.dc;
        BitBlt(dc, 0, 0, s.w, s.h, s.dim.dc, 0, 0, SRCCOPY);
        match selection() {
            Some(r) if r.right > r.left && r.bottom > r.top => {
                BitBlt(dc, r.left, r.top, r.right - r.left, r.bottom - r.top, s.clear.dc, r.left, r.top, SRCCOPY);
                let brush = CreateSolidBrush(0x00EB6325); // drawer blue (BGR)
                let outer = RECT { left: r.left - 1, top: r.top - 1, right: r.right + 1, bottom: r.bottom + 1 };
                FrameRect(dc, &outer, brush);
                DeleteObject(brush);
            }
            _ => {
                // Hint on the monitor under the cursor.
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
                let mut mi: MONITORINFO = std::mem::zeroed();
                mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                GetMonitorInfoW(mon, &mut mi);
                let old = SelectObject(dc, s.font);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, 0x00FFFFFF);
                let text = wide(HINT);
                let mut rc = RECT { left: mi.rcMonitor.left - s.x, top: mi.rcMonitor.top - s.y + 40, right: mi.rcMonitor.right - s.x, bottom: mi.rcMonitor.top - s.y + 80 };
                DrawTextW(dc, text.as_ptr(), -1, &mut rc, DT_CENTER | DT_SINGLELINE | DT_VCENTER);
                SelectObject(dc, old);
            }
        }
        BitBlt(hdc, 0, 0, s.w, s.h, dc, 0, 0, SRCCOPY);
    });
    EndPaint(hwnd, &ps);
}

fn point(lp: LPARAM) -> POINT {
    POINT { x: (lp & 0xFFFF) as i16 as i32, y: ((lp >> 16) & 0xFFFF) as i16 as i32 }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_CROSS));
            1
        }
        WM_LBUTTONDOWN => {
            let p = point(lp);
            DRAG.set(Some((p, p)));
            SetCapture(hwnd);
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_MOUSEMOVE => {
            if let Some((a, _)) = DRAG.get() {
                DRAG.set(Some((a, point(lp))));
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            let r = selection().filter(|r| r.right - r.left >= 4 && r.bottom - r.top >= 4);
            DONE.set(Some(r));
            0
        }
        WM_RBUTTONUP => {
            DONE.set(Some(None));
            0
        }
        WM_KEYDOWN if wp == VK_ESCAPE as usize => {
            DONE.set(Some(None));
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Copies `r` (window coordinates) out of the capture as PNG.
unsafe fn crop(s: &Shot, r: RECT) -> Result<Vec<u8>, String> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let screen = GetDC(std::ptr::null_mut());
    let dc = CreateCompatibleDC(screen);
    let bmp = CreateCompatibleBitmap(screen, w, h);
    ReleaseDC(std::ptr::null_mut(), screen);
    let old = SelectObject(dc, bmp);
    BitBlt(dc, 0, 0, w, h, s.clear.dc, r.left, r.top, SRCCOPY);
    SelectObject(dc, old);
    DeleteDC(dc);
    let png = crate::ocr::hbitmap_to_png(bmp);
    DeleteObject(bmp);
    png
}

/// Shows the snip overlay and returns the selected region as PNG, or None if
/// the user cancelled or `abort` became true (another shortcut was pressed).
/// Runs a nested message loop on the UI thread.
pub fn select(abort: impl Fn() -> bool) -> Result<Option<Vec<u8>>, String> {
    unsafe {
        // Keep a leftover toast out of the capture.
        crate::toast::hide();
        crate::pump_for(30);
        let shot = capture().ok_or("Could not capture the screen")?;
        let (x, y, w, h) = (shot.x, shot.y, shot.w, shot.h);
        SHOT.set(Some(shot));
        DRAG.set(None);
        DONE.set(None);

        let inst = GetModuleHandleW(std::ptr::null());
        let class = wide(CLASS);
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(proc);
        wc.hInstance = inst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc); // fails harmlessly once registered
        let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class.as_ptr(), class.as_ptr(), WS_POPUP | WS_VISIBLE, x, y, w, h, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
        if hwnd.is_null() {
            SHOT.set(None);
            return Err("Could not open the snip overlay".into());
        }
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
        crate::pump_until(10 * 60_000, || DONE.get().is_some() || abort());
        let picked = DONE.take().flatten();
        ShowWindow(hwnd, SW_HIDE);
        DestroyWindow(hwnd);
        let shot = SHOT.take().expect("snip capture");
        match picked {
            Some(r) => crop(&shot, r).map(Some),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Capture + crop without showing the overlay.
    #[test]
    fn capture_and_crop_to_png() {
        unsafe {
            let s = capture().expect("capture");
            assert!(s.w > 0 && s.h > 0);
            let png = crop(&s, RECT { left: 10, top: 10, right: 210, bottom: 110 }).unwrap();
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            // IHDR width/height
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 200);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 100);
        }
    }
}
