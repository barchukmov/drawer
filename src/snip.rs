//! drawer's own screen snip. The screen is captured the instant the shortcut
//! fires and shown frozen and dimmed over every monitor; the user drags a
//! rectangle (shown undimmed, with a thin rounded outline) and the pixels come straight from the capture.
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
/// How strongly the frozen screen is dimmed outside the selection (0-255).
const DIM: u8 = 120;
/// The dimming and outline colours, 0xRRGGBB: the dark background and text
/// of the Settings window and spotlight bar. The same in light mode, since
/// the outline always sits on the dimmed screen.
const SCRIM: u32 = 0x0A0A0A;
const OUTLINE: u32 = 0xFAFAFA;
/// Corner radius and outline width of the selection, at 96 dpi.
const RADIUS: f32 = 6.0;
const STROKE: f32 = 1.0;

/// A memory DC with its own 32-bit bitmap selected.
struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    /// The bitmap's pixels, 0x00RRGGBB, top row first.
    bits: *mut u32,
}

impl Canvas {
    unsafe fn new(screen: HDC, w: i32, h: i32) -> Option<Canvas> {
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(screen, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(screen);
        let old = SelectObject(dc, bmp);
        Some(Canvas { dc, bmp, old, bits: bits as *mut u32 })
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
    let shot = Shot::new(screen, x, y, w, h, |dc| {
        BitBlt(dc, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT);
    });
    ReleaseDC(std::ptr::null_mut(), screen);
    shot
}

impl Shot {
    /// `draw` puts the screen's content on the DC it is given.
    unsafe fn new(screen: HDC, x: i32, y: i32, w: i32, h: i32, draw: impl FnOnce(HDC)) -> Option<Shot> {
        let clear = Canvas::new(screen, w, h)?;
        let dim = Canvas::new(screen, w, h)?;
        let scrim = Canvas::new(screen, 1, 1)?;
        let buf = Canvas::new(screen, w, h)?;
        draw(clear.dc);
        BitBlt(dim.dc, 0, 0, w, h, clear.dc, 0, 0, SRCCOPY);
        GdiFlush();
        *scrim.bits = SCRIM;
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: DIM, AlphaFormat: 0 };
        AlphaBlend(dim.dc, 0, 0, w, h, scrim.dc, 0, 0, 1, 1, blend);
        Some(Shot { x, y, w, h, clear, dim, buf })
    }

    /// Draws the overlay into the back buffer: the dimmed screen, with the
    /// selection undimmed inside a thin rounded outline.
    unsafe fn compose(&self, sel: Option<RECT>, scale: f32) {
        BitBlt(self.buf.dc, 0, 0, self.w, self.h, self.dim.dc, 0, 0, SRCCOPY);
        let Some(r) = sel.filter(|r| r.right > r.left && r.bottom > r.top) else { return };
        BitBlt(self.buf.dc, r.left, r.top, r.right - r.left, r.bottom - r.top, self.clear.dc, r.left, r.top, SRCCOPY);
        // GDI can't antialias, so the outline and corners are blended here.
        GdiFlush();
        let stroke = (STROKE * scale).round().max(1.0);
        let t = stroke as i32;
        let o = RECT { left: r.left - t, top: r.top - t, right: r.right + t, bottom: r.bottom + t };
        let half = ((o.right - o.left) as f32 / 2.0, (o.bottom - o.top) as f32 / 2.0);
        let center = (o.left as f32 + half.0, o.top as f32 + half.1);
        let radius = (RADIUS * scale + stroke).min(half.0).min(half.1);
        let corner = radius.ceil() as i32;
        for y in o.top.max(0)..o.bottom.min(self.h) {
            let from_edge = (y - o.top).min(o.bottom - 1 - y);
            // Whole rows along the top and bottom, else only the two ends.
            let ends = if from_edge < t { o.right - o.left } else if from_edge < corner { corner } else { t };
            let left_end = (o.left + ends).min(o.right);
            let right_start = (o.right - ends).max(left_end);
            for x in (o.left..left_end).chain(right_start..o.right) {
                if x < 0 || x >= self.w {
                    continue;
                }
                // Distance to the outline's outer edge (negative inside).
                let qx = (x as f32 + 0.5 - center.0).abs() - half.0 + radius;
                let qy = (y as f32 + 0.5 - center.1).abs() - half.1 + radius;
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
                let i = y as usize * self.w as usize + x as usize;
                let edge = mix(*self.dim.bits.add(i), OUTLINE, 0.5 - d);
                *self.buf.bits.add(i) = mix(edge, *self.clear.bits.add(i), 0.5 - (d + stroke));
            }
        }
    }
}

/// `a` blended towards `b` (both 0xRRGGBB) by `k`, clamped to 0..=1.
fn mix(a: u32, b: u32, k: f32) -> u32 {
    let k = k.clamp(0.0, 1.0);
    [16, 8, 0].into_iter().fold(0, |out, shift| {
        let (a, b) = ((a >> shift & 0xFF) as f32, (b >> shift & 0xFF) as f32);
        out | ((a + (b - a) * k).round() as u32) << shift
    })
}

/// Display scale of the monitor the drag started on.
unsafe fn drag_scale(s: &Shot) -> f32 {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    let Some((a, _)) = DRAG.get() else { return 1.0 };
    let mon = MonitorFromPoint(POINT { x: a.x + s.x, y: a.y + s.y }, MONITOR_DEFAULTTONEAREST);
    let (mut dx, mut dy) = (96u32, 96u32);
    GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    dx.max(96) as f32 / 96.0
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
        s.compose(selection(), drag_scale(s));
        BitBlt(hdc, 0, 0, s.w, s.h, s.buf.dc, 0, 0, SRCCOPY);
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
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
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

/// Copies `r` (window coordinates) out of `src` as PNG.
unsafe fn crop(src: HDC, r: RECT) -> Result<Vec<u8>, String> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let screen = GetDC(std::ptr::null_mut());
    let dc = CreateCompatibleDC(screen);
    let bmp = CreateCompatibleBitmap(screen, w, h);
    ReleaseDC(std::ptr::null_mut(), screen);
    let old = SelectObject(dc, bmp);
    BitBlt(dc, 0, 0, w, h, src, r.left, r.top, SRCCOPY);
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
            Some(r) => crop(shot.clear.dc, r).map(Some),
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
            let png = crop(s.clear.dc, RECT { left: 10, top: 10, right: 210, bottom: 110 }).unwrap();
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            // IHDR width/height
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 200);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 100);
        }
    }

    /// A stand-in screen: white with dark stripes, like lines of text.
    unsafe fn page(w: i32, h: i32) -> Shot {
        let screen = GetDC(std::ptr::null_mut());
        let shot = Shot::new(screen, 0, 0, w, h, |dc| {
            PatBlt(dc, 0, 0, w, h, WHITENESS);
            for y in (20..h).step_by(24) {
                PatBlt(dc, 24, y, w - 48, 8, BLACKNESS);
            }
        });
        ReleaseDC(std::ptr::null_mut(), screen);
        shot.expect("canvas")
    }

    #[test]
    fn selection_is_clear_inside_a_rounded_outline() {
        unsafe {
            let s = page(200, 120);
            s.compose(Some(RECT { left: 40, top: 30, right: 160, bottom: 90 }), 1.0);
            GdiFlush();
            let at = |c: &Canvas, x: usize, y: usize| *c.bits.add(y * 200 + x) & 0xFFFFFF;
            assert_eq!(at(&s.buf, 100, 60), at(&s.clear, 100, 60)); // inside
            assert_eq!(at(&s.buf, 10, 10), at(&s.dim, 10, 10)); // outside
            assert_ne!(at(&s.dim, 10, 10), at(&s.clear, 10, 10));
            for (x, y) in [(100, 29), (100, 90), (39, 60), (160, 60)] {
                assert_eq!(at(&s.buf, x, y), OUTLINE, "edge {x},{y}");
            }
            for (x, y) in [(39, 29), (160, 29), (39, 90), (160, 90)] {
                assert_eq!(at(&s.buf, x, y), at(&s.dim, x, y), "corner {x},{y}");
            }
            // Tiny and off-screen selections stay in bounds.
            s.compose(Some(RECT { left: 0, top: 0, right: 1, bottom: 1 }), 2.0);
            s.compose(Some(RECT { left: -5, top: -5, right: 205, bottom: 125 }), 1.5);
        }
    }

    /// Writes the overlay over a stand-in page to $SNIP_PREVIEW, for looking
    /// at. Nothing is shown on screen.
    /// Run: cargo test snip_preview -- --ignored
    #[test]
    #[ignore]
    fn snip_preview() {
        unsafe {
            let s = page(480, 260);
            s.compose(Some(RECT { left: 90, top: 60, right: 380, bottom: 190 }), 1.5);
            let png = crop(s.buf.dc, RECT { left: 0, top: 0, right: s.w, bottom: s.h }).unwrap();
            std::fs::write(std::env::var("SNIP_PREVIEW").unwrap(), png).unwrap();
        }
    }
}
