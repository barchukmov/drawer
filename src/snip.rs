//! drawer's own screen snip. The screen is captured the instant the shortcut
//! fires and shown frozen and dimmed over every monitor; the user drags a
//! rectangle (shown undimmed, with a thin rounded outline) and the pixels come straight from the capture.
//! No Snipping Tool start-up, and no clipboard round trip that can race with
//! clipboard managers.
//!
//! While Ctrl is held, the window under the mouse is highlighted like a
//! selection (the whole monitor over the bare desktop), and Ctrl+click takes
//! it. A window partly under others is asked to draw itself, so that it comes
//! out whole; else its pixels too come from the frozen screen.
//!
//! Esc, a right click, or a click without dragging cancels.

use crate::platform::wait::{pump_for, pump_until};
use crate::platform::wide;
use std::cell::{Cell, RefCell};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::mpsc::{channel, TryRecvError};
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE};
use windows_sys::Win32::UI::Shell::{FOLDERID_Pictures, FOLDERID_Screenshots};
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
/// Less movement than this, in pixels, is a click.
const CLICK: i32 = 4;
/// PrintWindow's PW_RENDERFULLCONTENT: what's drawn with DirectX too.
const FULL_CONTENT: u32 = 2;
/// The shortcut's own Ctrl means a window only if it's held this long.
const HELD_MS: u128 = 500;
/// How long a window gets to draw itself before the screen's pixels do.
const PRINT_MS: u64 = 700;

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
    /// The windows as they were then, the topmost first.
    windows: Vec<Window>,
}

/// A window in the captured picture.
struct Window {
    hwnd: isize,
    /// Its visible part, in the overlay's coordinates.
    seen: RECT,
    /// GetWindowRect (screen), which is what it draws itself into.
    outer: RECT,
}

/// What the user chose: a part of the overlay, and the window it is, if one.
#[derive(Clone, Copy)]
struct Picked {
    rect: RECT,
    window: Option<usize>,
}

/// A snipped picture.
pub struct Snip {
    pub w: i32,
    pub h: i32,
    /// 0x??RRGGBB, top row first.
    px: Vec<u32>,
}

/// Saves a capture as a file of its own in `folder`, or in Windows' Screenshots.
/// Reads and writes the disk: not for a window's thread.
pub fn save(png: &[u8], folder: Option<PathBuf>) -> Result<PathBuf, String> {
    use crate::elevate::known_folder;
    let folder = match folder {
        Some(folder) if folder.is_dir() => folder,
        Some(_) => return Err("The folder for screenshots isn't there.".into()),
        None => {
            let usual = known_folder(&FOLDERID_Screenshots).or_else(|| Some(known_folder(&FOLDERID_Pictures)?.join("Screenshots")));
            let usual = usual.ok_or("Windows has no folder for screenshots.")?;
            std::fs::create_dir_all(&usual).map_err(|e| format!("It couldn't be saved as a file: {e}"))?;
            usual
        }
    };
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    let name = format!("Screenshot {:04}-{:02}-{:02} {:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let mut n = 1;
    loop {
        let path = folder.join(if n == 1 { format!("{name}.png") } else { format!("{name} ({n}).png") });
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                return match file.write_all(png) {
                    Ok(()) => Ok(path),
                    Err(e) => {
                        drop(file);
                        let _ = std::fs::remove_file(&path); // half of it is no picture
                        Err(format!("It couldn't be saved as a file: {e}"))
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
            Err(e) => return Err(format!("It couldn't be saved as a file: {e}")),
        }
    }
}

impl Snip {
    pub fn png(&self) -> Result<Vec<u8>, String> {
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let canvas = Canvas::new(screen, self.w, self.h);
            ReleaseDC(std::ptr::null_mut(), screen);
            let canvas = canvas.ok_or("Could not copy the picture")?;
            std::ptr::copy_nonoverlapping(self.px.as_ptr(), canvas.bits, self.px.len());
            crop(canvas.dc, RECT { left: 0, top: 0, right: self.w, bottom: self.h })
        }
    }

    /// CF_DIB's bytes (24 bits, bottom row first), for programs that don't
    /// take PNG.
    pub fn dib(&self) -> Vec<u8> {
        let stride = (self.w as usize * 3).div_ceil(4) * 4;
        let size = stride * self.h as usize;
        let mut out = Vec::with_capacity(40 + size);
        // BITMAPINFOHEADER; 0 is BI_RGB.
        for v in [40, self.w as u32, self.h as u32, 1 | 24 << 16, 0, size as u32, 0, 0, 0, 0] {
            out.extend(v.to_le_bytes());
        }
        for row in self.px.chunks_exact(self.w as usize).rev() {
            let from = out.len();
            for p in row {
                out.extend_from_slice(&p.to_le_bytes()[..3]);
            }
            out.resize(from + stride, 0);
        }
        out
    }
}

thread_local! {
    static SHOT: RefCell<Option<Shot>> = const { RefCell::new(None) };
    /// Drag anchor and current point, in window coordinates.
    static DRAG: Cell<Option<(POINT, POINT)>> = const { Cell::new(None) };
    /// Whether Ctrl was down when the drag began.
    static CTRL_PRESS: Cell<bool> = const { Cell::new(false) };
    /// When the overlay opened, while the shortcut's Ctrl is still down.
    static SHORTCUT_CTRL: Cell<Option<Instant>> = const { Cell::new(None) };
    /// What is highlighted now, to repaint only when that changes.
    static SHOWN: Cell<Option<[i32; 4]>> = const { Cell::new(None) };
    /// Set when the user is done: Some chosen, None cancelled.
    static DONE: Cell<Option<Option<Picked>>> = const { Cell::new(None) };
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
    let mut shot = Shot::new(screen, x, y, w, h, |dc| {
        BitBlt(dc, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT);
    });
    ReleaseDC(std::ptr::null_mut(), screen);
    if let Some(s) = &mut shot {
        // Now, before the overlay: these are the windows in the picture.
        s.windows = windows(RECT { left: x, top: y, right: x + w, bottom: y + h });
    }
    shot
}

/// The windows one can see and click, the topmost first; `screen` is the
/// virtual screen. Not the desktop: a click there takes the monitor.
unsafe fn windows(screen: RECT) -> Vec<Window> {
    unsafe extern "system" fn each(hwnd: HWND, list: LPARAM) -> BOOL {
        (*(list as *mut Vec<HWND>)).push(hwnd);
        1
    }
    let mut all: Vec<HWND> = Vec::new();
    EnumWindows(Some(each), &mut all as *mut _ as LPARAM);
    all.into_iter().filter_map(|h| window(h, screen)).collect()
}

unsafe fn window(hwnd: HWND, screen: RECT) -> Option<Window> {
    if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
        return None;
    }
    // Cloaked: on another virtual desktop, or a suspended Store app.
    let mut cloaked = 0u32;
    DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as _, &mut cloaked as *mut _ as *mut _, 4);
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if cloaked != 0 || ex & WS_EX_TRANSPARENT != 0 {
        return None;
    }
    let (mut key, mut alpha, mut flags) = (0, 0u8, 0);
    if ex & WS_EX_LAYERED != 0 && GetLayeredWindowAttributes(hwnd, &mut key, &mut alpha, &mut flags) != 0 && flags & LWA_ALPHA != 0 && alpha == 0 {
        return None;
    }
    let mut class = [0u16; 32];
    let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
    if matches!(String::from_utf16_lossy(&class[..n.max(0) as usize]).as_str(), "Progman" | "WorkerW" | CLASS) {
        return None;
    }
    let mut outer: RECT = std::mem::zeroed();
    if GetWindowRect(hwnd, &mut outer) == 0 {
        return None;
    }
    // Without the invisible resize borders and the shadow.
    let mut frame: RECT = std::mem::zeroed();
    let size = std::mem::size_of::<RECT>() as u32;
    if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS as _, &mut frame as *mut _ as *mut _, size) != 0 {
        frame = outer;
    }
    let seen = offset(intersect(frame, screen)?, -screen.left, -screen.top);
    Some(Window { hwnd: hwnd as isize, seen, outer })
}

fn offset(r: RECT, x: i32, y: i32) -> RECT {
    RECT { left: r.left + x, top: r.top + y, right: r.right + x, bottom: r.bottom + y }
}

/// The part both cover, if any.
fn intersect(a: RECT, b: RECT) -> Option<RECT> {
    let r = RECT { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// The topmost of these (topmost first) at `p`.
fn window_at(rects: impl IntoIterator<Item = RECT>, p: POINT) -> Option<usize> {
    rects.into_iter().position(|r| p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom)
}

/// Whether one of those above the `i`th hides part of it.
fn covered(rects: impl IntoIterator<Item = RECT>, i: usize, r: RECT) -> bool {
    rects.into_iter().take(i).any(|above| intersect(above, r).is_some())
}

fn is_click(a: POINT, b: POINT) -> bool {
    (a.x - b.x).abs() < CLICK && (a.y - b.y).abs() < CLICK
}

fn between(a: POINT, b: POINT) -> RECT {
    RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) }
}

/// What letting go of the button means, pressed at `a` and released at `b`.
enum Release {
    Area(RECT),
    /// The window at `a`.
    Window,
    Cancel,
}

fn release(a: POINT, b: POINT, ctrl: bool) -> Release {
    let r = between(a, b);
    if ctrl && is_click(a, b) {
        Release::Window
    } else if r.right - r.left >= CLICK && r.bottom - r.top >= CLICK {
        Release::Area(r)
    } else {
        Release::Cancel
    }
}

/// What a Ctrl+click at `p` (overlay coordinates) would take.
unsafe fn target(s: &Shot, p: POINT) -> Option<Picked> {
    if let Some(i) = window_at(s.windows.iter().map(|w| w.seen), p) {
        return Some(Picked { rect: s.windows[i].seen, window: Some(i) });
    }
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    let mon = MonitorFromPoint(POINT { x: p.x + s.x, y: p.y + s.y }, MONITOR_DEFAULTTONEAREST);
    if GetMonitorInfoW(mon, &mut mi) == 0 {
        return None;
    }
    let all = RECT { left: 0, top: 0, right: s.w, bottom: s.h };
    intersect(offset(mi.rcMonitor, -s.x, -s.y), all).map(|rect| Picked { rect, window: None })
}

/// The mouse, in overlay coordinates.
unsafe fn cursor(s: &Shot) -> POINT {
    let mut p = POINT { x: 0, y: 0 };
    GetCursorPos(&mut p);
    POINT { x: p.x - s.x, y: p.y - s.y }
}

/// Whether Ctrl is held to pick a window, not just left from the shortcut
/// that opened the overlay: that would flash a window every time.
unsafe fn picking() -> bool {
    if GetAsyncKeyState(VK_CONTROL as i32) >= 0 {
        SHORTCUT_CTRL.set(None);
        return false;
    }
    SHORTCUT_CTRL.get().is_none_or(|since| since.elapsed().as_millis() >= HELD_MS)
}

/// What to highlight: the drag's rectangle, or with Ctrl the window.
unsafe fn shown(s: &Shot) -> Option<RECT> {
    let at = match DRAG.get() {
        Some((a, b)) if CTRL_PRESS.get() && is_click(a, b) => a,
        Some((a, b)) => return Some(between(a, b)),
        None if picking() => cursor(s),
        None => return None,
    };
    target(s, at).map(|t| t.rect)
}

/// Repaints if the highlight should be elsewhere now.
unsafe fn refresh(hwnd: HWND) {
    let now = SHOT.with_borrow(|s| s.as_ref().and_then(|s| shown(s))).map(|r| [r.left, r.top, r.right, r.bottom]);
    if SHOWN.replace(now) != now {
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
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
        Some(Shot { x, y, w, h, clear, dim, buf, windows: Vec::new() })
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

/// Display scale of the monitor the drag started on, or the mouse is on.
unsafe fn drag_scale(s: &Shot) -> f32 {
    let a = DRAG.get().map_or_else(|| cursor(s), |(a, _)| a);
    let mon = MonitorFromPoint(POINT { x: a.x + s.x, y: a.y + s.y }, MONITOR_DEFAULTTONEAREST);
    let (mut dx, mut dy) = (96u32, 96u32);
    GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    dx.max(96) as f32 / 96.0
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    SHOT.with_borrow(|shot| {
        let Some(s) = shot else { return };
        s.compose(shown(s), drag_scale(s));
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
            CTRL_PRESS.set(GetKeyState(VK_CONTROL as i32) < 0);
            SetCapture(hwnd);
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_MOUSEMOVE => {
            if let Some((a, _)) = DRAG.get() {
                DRAG.set(Some((a, point(lp))));
            }
            refresh(hwnd);
            0
        }
        // Ctrl pressed or let go with the mouse still; the timer is for when
        // the overlay didn't get the keyboard.
        WM_TIMER => {
            refresh(hwnd);
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            let picked = DRAG.get().and_then(|(a, b)| match release(a, b, CTRL_PRESS.get()) {
                Release::Area(rect) => Some(Picked { rect, window: None }),
                Release::Window => SHOT.with_borrow(|s| s.as_ref().and_then(|s| target(s, a))),
                Release::Cancel => None,
            });
            DONE.set(Some(picked));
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
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            refresh(hwnd);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// The pixels of `r` in a picture `width` wide.
unsafe fn pixels(bits: *const u32, width: i32, r: RECT) -> Snip {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let mut px = Vec::with_capacity(w as usize * h as usize);
    for y in r.top..r.bottom {
        px.extend_from_slice(std::slice::from_raw_parts(bits.add(y as usize * width as usize + r.left as usize), w as usize));
    }
    Snip { w, h, px }
}

fn all_black(px: &[u32]) -> bool {
    px.iter().all(|p| p & 0xFF_FFFF == 0)
}

/// `part` (screen coordinates) of what a window draws of itself, or None if it
/// draws nothing. Waits for the window's thread.
unsafe fn printed(hwnd: HWND, outer: RECT, part: RECT) -> Option<Snip> {
    let part = offset(intersect(part, outer)?, -outer.left, -outer.top);
    let (w, h) = (outer.right - outer.left, outer.bottom - outer.top);
    let screen = GetDC(std::ptr::null_mut());
    let canvas = Canvas::new(screen, w, h);
    ReleaseDC(std::ptr::null_mut(), screen);
    let canvas = canvas?;
    if PrintWindow(hwnd, canvas.dc, FULL_CONTENT) == 0 {
        return None;
    }
    GdiFlush();
    Some(pixels(canvas.bits, w, part)).filter(|s| !all_black(&s.px))
}

/// A covered window's own picture, if it can give one: None means the frozen
/// screen's pixels will have to do.
unsafe fn own_picture(s: &Shot, i: usize) -> Option<Snip> {
    let w = &s.windows[i];
    if !covered(s.windows.iter().map(|w| w.seen), i, w.seen) {
        return None;
    }
    let hwnd = w.hwnd as HWND;
    // A hung window would never answer; a moved one isn't as it was.
    let mut now: RECT = std::mem::zeroed();
    if IsHungAppWindow(hwnd) != 0 || IsIconic(hwnd) != 0 || GetWindowRect(hwnd, &mut now) == 0 || (now.left, now.top, now.right, now.bottom) != (w.outer.left, w.outer.top, w.outer.right, w.outer.bottom) {
        return None;
    }
    // One that Windows stretches (not DPI aware) would draw itself small.
    let (mut dx, mut dy) = (96u32, 96u32);
    GetDpiForMonitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    if GetDpiForWindow(hwnd) != dx {
        return None;
    }
    // On its own thread, with a limit: a busy program mustn't hold up drawer.
    let (tx, rx) = channel();
    let (hwnd, outer, part) = (w.hwnd, w.outer, offset(w.seen, s.x, s.y));
    std::thread::Builder::new().name("print-window".into()).spawn(move || tx.send(printed(hwnd as HWND, outer, part))).ok()?;
    let mut got = None;
    pump_until(PRINT_MS, || match rx.try_recv() {
        Ok(snip) => {
            got = snip;
            true
        }
        Err(e) => e == TryRecvError::Disconnected,
    });
    got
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
    let png = crate::platform::png::hbitmap_to_png(bmp);
    DeleteObject(bmp);
    png
}

/// Shows the snip overlay and returns the selected region or window, or None
/// if the user cancelled or `abort` became true (another shortcut was
/// pressed). Runs a nested message loop on the UI thread.
pub fn select(abort: impl Fn() -> bool) -> Result<Option<Snip>, String> {
    unsafe {
        // Keep a leftover toast out of the capture.
        crate::base::show::hide();
        pump_for(30);
        let shot = capture().ok_or("Could not capture the screen")?;
        let (x, y, w, h) = (shot.x, shot.y, shot.w, shot.h);
        SHOT.set(Some(shot));
        DRAG.set(None);
        SHOWN.set(None);
        DONE.set(None);
        SHORTCUT_CTRL.set((GetAsyncKeyState(VK_CONTROL as i32) < 0).then(Instant::now));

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
        SetTimer(hwnd, 1, 30, None);
        pump_until(10 * 60_000, || DONE.get().is_some() || abort());
        let picked = DONE.take().flatten();
        ShowWindow(hwnd, SW_HIDE);
        DestroyWindow(hwnd);
        let shot = SHOT.take().expect("snip capture");
        Ok(picked.map(|p| {
            GdiFlush();
            p.window.and_then(|i| own_picture(&shot, i)).unwrap_or_else(|| pixels(shot.clear.bits, shot.w, p.rect))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_capture_never_replaces_another() {
        let dir = std::env::temp_dir().join(format!("drawer-snip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (save(b"a", Some(dir.clone())).unwrap(), save(b"b", Some(dir.clone())).unwrap());
        assert_eq!([&a, &b].map(|p| std::fs::read(p).unwrap()), [b"a", b"b"]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(save(b"c", Some(dir.clone())).is_err() && !dir.exists());
    }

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
            // The same through a picked picture.
            let png = pixels(s.clear.bits, s.w, rect(10, 10, 210, 110)).png().unwrap();
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 200);
        }
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    fn sides(r: RECT) -> [i32; 4] {
        [r.left, r.top, r.right, r.bottom]
    }

    fn at(x: i32, y: i32) -> POINT {
        POINT { x, y }
    }

    #[test]
    fn the_topmost_window_at_a_point() {
        let windows = [rect(10, 10, 50, 50), rect(0, 0, 100, 100), rect(200, 0, 300, 100)];
        assert_eq!(window_at(windows, at(20, 20)), Some(0));
        assert_eq!(window_at(windows, at(50, 50)), Some(1)); // the far edge is outside
        assert_eq!(window_at(windows, at(250, 5)), Some(2));
        assert_eq!(window_at(windows, at(150, 5)), None);
        assert!(!covered(windows, 0, windows[0]));
        assert!(covered(windows, 1, windows[1]));
        assert!(!covered(windows, 2, windows[2]));
        // Only touching isn't covering.
        assert!(!covered([rect(0, 0, 10, 10)], 1, rect(10, 0, 20, 10)));
    }

    #[test]
    fn clipping_to_the_screen() {
        let screen = rect(-1920, 0, 2560, 1440);
        assert_eq!(intersect(rect(-2000, -8, -1000, 500), screen).map(sides), Some([-1920, 0, -1000, 500]));
        assert!(intersect(rect(2560, 0, 2700, 100), screen).is_none());
        assert!(intersect(rect(5, 5, 5, 100), screen).is_none());
        assert_eq!(sides(offset(rect(-1920, 0, 0, 10), 1920, 0)), [0, 0, 1920, 10]);
    }

    #[test]
    fn click_or_drag() {
        let a = at(100, 100);
        assert!(matches!(release(a, at(103, 97), true), Release::Window));
        assert!(matches!(release(a, at(103, 103), false), Release::Cancel));
        assert!(matches!(release(a, at(200, 101), true), Release::Cancel));
        for ctrl in [false, true] {
            let Release::Area(r) = release(a, at(60, 104), ctrl) else { panic!("no area") };
            assert_eq!(sides(r), [60, 100, 100, 104]);
        }
    }

    #[test]
    fn a_part_of_a_picture_as_dib() {
        // 4 × 3, each pixel telling its place
        let all: Vec<u32> = (0..12).map(|i| 0xAA0000 | i).collect();
        let s = unsafe { pixels(all.as_ptr(), 4, rect(1, 1, 4, 3)) };
        assert_eq!((s.w, s.h, s.px.clone()), (3, 2, vec![0xAA0005, 0xAA0006, 0xAA0007, 0xAA0009, 0xAA000A, 0xAA000B]));
        let dib = s.dib();
        // 3 pixels are 9 bytes, padded to 12; the bottom row comes first.
        assert_eq!(dib.len(), 40 + 2 * 12);
        let word = |i: usize| u32::from_le_bytes(dib[i..i + 4].try_into().unwrap());
        assert_eq!((word(0), word(4), word(8), word(14) & 0xFFFF, word(20)), (40, 3, 2, 24, 24));
        assert_eq!(dib[40..52], [9, 0, 0xAA, 10, 0, 0xAA, 11, 0, 0xAA, 0, 0, 0]);
        assert_eq!(dib[52..55], [5, 0, 0xAA]);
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
