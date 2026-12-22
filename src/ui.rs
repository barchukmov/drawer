//! Tray icon and notifications.

use crate::settings;
use std::cell::Cell;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const WM_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;
pub const BLUE: (u32, u32, u32) = (0x25, 0x63, 0xEB);
const ORANGE: (u32, u32, u32) = (0xEA, 0x58, 0x0C);

thread_local! {
    static MAIN_WND: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    static ICON: Cell<HICON> = const { Cell::new(std::ptr::null_mut()) };
    static BUSY_ICON: Cell<HICON> = const { Cell::new(std::ptr::null_mut()) };
    static BUSY_TEXT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

// ---------------------------------------------------------------- icon ----

/// The logo, drawn once as paths in assets/logo.svg (`#TILE` is the tile
/// colour) and rasterized at whatever size is needed.
const LOGO_SVG: &str = include_str!("../assets/logo.svg");

/// drawer's logo, a white "D" on a rounded tile, as top-down 0xAARRGGBB
/// pixels with straight (not premultiplied) alpha. The same drawing is the
/// tray icon, the exe/taskbar icon (assets/drawer.ico, made by the
/// `write_logo_assets` test) and the toast's.
pub fn logo_pixels(size: i32, (bg_r, bg_g, bg_b): (u32, u32, u32)) -> Vec<u32> {
    let svg = LOGO_SVG.replace("#TILE", &format!("#{bg_r:02X}{bg_g:02X}{bg_b:02X}"));
    let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()).expect("assets/logo.svg parses");
    let n = size.max(1) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(n, n).expect("icon size");
    let k = n as f32 / tree.size().width();
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k), &mut pixmap.as_mut());
    pixmap
        .pixels()
        .iter()
        .map(|p| {
            let c = p.demultiply();
            (c.alpha() as u32) << 24 | (c.red() as u32) << 16 | (c.green() as u32) << 8 | c.blue() as u32
        })
        .collect()
}

/// The logo as a PNG (for assets/logo.png and the 256 px icon entry).
#[cfg(test)]
fn logo_png(size: i32) -> Vec<u8> {
    let svg = LOGO_SVG.replace("#TILE", "#2563EB");
    let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()).unwrap();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size as u32, size as u32).unwrap();
    let k = size as f32 / tree.size().width();
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k), &mut pixmap.as_mut());
    pixmap.encode_png().unwrap()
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
    /// Dumps the tray icon at common sizes, for looking at.
    /// Run: cargo test dump_tray_icons -- --ignored
    #[test]
    #[ignore]
    fn dump_tray_icons() {
        for s in [16, 20, 24, 32] {
            let px = super::logo_pixels(s, super::BLUE);
            let bytes: Vec<u8> = px.iter().flat_map(|p| p.to_le_bytes()).collect();
            std::fs::write(std::env::temp_dir().join(format!("drawer-tray-{s}.bgra")), bytes).unwrap();
        }
    }

    /// Renders every SVG in $LOGO_DIR at tray sizes, for choosing a logo.
    #[test]
    #[ignore]
    fn preview_logos() {
        let dir = std::path::PathBuf::from(std::env::var("LOGO_DIR").unwrap());
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "svg") {
                continue;
            }
            let svg = std::fs::read_to_string(&p).unwrap().replace("#TILE", "#2563EB");
            let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()).unwrap();
            for size in [16u32, 20, 24, 32, 128] {
                let mut pm = resvg::tiny_skia::Pixmap::new(size, size).unwrap();
                let k = size as f32 / tree.size().width();
                resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k), &mut pm.as_mut());
                pm.save_png(dir.join(format!("{}-{size}.png", p.file_stem().unwrap().to_string_lossy()))).unwrap();
            }
        }
    }

    /// Regenerates assets/drawer.ico (embedded in the exe by build.rs) and
    /// assets/logo.png from assets/logo.svg.
    /// Run: cargo test write_logo_assets -- --ignored
    #[test]
    #[ignore]
    fn write_logo_assets() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        std::fs::create_dir_all(&dir).unwrap();
        let sizes = [16, 20, 24, 32, 40, 48, 64, 256];
        let mut ico = Vec::new();
        ico.extend([0u8, 0, 1, 0]);
        ico.extend((sizes.len() as u16).to_le_bytes());
        let mut images = Vec::new();
        for &s in &sizes {
            let img = if s >= 256 {
                super::logo_png(s) // PNG-compressed
            } else {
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
                img
            };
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
        std::fs::write(dir.join("logo.png"), super::logo_png(128)).unwrap();
    }

    /// Writes a comparison sheet of the renders at tray sizes, scaled up.
    /// Run: cargo test dump_logo_sheet -- --ignored
    #[test]
    #[ignore]
    fn dump_logo_sheet() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        let mut out = String::new();
        for s in [16, 20, 24, 32] {
            let px = super::logo_pixels(s, super::BLUE);
            let bytes: Vec<u8> = px.iter().flat_map(|p| p.to_le_bytes()).collect();
            std::fs::write(dir.join(format!("logo-new-{s}.bgra")), bytes).unwrap();
            out.push_str(&format!("{s} "));
        }
        println!("{out}");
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
        None => match crate::actions::find("layout-swap").and_then(|a| crate::bindings::of(&s.bindings, &crate::actions::item_id(a))) {
            Some(b) => format!("Drawer — {} swaps the language", settings::describe(b.hotkey)),
            None => "Drawer".into(),
        },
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
/// A click on the tray icon opens Settings (which has Quit). No menu.
pub fn on_tray(_hwnd: HWND, lp: LPARAM) {
    if matches!(lp as u32 & 0xFFFF, WM_LBUTTONUP | WM_LBUTTONDBLCLK) {
        open_settings();
    }
}

pub fn open_settings() {
    if let Err(e) = crate::spotlight::settings() {
        notify(&e, Kind::Error);
    }
}
