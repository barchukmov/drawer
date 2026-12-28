//! Tray icon and notifications.

pub(crate) mod history;
pub(crate) mod list;
pub(crate) mod searching;

use crate::settings;
use std::cell::Cell;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const WM_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;
/// The tile, and the tile while something is running.
pub const NAVY: (u32, u32, u32) = (0x0D, 0x1A, 0x2E);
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

/// Up to this size the light along the tile's rim is thinner than a pixel,
/// and shows only as pale corners: the logo is drawn without it.
const RIMLESS: u32 = 40;

fn logo_pixmap(size: i32, (r, g, b): (u32, u32, u32)) -> resvg::tiny_skia::Pixmap {
    let n = size.max(1) as u32;
    let lines = LOGO_SVG.lines().filter(|l| n > RIMLESS || !l.contains("id=\"rim-line\""));
    let svg = lines.collect::<Vec<_>>().join("\n").replace("#TILE", &format!("#{r:02X}{g:02X}{b:02X}"));
    let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()).expect("assets/logo.svg parses");
    let mut pixmap = resvg::tiny_skia::Pixmap::new(n, n).expect("icon size");
    let k = n as f32 / tree.size().width();
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k), &mut pixmap.as_mut());
    pixmap
}

/// drawer's logo, two white drawers on a rounded tile, as top-down 0xAARRGGBB
/// pixels with straight (not premultiplied) alpha. The same drawing is the
/// tray icon, the exe/taskbar icon (assets/drawer.ico, made by the
/// `write_logo_assets` test) and the toast's.
pub fn logo_pixels(size: i32, tile: (u32, u32, u32)) -> Vec<u32> {
    logo_pixmap(size, tile)
        .pixels()
        .iter()
        .map(|p| {
            let c = p.demultiply();
            (c.alpha() as u32) << 24 | (c.red() as u32) << 16 | (c.green() as u32) << 8 | c.blue() as u32
        })
        .collect()
}

/// The logo as a PNG (for the settings window, assets/logo.png and the 256 px
/// icon entry).
pub fn logo_png(size: i32) -> Vec<u8> {
    logo_pixmap(size, NAVY).encode_png().expect("a PNG")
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
    #[test]
    fn small_logos_have_no_pale_corners() {
        let luma = |p: u32| (p >> 16 & 255).max(p >> 8 & 255).max(p & 255);
        for n in [16usize, 20, 24, 32, 40] {
            let px = super::logo_pixels(n as i32, super::NAVY);
            // The top left corner, down to where the tile is whole.
            let pale = (0..n / 5).flat_map(|y| (0..n / 5).map(move |x| (x, y))).filter(|(x, y)| px[y * n + x] >> 24 > 0 && luma(px[y * n + x]) > 100).count();
            assert_eq!(pale, 0, "{n} px");
        }
        // At a size where it shows, the rim is there.
        assert!(luma(super::logo_pixels(256, super::NAVY)[256 / 2]) > 100);
    }

    /// Dumps the tray icon at common sizes, for looking at.
    /// Run: cargo test dump_tray_icons -- --ignored
    #[test]
    #[ignore]
    fn dump_tray_icons() {
        for s in [16, 20, 24, 32] {
            let px = super::logo_pixels(s, super::NAVY);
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
            let svg = std::fs::read_to_string(&p).unwrap().replace("#TILE", "#0D1A2E");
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
                let px = super::logo_pixels(s, super::NAVY);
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
            let px = super::logo_pixels(s, super::NAVY);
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
        ICON.set(make_icon(size, NAVY));
        BUSY_ICON.set(make_icon(size, ORANGE));
    }
    let s = settings::get();
    let busy = BUSY_TEXT.with_borrow(|b| b.clone());
    let tip = match &busy {
        Some(t) => format!("Drawer — {t}"),
        None => match crate::bindings::of(&s.bindings, crate::actions::LAYOUT_SWAP) {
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

pub use crate::base::notices::Kind;
use crate::base::notices::{Button, HeldId, Problem};
use crate::tasks::{self, News, Snapshot};
use crate::core::held;

/// A result or error. A line break ends the title.
pub fn notify(message: impl Into<Problem>, kind: Kind) {
    crate::toast::show(message, kind);
}

/// As each process starts: what the features have to say goes to these.
pub fn shows() {
    crate::base::show::on(crate::base::show::Screen { notify: crate::toast::show, progress, listening, set_busy, hide: crate::toast::hide });
}

/// Only an explicit request can replace another toast with progress. Whether
/// anything was put in the toast's place.
pub fn show_task_news() -> bool {
    let mut any = false;
    for item in tasks::take_news() {
        any |= !matches!(item, News::Progress { reveal: false, .. });
        match item {
            News::Progress { snapshot, reveal } => crate::toast::task(&snapshot, reveal),
            News::Canceled(Some(hint)) => notify(format!("Canceled\n{hint}"), Kind::Hint),
            News::Canceled(None) => notify("Canceled", Kind::Hint),
            News::End(Ok(f)) => crate::toast::done(&f.text, f.button),
            News::End(Err(e)) => notify(e, Kind::Error),
        }
    }
    any
}

/// A step of a job in progress: tray icon turns orange and the toast says it.
pub fn progress(text: &str) {
    set_busy(Some(text));
    crate::toast::show(text, crate::toast::Kind::Progress);
}

/// The microphone is on: as `progress`, with what it hears.
pub fn listening(text: &str, since: std::time::Instant) {
    set_busy(Some("Listening…"));
    crate::toast::listening(text, since);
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
/// A click on the tray icon opens Settings (which has Quit); a right click, the menu.
pub fn on_tray(hwnd: HWND, lp: LPARAM) {
    match lp as u32 & 0xFFFF {
        WM_LBUTTONUP | WM_LBUTTONDBLCLK => open_settings(),
        WM_RBUTTONUP => show_menu(hwnd),
        _ => {}
    }
}

/// What the menu offers, in its order.
#[derive(Clone, Debug, PartialEq)]
enum Pick {
    Action(Button),
    CopyHeld(HeldId),
    /// Those listed: more may come while the menu is open.
    ForgetHeld(Vec<HeldId>),
    Settings,
}

enum Row {
    Item(String, Pick),
    Line,
    Menu(String, Vec<Row>),
}

/// Every running task with its Cancel and every held result with its Copy, as
/// their toasts may be gone, and Settings.
fn menu_rows(tasks: Vec<Snapshot>, held: Vec<(HeldId, String)>) -> Vec<Row> {
    let mut rows: Vec<Row> = tasks.iter().map(|task| Row::Item(cancel_label(task.text()), Pick::Action(task.cancel_button()))).collect();
    if let Some((newest, what)) = held.first() {
        rows.push(Row::Item(format!("Copy last result: {what}"), Pick::CopyHeld(*newest)));
        let mut all: Vec<Row> = held.iter().map(|(id, what)| Row::Item(format!("Copy: {what}"), Pick::CopyHeld(*id))).collect();
        all.extend([Row::Line, Row::Item("Forget these results".into(), Pick::ForgetHeld(held.iter().map(|h| h.0).collect()))]);
        rows.push(Row::Menu("Results not copied yet".into(), all));
    }
    if !rows.is_empty() {
        rows.push(Row::Line);
    }
    rows.push(Row::Item("Settings…".into(), Pick::Settings));
    rows
}

/// The menu, which the caller destroys; an item's id is its place in `picks`
/// plus one.
unsafe fn build_menu(rows: &[Row], picks: &mut Vec<Pick>) -> HMENU {
    let menu = CreatePopupMenu();
    for row in rows {
        match row {
            Row::Item(text, pick) => {
                picks.push(pick.clone());
                AppendMenuW(menu, MF_STRING, picks.len(), crate::platform::wide(text).as_ptr());
            }
            Row::Line => {
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            }
            Row::Menu(text, rows) => {
                let sub = build_menu(rows, picks);
                AppendMenuW(menu, MF_POPUP, sub as usize, crate::platform::wide(text).as_ptr());
            }
        }
    }
    menu
}

fn show_menu(hwnd: HWND) {
    // Tasks and results come and go while it's open: a choice is for one that
    // was listed.
    let rows = menu_rows(tasks::running(), held::list());
    let mut picks = Vec::new();
    let picked = unsafe {
        let menu = build_menu(&rows, &mut picks);
        let mut at: POINT = std::mem::zeroed();
        GetCursorPos(&mut at);
        // Else a click elsewhere doesn't close it.
        SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, 0, hwnd, std::ptr::null()) as usize;
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu); // and the ones in it
        picked
    };
    match picked.checked_sub(1).and_then(|i| picks.get(i)) {
        None => {}
        Some(Pick::Settings) => open_settings(),
        Some(Pick::Action(button)) => activate(button.clone()),
        Some(Pick::CopyHeld(id)) => crate::tray::requests::copy_held(hwnd, *id),
        Some(Pick::ForgetHeld(ids)) => held::forget(ids),
    }
}

/// A task in the menu, from what its toast says. `&` would underline a letter,
/// and a tab start a column.
fn cancel_label(text: &str) -> String {
    let text: String = text.trim().replace('\n', " · ").replace(char::is_control, " ");
    let cut = if text.chars().count() > 60 { text.chars().take(59).chain(['…']).collect() } else { text };
    format!("Cancel: {}", cut.replace('&', "&&"))
}

#[cfg(test)]
mod menu_tests {
    use super::*;
    use crate::base::notices::TaskId;

    #[test]
    fn a_task_is_one_plain_line_in_the_menu() {
        assert_eq!(super::cancel_label("Converting 1 of 2, 40%\nCats & dogs\t1.mp4"), "Cancel: Converting 1 of 2, 40% · Cats && dogs 1.mp4");
        let long = super::cancel_label(&"ש".repeat(200));
        assert!(long.ends_with('…') && long.chars().count() < 70);
    }

    /// The items with what they do, those of the submenu after a `>`.
    fn shown(rows: &[Row]) -> Vec<(String, Option<Pick>)> {
        rows.iter()
            .flat_map(|r| match r {
                Row::Item(text, pick) => vec![(text.clone(), Some(pick.clone()))],
                Row::Line => vec![("-".into(), None)],
                Row::Menu(text, rows) => std::iter::once((text.clone(), None)).chain(shown(rows).into_iter().map(|(t, p)| (format!("> {t}"), p))).collect(),
            })
            .collect()
    }

    #[test]
    fn held_results_are_offered_the_last_first() {
        assert_eq!(shown(&menu_rows(vec![], vec![])), [("Settings…".into(), Some(Pick::Settings))]);
        let held = vec![(HeldId(2), "Dictation, just now".to_string()), (HeldId(1), "Cleaned text, 3 min ago".into())];
        let rows = menu_rows(vec![Snapshot::new(TaskId(7), "Converting")], held);
        let (first, second) = (Some(Pick::CopyHeld(HeldId(2))), Some(Pick::CopyHeld(HeldId(1))));
        assert_eq!(shown(&rows), [
            ("Cancel: Converting".to_string(), Some(Pick::Action(Button::CancelTask(TaskId(7))))),
            ("Copy last result: Dictation, just now".into(), first.clone()),
            ("Results not copied yet".into(), None),
            ("> Copy: Dictation, just now".into(), first.clone()),
            ("> Copy: Cleaned text, 3 min ago".into(), second),
            ("> -".into(), None),
            ("> Forget these results".into(), Some(Pick::ForgetHeld(vec![HeldId(2), HeldId(1)]))),
            ("-".into(), None),
            ("Settings…".into(), Some(Pick::Settings)),
        ]);
        // An item's number leads to what it says.
        let mut picks = Vec::new();
        unsafe {
            let menu = build_menu(&rows, &mut picks);
            assert_eq!(GetMenuItemCount(menu), 5);
            assert_eq!(GetMenuItemID(GetSubMenu(menu, 2), 1), 4);
            DestroyMenu(menu);
        }
        assert_eq!((picks[3].clone(), picks.len()), (Pick::CopyHeld(HeldId(1)), 6));
    }
}

impl Button {
    pub fn label(&self) -> &'static str {
        match self {
            Button::ShowFile(_) => "Show in folder",
            Button::CancelTask(_) => "Cancel",
            Button::Settings(_) | Button::Windows(_) => "Open settings",
            Button::CopyHeld(_) => "Copy",
            Button::RestoreSaved => "Restore backup",
        }
    }
}

pub fn activate(button: Button) {
    match button {
        Button::CancelTask(id) => tasks::cancel(id),
        Button::Settings(page) => show_settings(Some(page)),
        Button::ShowFile(path) => crate::jobs::launch(MAIN_WND.get(), "show in folder".into(), move || Ok(crate::platform::shell::reveal(&path))),
        Button::Windows(address) => crate::jobs::launch(MAIN_WND.get(), "Windows Settings".into(), move || Ok(crate::platform::shell::open(address))),
        Button::CopyHeld(id) => crate::tray::requests::copy_held(MAIN_WND.get(), id),
        Button::RestoreSaved => restore_saved(),
    }
}

/// Shortcuts go on meanwhile.
fn restore_saved() {
    use crate::saved_texts::migration;
    match crate::platform::wait::background(migration::restore) {
        Ok(replaced) => {
            crate::tray::requests::reload_settings(MAIN_WND.get());
            notify(replaced.notice(), Kind::News);
        }
        Err(e) => notify(e, Kind::Error),
    }
}

pub fn open_settings() {
    show_settings(None);
}

fn show_settings(page: Option<crate::spotlight::control::Page>) {
    if let Err(e) = crate::spotlight::settings(page) {
        notify(&e, Kind::Error);
    }
}
