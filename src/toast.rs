//! Drawer's on-screen status card: a small toast in a corner (the bottom right one,
//! unless the user chose another) of the monitor under the mouse, light or dark as Windows is. It never
//! takes focus (so a paste into the user's app is unaffected) and is drawn by
//! us, so it shows even when Windows notifications are muted.
//!
//! An icon, a title and a quieter line below; while dictating, also what the
//! microphone hears and for how long. What can be put right in some settings
//! has a button that opens them. The picture is made in memory with real
//! transparency (`draw`) and handed to Windows whole (`UpdateLayeredWindow`),
//! which gives it smooth corners and a shadow.

use crate::platform::wide;
use crate::settings::{Corner, MessageTime};
pub use crate::base::notices::Kind;
use crate::base::notices::{Button, Notice, Problem};
use gpui_kit::AssetSource as _;
use std::cell::{Cell, RefCell};
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "DrawerToast";
const TIMER_HIDE: usize = 1;
const TIMER_FRAME: usize = 2;
const DONE_MS: u32 = 2600;
const HINT_MS: u32 = 3500;
const ERROR_MS: u32 = 6000;
/// News nobody is waiting for needs longer to be noticed.
const NEWS_MS: u32 = 6000;
/// Time to reach for a button.
const BUTTON_MS: u32 = 10_000;
/// Coming and going, in seconds.
const FADE: f32 = 0.14;

// Sizes at 96 dpi.
/// Around the card, for its shadow.
const SHADOW: f32 = 22.;
/// From the card to the screen's edges.
const EDGE: f32 = 20.;
const PAD: f32 = 12.;
const RADIUS: f32 = 12.;
const TILE: f32 = 32.;
const GLYPH: f32 = 17.;
const GAP: f32 = 12.;
const TITLE: f32 = 13.;
const DETAIL: f32 = 12.;
const TEXT_MAX: f32 = 320.;
/// A job's cards are at least this wide, so its steps don't jump about.
const JOB_MIN: f32 = 150.;
const BARS: usize = 14;
const BAR: f32 = 2.5;
const BAR_STEP: f32 = 4.5;
const BAR_H: f32 = 22.;
const CLOCK: f32 = 34.;
const BUTTON_H: f32 = 28.;

struct Card {
    kind: Kind,
    title: String,
    detail: String,
    /// The part that doesn't move.
    still: Canvas,
    dpi: f32,
    light: bool,
    /// Where the card's right edge and middle are, in the picture.
    right: f32,
    middle: f32,
    /// Where the button is in the picture, and where it leads.
    button: Option<([f32; 4], Button)>,
    /// The window's place, for sliding in.
    at: (i32, i32),
}

thread_local! {
    static HWND_: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static CARD: RefCell<Option<Card>> = const { RefCell::new(None) };
    /// When it began to come, or to go.
    static COMING: Cell<Option<Instant>> = const { Cell::new(None) };
    static GOING: Cell<Option<Instant>> = const { Cell::new(None) };
    /// The mouse is on the button.
    static HOVER: Cell<bool> = const { Cell::new(false) };
    static SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
    /// How loud it was, a bar for each moment, newest last.
    static LOUD: Cell<[f32; BARS]> = const { Cell::new([0.; BARS]) };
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

// -------------------------------------------------------------- drawing ----

/// The kind's colour, `0xRRGGBB`.
fn tint(kind: Kind, light: bool) -> u32 {
    match (kind, light) {
        (Kind::Info, false) => 0x4ADE80,
        (Kind::Info, true) => 0x16A34A,
        (Kind::Error | Kind::Listening, false) => 0xF87171,
        (Kind::Error | Kind::Listening, true) => 0xDC2626,
        (Kind::Hint, false) => 0xA3A3A3,
        (Kind::Hint, true) => 0x737373,
        (Kind::Progress | Kind::Task | Kind::News, false) => 0x60A5FA,
        (Kind::Progress | Kind::Task | Kind::News, true) => 0x2563EB,
    }
}

/// Title and quieter text.
fn inks(light: bool) -> (u32, u32) {
    if light { (0x171717, 0x737373) } else { (0xF5F5F5, 0xA3A3A3) }
}

fn glyph(kind: Kind) -> &'static str {
    match kind {
        Kind::Info => "check",
        Kind::Error => "triangle-alert",
        Kind::Hint => "info",
        Kind::News => "sparkles",
        Kind::Listening => "mic",
        Kind::Progress | Kind::Task => "", // it turns: see `frame`
    }
}

/// A picture with premultiplied alpha, `0xAARRGGBB`.
#[derive(Clone)]
struct Canvas {
    w: i32,
    h: i32,
    px: Vec<u32>,
}

/// How far a point is from a rounded box; negative inside.
fn distance(x: f32, y: f32, [l, t, w, h]: [f32; 4], r: f32) -> f32 {
    let (qx, qy) = ((x - l - w / 2.).abs() - w / 2. + r, (y - t - h / 2.).abs() - h / 2. + r);
    qx.max(0.).hypot(qy.max(0.)) + qx.max(qy).min(0.) - r
}

impl Canvas {
    fn new(w: i32, h: i32) -> Canvas {
        Canvas { w, h, px: vec![0; (w * h) as usize] }
    }

    fn blend(&mut self, x: i32, y: i32, color: u32, alpha: f32) {
        if alpha <= 0. || x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let p = &mut self.px[(y * self.w + x) as usize];
        let old = *p;
        let part = |shift: u32, new: f32| (new * alpha + ((old >> shift) & 0xFF) as f32 * (1. - alpha)).round().min(255.) as u32;
        let c = |shift: u32| ((color >> shift) & 0xFF) as f32;
        *p = part(24, 255.) << 24 | part(16, c(16)) << 16 | part(8, c(8)) << 8 | part(0, c(0));
    }

    /// Paints every point around `area` as much as `alpha` says.
    fn fill(&mut self, [l, t, w, h]: [f32; 4], color: u32, alpha: impl Fn(f32, f32) -> f32) {
        for y in (t.floor() as i32 - 1).max(0)..((t + h).ceil() as i32 + 1).min(self.h) {
            for x in (l.floor() as i32 - 1).max(0)..((l + w).ceil() as i32 + 1).min(self.w) {
                self.blend(x, y, color, alpha(x as f32 + 0.5, y as f32 + 0.5));
            }
        }
    }

    fn rounded(&mut self, area: [f32; 4], r: f32, color: u32, alpha: f32) {
        self.fill(area, color, |x, y| alpha * (0.5 - distance(x, y, area, r)).clamp(0., 1.));
    }

    /// One of the Lucide icons, `size` square.
    fn icon(&mut self, name: &str, left: f32, top: f32, size: f32, color: u32) {
        let Ok(Some(svg)) = crate::icons::Assets.load(&format!("icons/{name}.svg")) else { return };
        let svg = String::from_utf8_lossy(&svg).replace("currentColor", &format!("#{color:06X}"));
        let Ok(tree) = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()) else { return };
        let n = size.ceil() as u32 + 1;
        let Some(mut pixmap) = resvg::tiny_skia::Pixmap::new(n, n) else { return };
        let k = size / tree.size().width();
        resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k).post_translate(left.fract(), top.fract()), &mut pixmap.as_mut());
        for (i, p) in pixmap.pixels().iter().enumerate() {
            let (x, y) = (i as i32 % n as i32, i as i32 / n as i32);
            self.blend(left as i32 + x, top as i32 + y, color, p.alpha() as f32 / 255.);
        }
    }

    /// GDI knows no transparency: it writes white on black, and how white a
    /// point got is how much of `color` it takes.
    fn text(&mut self, text: &str, font: &Font, [l, t, w, h]: [f32; 4], color: u32, flags: u32) {
        let (w, h) = (w.ceil() as i32, h.ceil() as i32);
        if w <= 0 || h <= 0 {
            return;
        }
        let mask = unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &dib(w, h), DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            let mut mask = Vec::new();
            if !bmp.is_null() {
                let (old, old_font) = (SelectObject(dc, bmp), SelectObject(dc, font.0));
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, 0xFFFFFF);
                let mut r = RECT { left: 0, top: 0, right: w, bottom: h };
                DrawTextW(dc, wide(text).as_ptr(), -1, &mut r, flags | DT_NOPREFIX);
                GdiFlush();
                mask = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize).to_vec();
                SelectObject(dc, old_font);
                SelectObject(dc, old);
                DeleteObject(bmp);
            }
            DeleteDC(dc);
            mask
        };
        for (i, m) in mask.iter().enumerate() {
            self.blend(l.round() as i32 + i as i32 % w, t.round() as i32 + i as i32 / w, color, (m >> 8 & 0xFF) as f32 / 255.);
        }
    }
}

fn dib(w: i32, h: i32) -> BITMAPINFO {
    let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = w;
    bi.bmiHeader.biHeight = -h; // top row first
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi
}

struct Font(HFONT);

impl Font {
    fn new(px: f32, weight: u32) -> Font {
        let make = |face: &str| unsafe {
            CreateFontW(-px.round() as i32, 0, 0, 0, weight as i32, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, ANTIALIASED_QUALITY as u32, 0, wide(face).as_ptr())
        };
        Font(make("Segoe UI"))
    }

    /// The size of `text`, in lines at most `max` wide.
    fn measure(&self, text: &str, max: f32) -> (f32, f32) {
        if text.is_empty() {
            return (0., 0.);
        }
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let old = SelectObject(dc, self.0);
            let mut r = RECT { left: 0, top: 0, right: max as i32, bottom: 0 };
            DrawTextW(dc, wide(text).as_ptr(), -1, &mut r, DT_CALCRECT | WRAPPED | DT_NOPREFIX);
            SelectObject(dc, old);
            DeleteDC(dc);
            (r.right as f32 + 1., r.bottom as f32)
        }
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.0) };
    }
}

const WRAPPED: u32 = DT_WORDBREAK | DT_EDITCONTROL;

/// A message as a title and the quieter line below: split at a line break, or
/// after what happened, before why (a colon, a new sentence, brackets).
fn parts(text: &str) -> (String, String) {
    let text = text.trim();
    let (title, detail) = text.split_once('\n').map(|(t, d)| (t.to_string(), d.to_string())).unwrap_or_else(|| {
        let near = |i: &usize| text[..*i].chars().count() <= 80;
        let sentence = text.match_indices(". ").map(|(i, _)| i).find(|&i| text[i + 2..].starts_with(char::is_uppercase)).filter(near);
        let reason = text.find(": ").filter(near);
        let (title, rest) = match sentence.into_iter().chain(reason).min() {
            Some(i) => (&text[..i], text[i + 2..].trim()),
            None => (text.strip_suffix('.').unwrap_or(text), ""),
        };
        match title.strip_suffix(')').and_then(|t| t.rsplit_once(" (")) {
            Some((title, inside)) if rest.is_empty() => (title.into(), inside.into()),
            Some((title, inside)) => (title.into(), format!("{inside}. {rest}")),
            None => (title.into(), rest.into()),
        }
    });
    let title = title.trim().trim_end_matches('…');
    let mut detail = detail.trim().to_string();
    if !detail.contains(". ") {
        detail = detail.trim_end_matches('.').to_string(); // one phrase, not sentences
    }
    // Not of a path or a file's name.
    if detail.split(' ').next().is_some_and(|w| w.chars().all(|c| c.is_alphanumeric() || "'’,-".contains(c))) {
        let mut chars = detail.chars();
        detail = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
    }
    (title.strip_suffix('.').unwrap_or(title).to_string(), detail)
}

/// The card, all but what moves on it.
fn draw(kind: Kind, title: &str, detail: &str, place: Option<Button>, dpi: u32, light: bool) -> Card {
    let k = dpi as f32 / 96.;
    let px = |v: f32| (v * k).round();
    // A long title is a sentence: not in bold.
    let bold = Font::new(px(TITLE), if title.chars().count() > 48 { FW_NORMAL } else { FW_SEMIBOLD });
    let small = Font::new(px(DETAIL), FW_NORMAL);
    let (title_w, title_h) = bold.measure(title, px(TEXT_MAX));
    let (detail_w, detail_h) = small.measure(detail, px(TEXT_MAX));
    let (title_h, detail_h) = (title_h.min(bold.measure("x\nx\nx", 999.).1), detail_h.min(small.measure("x\nx\nx", 999.).1));
    let least = if matches!(kind, Kind::Progress | Kind::Task | Kind::Listening) { px(JOB_MIN) } else { 0. };
    let text_w = title_w.max(detail_w).max(least).min(px(TEXT_MAX) + 1.);
    let between = if detail.is_empty() { 0. } else { px(1.) };
    let text_h = title_h + between + detail_h;
    let meter = if kind == Kind::Listening { px(GAP) + px(BAR_STEP * BARS as f32 + CLOCK) } else { 0. };
    let label = Font::new(px(DETAIL), FW_SEMIBOLD);
    let says = place.as_ref().map_or("", Button::label);
    let button_w = label.measure(says, 999.).0 + px(12.) * 2.;
    let action = if place.is_some() { px(GAP + 6.) + button_w } else { 0. };
    let card_w = px(PAD) + px(TILE) + px(GAP) + text_w + meter + action + px(if place.is_some() { PAD } else { PAD + 4. });
    let card_h = text_h.max(px(TILE)) + px(PAD) * 2.;
    let m = px(SHADOW);
    let mut c = Canvas::new((card_w + m * 2.) as i32, (card_h + m * 2.) as i32);

    let area = [m, m, card_w, card_h];
    let below = [m, m + px(5.), card_w, card_h];
    let (dark, soft) = (if light { 0.15 } else { 0.40 }, px(SHADOW) / 2.);
    let all = [0., 0., c.w as f32, c.h as f32];
    c.fill(all, 0, |x, y| dark * (-((distance(x, y, below, px(RADIUS)) + px(5.)).max(0.) / soft).powi(2)).exp());
    c.rounded(area, px(RADIUS), if light { 0xE2E2E2 } else { 0x363636 }, 1.);
    let line = k.round().max(1.);
    c.rounded([m + line, m + line, card_w - line * 2., card_h - line * 2.], px(RADIUS) - line, if light { 0xFFFFFF } else { 0x1C1C1C }, 1.);

    let color = tint(kind, light);
    let middle = m + card_h / 2.;
    let (tile_l, tile_t) = (m + px(PAD), middle - px(TILE) / 2.);
    c.rounded([tile_l, tile_t, px(TILE), px(TILE)], px(9.), color, 0.14);
    let inset = (px(TILE) - px(GLYPH)) / 2.;
    if !glyph(kind).is_empty() {
        c.icon(glyph(kind), tile_l + inset, tile_t + inset, px(GLYPH), color);
    }
    let (ink, quiet) = inks(light);
    let (left, top) = (tile_l + px(TILE) + px(GAP), middle - text_h / 2.);
    c.text(title, &bold, [left, top, text_w, title_h], ink, WRAPPED | DT_END_ELLIPSIS);
    c.text(detail, &small, [left, top + title_h + between, text_w, detail_h], quiet, WRAPPED | DT_END_ELLIPSIS);
    let button = place.map(|place| {
        let area = [m + card_w - px(PAD) - button_w, middle - px(BUTTON_H) / 2., button_w, px(BUTTON_H)];
        c.rounded(area, px(8.), ink, 0.10);
        c.text(says, &label, area, ink, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        (area, place)
    });
    Card { kind, button, title: title.into(), detail: detail.into(), still: c, dpi: k, light, right: m + card_w - px(PAD + 4.), middle, at: (0, 0) }
}

impl Card {
    fn on_button(&self, lp: LPARAM) -> Option<Button> {
        let (x, y) = ((lp & 0xFFFF) as i16 as f32, (lp >> 16 & 0xFFFF) as i16 as f32);
        self.button.as_ref().filter(|([l, t, w, h], _)| x >= *l && x < l + w && y >= *t && y < t + h).map(|b| b.1.clone())
    }

    /// The picture `t` seconds in: `loud` and `secs` for the microphone.
    fn frame(&self, t: f32, loud: &[f32; BARS], secs: u64) -> Canvas {
        let mut c = self.still.clone();
        let px = |v: f32| (v * self.dpi).round();
        let color = tint(self.kind, self.light);
        match self.kind {
            Kind::Progress | Kind::Task => {
                // A ring with a brighter part going round.
                let (cx, cy) = (px(SHADOW) + px(PAD) + px(TILE) / 2., self.middle);
                let (r, half) = (7. * self.dpi, 1. * self.dpi);
                let head = t * std::f32::consts::TAU / 0.9;
                c.fill([cx - r - half, cy - r - half, (r + half) * 2., (r + half) * 2.], color, |x, y| {
                    let ring = (0.5 + half - ((x - cx).hypot(y - cy) - r).abs()).clamp(0., 1.);
                    let behind = (head - (y - cy).atan2(x - cx)).rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU;
                    ring * (0.2 + 0.8 * (1. - behind * 1.6).max(0.))
                });
            }
            Kind::Listening => {
                let left = self.right - px(CLOCK) - px(BAR_STEP * BARS as f32);
                for (i, v) in loud.iter().enumerate() {
                    let h = (BAR + (BAR_H - BAR) * v) * self.dpi;
                    let x = left + i as f32 * BAR_STEP * self.dpi;
                    c.rounded([x, self.middle - h / 2., BAR * self.dpi, h], BAR * self.dpi / 2., color, 0.35 + 0.65 * (i + 1) as f32 / BARS as f32);
                }
                let font = Font::new(px(DETAIL), FW_NORMAL);
                let area = [self.right - px(CLOCK), self.middle - px(10.), px(CLOCK), px(20.)];
                c.text(&format!("{}:{:02}", secs / 60, secs % 60), &font, area, inks(self.light).1, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
            }
            _ => {}
        }
        if let Some((area, _)) = self.button.as_ref().filter(|_| HOVER.get()) {
            c.rounded(*area, px(8.), inks(self.light).0, 0.12);
        }
        c
    }
}

// --------------------------------------------------------------- window ----

fn ease(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

/// Draws the toast as it is now. Whether it goes on changing.
fn present(hwnd: HWND) -> bool {
    CARD.with_borrow(|card| {
        let Some(card) = card else { return false };
        let came = since_of(&COMING).map_or(1., |t| ease(t / FADE));
        let going = since_of(&GOING);
        let shown = going.map_or(came, |t| 1. - ease(t / FADE));
        // Seen at once, even if this thread is held up right after.
        let opacity = if going.is_none() { 0.5 + 0.5 * shown } else { shown };
        let t = since_of(&SINCE).unwrap_or(0.);
        let picture = card.frame(t, &LOUD.get(), t as u64);
        let slide = if going.is_none() { ((1. - came) * 8. * card.dpi) as i32 } else { 0 };
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &dib(picture.w, picture.h), DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if !bmp.is_null() {
                std::ptr::copy_nonoverlapping(picture.px.as_ptr(), bits as *mut u32, picture.px.len());
                let old = SelectObject(dc, bmp);
                let (at, size, from) = (POINT { x: card.at.0, y: card.at.1 + slide }, SIZE { cx: picture.w, cy: picture.h }, POINT { x: 0, y: 0 });
                let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: (opacity * 255.) as u8, AlphaFormat: AC_SRC_ALPHA as u8 };
                UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &at, &size, dc, &from, 0, &blend, ULW_ALPHA);
                SelectObject(dc, old);
                DeleteObject(bmp);
            }
            DeleteDC(dc);
        }
        came < 1. || going.is_some() || matches!(card.kind, Kind::Progress | Kind::Task | Kind::Listening)
    })
}

fn since_of(c: &'static std::thread::LocalKey<Cell<Option<Instant>>>) -> Option<f32> {
    c.get().map(|t| t.elapsed().as_secs_f32())
}

pub(crate) fn kind() -> Option<Kind> {
    CARD.with_borrow(|c| c.as_ref().map(|c| c.kind))
}

fn on_frame(hwnd: HWND) {
    if since_of(&GOING).is_some_and(|t| t >= FADE) {
        return hide();
    }
    if kind() == Some(Kind::Listening) {
        let mut loud = LOUD.get();
        loud.rotate_left(1);
        // Falls slower than it rises.
        loud[BARS - 1] = crate::dictation::loudness().max(loud[BARS - 2] * 0.6);
        LOUD.set(loud);
    }
    if !present(hwnd) {
        unsafe { KillTimer(hwnd, TIMER_FRAME) };
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp == TIMER_HIDE => {
            KillTimer(hwnd, TIMER_HIDE);
            fade_out();
            0
        }
        WM_TIMER if wp == TIMER_FRAME => {
            on_frame(hwnd);
            0
        }
        WM_MOUSEMOVE | WM_MOUSELEAVE => {
            let on = msg == WM_MOUSEMOVE && CARD.with_borrow(|c| c.as_ref().is_some_and(|c| c.on_button(lp).is_some()));
            if HOVER.replace(on) != on {
                present(hwnd);
            }
            if on {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut t);
            }
            0
        }
        // Clicking the toast dismisses it, and its button does its thing.
        WM_LBUTTONUP => {
            let place = CARD.with_borrow(|c| c.as_ref().and_then(|c| c.on_button(lp)));
            fade_out();
            if let Some(place) = place {
                crate::ui::activate(place);
            }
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
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
        HWND_.set(CreateWindowExW(ex, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 10, 10, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null()));
    }
    HWND_.get()
}

/// Sanitize the whole message before splitting it or changing capitalization.
fn notice(message: impl Into<Problem>, kind: Kind) -> Notice {
    let Problem { text, button } = message.into();
    let (title, detail) = parts(&crate::base::redact::text(&text));
    Notice { title, detail, kind, button }
}

pub fn show(message: impl Into<Problem>, kind: Kind) {
    show_card(notice(message, kind), Instant::now());
}

/// The microphone is on since `since`.
pub fn listening(text: &str, since: Instant) {
    if kind() != Some(Kind::Listening) {
        LOUD.set([0.; BARS]);
    }
    show_card(notice(text, Kind::Listening), since);
}

/// Only an explicit request may take the toast back. The card's actual
/// Cancel button identifies its owner, even when several tasks share a title.
fn task_notice(snapshot: &crate::tasks::Snapshot, reveal: bool) -> Option<Notice> {
    let button = snapshot.cancel_button();
    if !reveal {
        let owns = CARD.with_borrow(|card| {
            card.as_ref().filter(|c| c.kind == Kind::Task)
                .and_then(|c| c.button.as_ref()).is_some_and(|(_, b)| *b == button)
        });
        if !owns || GOING.get().is_some() {
            return None;
        }
    }
    Some(notice(Problem::new(snapshot.text(), button), Kind::Task))
}

pub fn task(snapshot: &crate::tasks::Snapshot, reveal: bool) {
    if let Some(notice) = task_notice(snapshot, reveal) {
        show_card(notice, Instant::now());
    }
}

/// A result with an optional action.
pub fn done(text: &str, button: Option<Button>) {
    show(Problem { text: text.into(), button }, Kind::Info);
}

fn show_card(notice: Notice, since: Instant) {
    if cfg!(test) {
        // Not on the screen of whoever runs the tests.
        let Notice { title, detail, kind, button } = notice;
        return CARD.set(Some(draw(kind, &title, &detail, button, 96, false)));
    }
    let hwnd = unsafe { window() };
    if hwnd.is_null() {
        return;
    }
    let Notice { title, detail, kind, button: place } = notice;
    let has_button = place.is_some();
    let was = CARD.with_borrow(|c| c.as_ref().map(|c| (c.kind, c.title == title && c.detail == detail)));
    // The same step again: goes on turning where it was.
    if !(was == Some((Kind::Progress, true)) && kind == Kind::Progress || kind == Kind::Task && was.is_some_and(|w| w.0 == kind)) {
        SINCE.set(Some(since));
    }
    unsafe {
        // On the monitor under the mouse.
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let (mut dpi, mut dpi_y) = (96u32, 96u32);
        windows_sys::Win32::UI::HiDpi::GetDpiForMonitor(mon, windows_sys::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let mut card = draw(kind, &title, &detail, place, dpi.max(96), light_mode());
        let gap = ((EDGE - SHADOW) * card.dpi) as i32;
        let cfg = crate::settings::get();
        card.at = place_in(mi.rcWork, (card.still.w, card.still.h), gap, cfg.message_corner);
        let visible = IsWindowVisible(hwnd) != 0;
        CARD.set(Some(card));
        // The next step of a task, under the same mouse: still on its button.
        HOVER.set(HOVER.get() && kind == Kind::Task && was.is_some_and(|w| w.0 == kind));
        GOING.set(None);
        if !visible {
            COMING.set(Some(Instant::now()));
        }
        present(hwnd);
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        KillTimer(hwnd, TIMER_HIDE);
        SetTimer(hwnd, TIMER_FRAME, 33, None);
        let stays = match kind {
            Kind::Progress | Kind::Task | Kind::Listening => return,
            _ if has_button => BUTTON_MS,
            Kind::Info => DONE_MS,
            Kind::Hint => HINT_MS,
            Kind::News => NEWS_MS,
            Kind::Error => ERROR_MS,
        };
        SetTimer(hwnd, TIMER_HIDE, for_time(stays, cfg.message_time), None);
    }
}

/// Where a picture of this size goes, `gap` from the edges of `area`.
fn place_in(area: RECT, (w, h): (i32, i32), gap: i32, corner: Corner) -> (i32, i32) {
    let x = if matches!(corner, Corner::BottomLeft | Corner::TopLeft) { area.left + gap } else { area.right - w - gap };
    let y = if matches!(corner, Corner::TopLeft | Corner::TopRight) { area.top + gap } else { area.bottom - h - gap };
    (x, y)
}

fn for_time(ms: u32, time: MessageTime) -> u32 {
    match time {
        MessageTime::Short => ms * 6 / 10,
        MessageTime::Normal => ms,
        MessageTime::Long => ms * 2,
    }
}

/// Hides the toast if it is showing progress (the job ended without a result
/// worth announcing, e.g. a cancelled snip).
pub fn end_progress() {
    if matches!(kind(), Some(Kind::Progress | Kind::Listening)) {
        fade_out();
    }
}

fn fade_out() {
    let hwnd = HWND_.get();
    if !hwnd.is_null() && GOING.get().is_none() {
        GOING.set(Some(Instant::now()));
        unsafe { SetTimer(hwnd, TIMER_FRAME, 16, None) };
    }
}

/// Gone at once, for a screen capture.
pub fn hide() {
    let hwnd = HWND_.get();
    if !hwnd.is_null() {
        unsafe {
            KillTimer(hwnd, TIMER_HIDE);
            KillTimer(hwnd, TIMER_FRAME);
            ShowWindow(hwnd, SW_HIDE);
        }
    }
    CARD.set(None);
    GOING.set(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_keeps_the_same_distance_in_every_corner() {
        let at = |corner| place_in(RECT { left: -100, top: 0, right: 900, bottom: 500 }, (200, 50), -2, corner);
        assert_eq!([Corner::BottomRight, Corner::BottomLeft, Corner::TopRight, Corner::TopLeft].map(at), [(702, 452), (-102, 452), (702, -2), (-102, -2)]);
    }

    #[test]
    fn messages_have_a_title_and_a_detail() {
        let p = |s| parts(s);
        assert_eq!(p("Captured\n557 × 180, copied"), ("Captured".into(), "557 × 180, copied".into()));
        assert_eq!(p("Reading text…"), ("Reading text".into(), String::new()));
        assert_eq!(p("API key not valid. Please pass a valid one."), ("API key not valid".into(), "Please pass a valid one".into()));
        assert_eq!(p("Could not open drawer.exe (error 5)."), ("Could not open drawer.exe".into(), "Error 5".into()));
        assert_eq!(p("Could not start recording: access is denied."), ("Could not start recording".into(), "Access is denied".into()));
        assert_eq!(p(r"Zed not found: C:\Zed\Zed.exe."), ("Zed not found".into(), r"C:\Zed\Zed.exe".into()));
        assert_eq!(p("Copied\nNot cleaned up: no key"), ("Copied".into(), "Not cleaned up: no key".into()));
    }

    #[test]
    fn wording_cannot_add_or_change_a_button() {
        use crate::base::messages::Page;
        let text = "Dictated\nSee Settings → OCR. See Windows Settings → Sound.";
        let plain = notice(text, Kind::Info);
        assert_eq!(plain.button, None);
        assert!(plain.detail.contains("Settings → OCR"));
        for button in [
            Button::Settings(Page::Shortcuts),
            Button::Windows("ms-settings:privacy-microphone"),
            Button::CancelTask(crate::base::notices::TaskId(42)),
            Button::ShowFile(r"C:\folder\name.txt".into()),
        ] {
            for wording in [text, "Another wording"] {
                let n = notice(Problem::new(wording, button.clone()), Kind::Error);
                assert_eq!(n.button.as_ref(), Some(&button));
            }
        }
    }

    #[test]
    fn a_duplicate_restores_the_running_task_and_cancel_works_under_another_toast() {
        use crate::tasks::{self, News};
        use std::sync::mpsc::{channel, RecvTimeoutError};
        use std::time::Duration;

        // No window or message loop. Hold the real worker at a known step.
        let wait = Duration::from_secs(10);
        let tray = std::ptr::null_mut();
        let key = "private request for test.pdf";
        let (progress, ready) = channel();
        let (resume, paused) = channel();
        let (report, canceled) = channel();
        let id = tasks::start(tray, key.into(), "Separating", "Separate PDF", move |task| {
            task.say("Separating 40%\ntest.pdf".into());
            progress.send(()).unwrap();
            paused.recv_timeout(wait).unwrap();
            report.send(task.canceled()).unwrap();
            Err("Stopped".into())
        });
        ready.recv_timeout(wait).unwrap();
        let snapshot = tasks::running().into_iter().find(|s| s.id() == id).unwrap();
        tasks::take_news();
        CARD.set(Some(draw(Kind::Info, "Copied", "", None, 96, false)));
        assert!(task_notice(&snapshot, false).is_none());

        // The duplicate closure must be dropped without running.
        let (second, ran) = channel();
        let same = tasks::start(tray, key.into(), "Separating", "Other title", move |_| {
            second.send(()).unwrap();
            Err("Duplicate".into())
        });
        assert_eq!(same, id);
        assert_eq!(ran.recv_timeout(wait), Err(RecvTimeoutError::Disconnected));
        let restored = tasks::take_news().into_iter().find_map(|item| match item {
            News::Progress { snapshot, reveal } if snapshot.id() == id => task_notice(&snapshot, reveal),
            _ => None,
        }).unwrap();
        assert_eq!(restored.title, "Separating 40%");
        assert_eq!(restored.detail, "test.pdf");
        assert_eq!(restored.button, Some(Button::CancelTask(id)));

        // The tray dispatches this same action while the unrelated card owns the toast.
        crate::ui::activate(snapshot.cancel_button());
        assert_eq!(kind(), Some(Kind::Info));
        CARD.set(None);
        resume.send(()).unwrap();
        assert!(canceled.recv_timeout(wait).unwrap());
        assert!(!tasks::running().iter().any(|s| s.id() == id));
    }

    /// Draws one of each to $TOAST_PREVIEW_DIR/toasts.png, off screen.
    #[test]
    #[ignore]
    fn render_preview() {
        let loud = [0.05, 0.1, 0.35, 0.6, 0.9, 0.7, 0.4, 0.55, 0.8, 1., 0.65, 0.3, 0.45, 0.7];
        let all = [
            (Kind::Listening, "Listening\nCtrl+Alt+D to finish, Esc to cancel", None),
            (Kind::Task, "Downloading video 43%\nBig Buck Bunny 60fps 4K - Official Blender Foundation Short Film", None),
            (Kind::Info, "Dictated\nSo the thing we want here is a toast that looks like it belongs, not a big line of text across the corner of the screen.", None),
            (Kind::Info, "Screenshot copied", None),
            (Kind::Hint, "Copied, not pasted\nYou switched to another window", None),
            (Kind::Hint, "No sound detected.", Some(Button::Windows("ms-settings:privacy-microphone"))),
            (Kind::Error, r"Speech engine not found: C:\Program Files\FluidVoice\parakeet.dll.", Some(Button::Settings(crate::base::messages::Page::Programs))),
        ];
        let sheets: Vec<Canvas> = [(144, false), (144, true)].iter().map(|&(dpi, light)| {
            let mut sheet = Canvas::new(800, 1010);
            sheet.fill([0., 0., 800., 1010.], if light { 0xD8DCE2 } else { 0x33415A }, |_, _| 1.);
            let mut y = 0;
            for (kind, text, place) in all.clone() {
                let (title, detail) = parts(text);
                let c = draw(kind, &title, &detail, place, dpi, light).frame(0.4, &loud, 7);
                for i in 0..c.px.len() as i32 {
                    let (p, x, yy) = (c.px[i as usize], i % c.w, y + i / c.w);
                    if yy < sheet.h && x < sheet.w {
                        let old = sheet.px[(yy * sheet.w + x) as usize];
                        let a = 255 - (p >> 24);
                        let part = |s: u32| ((p >> s & 0xFF) + (old >> s & 0xFF) * a / 255).min(255) << s;
                        sheet.px[(yy * sheet.w + x) as usize] = 255 << 24 | part(16) | part(8) | part(0);
                    }
                }
                y += c.h - 24;
            }
            sheet
        }).collect();
        let mut pixmap = resvg::tiny_skia::Pixmap::new(1600, 1010).unwrap();
        for (i, p) in pixmap.pixels_mut().iter_mut().enumerate() {
            let (x, y) = (i % 1600, i / 1600);
            let v = sheets[x / 800].px[y * 800 + x % 800];
            *p = resvg::tiny_skia::PremultipliedColorU8::from_rgba((v >> 16) as u8, (v >> 8) as u8, v as u8, 255).unwrap();
        }
        pixmap.save_png(format!("{}/toasts.png", std::env::var("TOAST_PREVIEW_DIR").unwrap())).unwrap();
    }
}
