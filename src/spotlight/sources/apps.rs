//! Installed apps, from the shell's Applications folder (shell:AppsFolder):
//! one list with the Start menu's desktop apps and the Store (packaged) apps,
//! each launched by its AUMID or parsing path the way Start launches it.
//!
//! The list is read on a background thread into a process-wide index and
//! re-read when a search finds it more than a minute old; queries only read
//! it. Icons come from the shell, are encoded to PNG once and kept by parsing
//! name across re-reads.
//!
//! COM is used through raw vtables, as in `tools.rs`: windows-sys has no COM
//! wrappers and the `windows` crate would rebuild GPUI's copy.

use crate::spotlight::rank::app_priority;
use crate::spotlight::fuzzy::fuzzy;
use crate::spotlight::item::{Item, Query};
use crate::spotlight::source::{Activation, Source};
use gpui_kit::{Image, ImageFormat};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows_sys::core::GUID;

/// The view that draws these items.
pub const KIND: &str = "app";
pub const NAME: &str = "apps";
/// Apps beat files that match equally well (the ranker adds `app_priority`
/// on top for good matches).
const BOOST: f32 = 15.;
/// A search re-reads the list (in the background) when it is older than this.
const STALE: Duration = Duration::from_secs(60);
/// How long the first search waits for the first list.
const FIRST_WAIT: Duration = Duration::from_millis(1500);
/// Icon size in logical pixels; the row draws it at 24.
const ICON_PX: u32 = 24;
const APPS_FOLDER: &str = "shell:AppsFolder\\";

/// One app, as the view and activation see it.
pub struct AppHit {
    /// AUMID for Store apps and most desktop apps, else a path that may start
    /// with a known folder's GUID. `shell:AppsFolder\<this>` launches it.
    pub parsing: String,
    /// What a desktop app's shortcut points at (an exe, a steam:// URL...).
    pub target: Option<String>,
    /// A Store app's package folder.
    pub package_dir: Option<String>,
    pub store: bool,
    pub icon: Option<Arc<Image>>,
}

struct Entry {
    name: String,
    parsing: String,
    target: Option<String>,
    package_dir: Option<String>,
    /// The target's file name without extension, lowercased, for "code" -> Code.exe.
    exe: Option<String>,
}

impl Entry {
    fn store(&self) -> bool {
        self.package_dir.is_some() || (self.target.is_none() && self.parsing.contains('!'))
    }
}

struct Index {
    apps: Vec<Entry>,
    built: Instant,
}

static INDEX: Mutex<Option<Arc<Index>>> = Mutex::new(None);
static READY: Condvar = Condvar::new();
static BUILDING: AtomicBool = AtomicBool::new(false);
static ICONS: Mutex<Option<HashMap<String, Arc<Image>>>> = Mutex::new(None);
/// Set in the tray, which reads the list only to open apps by shortcut.
static NO_ICONS: AtomicBool = AtomicBool::new(false);

/// Reads no icons from now on (they cost memory and time, and the tray
/// shows none).
pub fn skip_icons() {
    NO_ICONS.store(true, Ordering::Relaxed);
}

/// Starts reading the app list, so it's ready by the first search. Cheap to
/// call again: it does nothing while a read runs or the list is fresh.
pub fn prewarm() {
    let stale = INDEX.lock().unwrap().as_ref().is_none_or(|i| i.built.elapsed() > STALE);
    if stale && !BUILDING.swap(true, Ordering::AcqRel) {
        let started = std::thread::Builder::new().name("apps-index".into()).spawn(|| {
            let _com = ComApartment::enter();
            let (apps, items) = read_apps();
            *INDEX.lock().unwrap() = Some(Arc::new(Index { apps, built: Instant::now() }));
            READY.notify_all();
            if !NO_ICONS.load(Ordering::Relaxed) {
                load_icons(items);
            }
            BUILDING.store(false, Ordering::Release);
        });
        if started.is_err() {
            BUILDING.store(false, Ordering::Release);
        }
    }
}

/// The current list; the first time, waits a little for it.
fn index() -> Option<Arc<Index>> {
    prewarm();
    let mut g = INDEX.lock().unwrap();
    let deadline = Instant::now() + FIRST_WAIT;
    while g.is_none() {
        let left = deadline.checked_duration_since(Instant::now())?;
        g = READY.wait_timeout(g, left).unwrap().0;
    }
    g.clone()
}

fn icon(parsing: &str) -> Option<Arc<Image>> {
    ICONS.lock().unwrap().as_ref()?.get(parsing).cloned()
}

pub struct Apps;

impl Apps {
    pub fn new() -> Self {
        Apps
    }
}

impl Source for Apps {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, query: &Query, cancel: &AtomicBool) -> Result<Vec<Item>, String> {
        let q = query.text.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let Some(index) = index() else { return Ok(Vec::new()) };
        let mut found: Vec<(f32, Item)> = Vec::new();
        for app in &index.apps {
            if cancel.load(Ordering::Relaxed) {
                return Ok(Vec::new());
            }
            let by_name = fuzzy(q, &app.name);
            let by_exe = app.exe.as_deref().and_then(|e| fuzzy(q, e)).map(|m| m.score);
            let (score, highlights, boost) = match (by_name, by_exe) {
                (Some(m), _) => (m.score, m.ranges, BOOST),
                // Only the exe matched: the ranker sees no title match, so carry
                // part of the exe's score in the boost, with the same priority a
                // name match would get.
                (None, Some(s)) => (s * 0.7, Vec::new(), BOOST + s * 0.4 + app_priority(s)),
                (None, None) => continue,
            };
            let mut item = app_item(app);
            item.highlights = highlights;
            item.boost = boost;
            found.push((score, item));
        }
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        found.truncate(query.limit);
        Ok(found
            .into_iter()
            .enumerate()
            .map(|(rank, (_, mut item))| {
                item.source_rank = rank;
                item
            })
            .collect())
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        let parsing = id.strip_prefix(APPS_FOLDER)?;
        let index = index()?;
        let mut item = app_item(index.apps.iter().find(|a| a.parsing == parsing)?);
        item.boost = BOOST;
        Some(item)
    }

    fn activate(&self, item: &Item, how: Activation) -> Result<(), String> {
        let hit = item.data::<AppHit>().ok_or("not an app")?;
        let launch = format!("{APPS_FOLDER}{}", hit.parsing);
        match how {
            Activation::Open => shell_execute("open", &launch, None),
            Activation::Admin if hit.store => shell_execute("open", &launch, None),
            Activation::Admin => match hit.target.as_deref().filter(|t| is_file_path(t) && t.to_ascii_lowercase().ends_with(".exe")) {
                Some(exe) => shell_execute("runas", exe, std::path::Path::new(exe).parent().and_then(|d| d.to_str())),
                None => shell_execute("runas", &launch, None),
            },
            Activation::Reveal => {
                if let Some(t) = hit.target.as_deref().filter(|t| is_file_path(t)) {
                    return std::process::Command::new("explorer.exe")
                        .arg(format!("/select,{t}"))
                        .spawn()
                        .map(|_| ())
                        .map_err(|e| format!("Could not open Explorer: {e}"));
                }
                if let Some(d) = &hit.package_dir {
                    return shell_execute("open", d, None);
                }
                Err(format!("{} has no file to show.", item.title))
            }
        }
    }
}

/// An app's row, without match marks or boost.
fn app_item(app: &Entry) -> Item {
    let hit = AppHit { parsing: app.parsing.clone(), target: app.target.clone(), package_dir: app.package_dir.clone(), store: app.store(), icon: icon(&app.parsing) };
    let subtitle = match (&app.target, hit.store) {
        (Some(t), _) => t.clone(),
        (None, true) => String::new(), // no path to show; the icon says it's an app
        (None, false) => app.parsing.clone(),
    };
    Item::new(NAME, KIND, format!("{APPS_FOLDER}{}", app.parsing), app.name.clone(), subtitle, 0, Arc::new(hit))
}

fn is_file_path(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() > 2 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')) || s.starts_with("\\\\")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub(crate) fn shell_execute(verb: &str, file: &str, dir: Option<&str>) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (verb_w, file_w) = (wide(verb), wide(file));
    let dir_w = dir.map(wide);
    let r = unsafe { ShellExecuteW(null_mut(), verb_w.as_ptr(), file_w.as_ptr(), null(), dir_w.as_ref().map_or(null(), |d| d.as_ptr()), SW_SHOWNORMAL) } as isize;
    match r {
        33.. => Ok(()),
        5 if verb == "runas" => Err("Not started: running as administrator was declined.".into()),
        _ => Err(format!("Could not start {file} (error {r}).")),
    }
}

// ---------------------------------------------------------------- filtering

/// Uninstallers and things that aren't programs (readmes, manuals, web links).
fn hidden(name: &str, target: Option<&str>) -> bool {
    let n = name.to_lowercase();
    if n.starts_with("uninstall") || n.split(|c: char| !c.is_alphanumeric()).any(|w| w == "uninstall") {
        return true;
    }
    let Some(t) = target else { return false };
    let t = t.to_ascii_lowercase();
    if t.starts_with("http://") || t.starts_with("https://") {
        return true;
    }
    let file = t.rsplit(['\\', '/']).next().unwrap_or(&t);
    if file.starts_with("unins0") || matches!(file, "uninst.exe" | "uninstall.exe" | "uninstaller.exe") {
        return true;
    }
    let ext = file.rsplit_once('.').map_or("", |(_, e)| e);
    is_file_path(&t) && matches!(ext, "txt" | "pdf" | "chm" | "htm" | "html" | "url" | "md" | "rtf" | "doc" | "docx" | "zip" | "hlp" | "log" | "ini")
}

// ---------------------------------------------------------------- raw COM

const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
const IID_ISHELL_ITEM2: GUID = GUID::from_u128(0x7e9fb0d3_919f_4307_ab2e_9b1860310c93);
const IID_IENUM_SHELL_ITEMS: GUID = GUID::from_u128(0x70629033_e363_4a28_a567_0db78006e6d7);
const IID_ISHELL_ITEM_IMAGE_FACTORY: GUID = GUID::from_u128(0xbcc18b79_ba16_442f_80c4_8a59c30c463b);
const SIIGBF_ICONONLY: i32 = 0x4;
const SIIGBF_THUMBNAILONLY: i32 = 0x8;

#[repr(C)]
struct PropKey {
    fmtid: GUID,
    pid: u32,
}

#[link(name = "propsys", kind = "raw-dylib")]
extern "system" {
    fn PSGetPropertyKeyFromName(name: *const u16, key: *mut PropKey) -> i32;
}

fn prop_key(name: &str) -> Option<PropKey> {
    let w = wide(name);
    let mut k = PropKey { fmtid: GUID::from_u128(0), pid: 0 };
    (unsafe { PSGetPropertyKeyFromName(w.as_ptr(), &mut k) } >= 0).then_some(k)
}

/// Owned COM interface pointer; Release on drop.
struct Com(*mut c_void);

impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            let f: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.slot(2));
            f(self.0);
        }
    }
}

impl Com {
    fn new(p: *mut c_void) -> Option<Com> {
        (!p.is_null()).then_some(Com(p))
    }

    unsafe fn slot(&self, idx: usize) -> *const c_void {
        let vtbl = *(self.0 as *const *const *const c_void);
        *vtbl.add(idx)
    }

    fn qi(&self, iid: &GUID) -> Option<Com> {
        unsafe {
            let f: extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 = std::mem::transmute(self.slot(0));
            let mut out = null_mut();
            if f(self.0, iid, &mut out) < 0 {
                return None;
            }
            Com::new(out)
        }
    }
}

/// Takes a CoTaskMem string.
unsafe fn take_string(p: *mut u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
    windows_sys::Win32::System::Com::CoTaskMemFree(p as *const c_void);
    Some(s)
}

/// IShellItem::GetDisplayName (slot 5).
fn display_name(item: &Com, sigdn: i32) -> Option<String> {
    unsafe {
        let f: extern "system" fn(*mut c_void, i32, *mut *mut u16) -> i32 = std::mem::transmute(item.slot(5));
        let mut p = null_mut();
        if f(item.0, sigdn, &mut p) < 0 {
            return None;
        }
        take_string(p)
    }
}

/// IShellItem2::GetString (slot 17); None when empty or missing.
fn string_prop(item2: &Com, key: &PropKey) -> Option<String> {
    unsafe {
        let f: extern "system" fn(*mut c_void, *const PropKey, *mut *mut u16) -> i32 = std::mem::transmute(item2.slot(17));
        let mut p = null_mut();
        if f(item2.0, key, &mut p) < 0 {
            return None;
        }
        take_string(p).filter(|s| !s.trim().is_empty())
    }
}

/// Initializes COM (apartment-threaded) on this thread for its lifetime.
pub(crate) struct ComApartment(bool);

impl ComApartment {
    pub(crate) fn enter() -> Self {
        use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
        ComApartment(unsafe { CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) } >= 0)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows_sys::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Reads the Applications folder: the apps, sorted by name, and the shell
/// items of those whose icon isn't cached yet. COM must be initialized.
fn read_apps() -> (Vec<Entry>, Vec<(String, Com)>) {
    use windows_sys::Win32::UI::Shell::{SHGetKnownFolderItem, BHID_EnumItems, FOLDERID_AppsFolder, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING};
    let mut apps: Vec<Entry> = Vec::new();
    let mut items: Vec<(String, Com)> = Vec::new();
    let cached: std::collections::HashSet<String> = ICONS.lock().unwrap().as_ref().map(|c| c.keys().cloned().collect()).unwrap_or_default();
    unsafe {
        let mut p = null_mut();
        if SHGetKnownFolderItem(&FOLDERID_AppsFolder, 0, null_mut(), &IID_ISHELL_ITEM, &mut p) < 0 {
            crate::log!("apps: could not open the Applications folder");
            return (apps, items);
        }
        let Some(folder) = Com::new(p) else { return (apps, items) };
        // IShellItem::BindToHandler (slot 3)
        let bind: extern "system" fn(*mut c_void, *mut c_void, *const GUID, *const GUID, *mut *mut c_void) -> i32 = std::mem::transmute(folder.slot(3));
        let mut e = null_mut();
        if bind(folder.0, null_mut(), &BHID_EnumItems, &IID_IENUM_SHELL_ITEMS, &mut e) < 0 {
            crate::log!("apps: could not list the Applications folder");
            return (apps, items);
        }
        let Some(en) = Com::new(e) else { return (apps, items) };
        // IEnumShellItems::Next (slot 3)
        let next: extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut u32) -> i32 = std::mem::transmute(en.slot(3));
        let target_key = prop_key("System.Link.TargetParsingPath");
        let package_key = prop_key("System.AppUserModel.PackageInstallPath");
        let mut seen = std::collections::HashSet::new();
        let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()).to_lowercase();
        loop {
            let mut it = null_mut();
            let mut got = 0u32;
            if next(en.0, 1, &mut it, &mut got) != 0 || got == 0 {
                break; // S_FALSE: done
            }
            let Some(item) = Com::new(it) else { break };
            let (Some(name), Some(parsing)) = (display_name(&item, SIGDN_NORMALDISPLAY), display_name(&item, SIGDN_PARENTRELATIVEPARSING)) else { continue };
            let name = name.trim().to_string();
            if name.is_empty() || !seen.insert(parsing.to_lowercase()) {
                continue;
            }
            let item2 = item.qi(&IID_ISHELL_ITEM2);
            let get = |k: &Option<PropKey>| item2.as_ref().zip(k.as_ref()).and_then(|(i, k)| string_prop(i, k));
            let target = get(&target_key);
            if hidden(&name, target.as_deref()) {
                continue;
            }
            let package_dir = get(&package_key);
            // Not for Windows' own hosts (notepad.exe opening a readme, rundll32...).
            let exe = target.as_deref().filter(|t| is_file_path(t) && !t.to_lowercase().starts_with(&windir)).and_then(|t| std::path::Path::new(t).file_stem()).map(|s| s.to_string_lossy().to_lowercase());
            if !cached.contains(&parsing) {
                items.push((parsing.clone(), item));
            }
            apps.push(Entry { name, parsing, target, package_dir, exe });
        }
    }
    apps.sort_by_cached_key(|a| a.name.to_lowercase());
    (apps, items)
}

/// Fills the icon cache from shell items; on the index thread.
fn load_icons(items: Vec<(String, Com)>) {
    let px = icon_pixels();
    for (parsing, item) in items {
        if let Some(png) = item.qi(&IID_ISHELL_ITEM_IMAGE_FACTORY).and_then(|f| image(&f, px, SIIGBF_ICONONLY)) {
            let img = Arc::new(Image::from_bytes(ImageFormat::Png, png));
            ICONS.lock().unwrap().get_or_insert_with(HashMap::new).insert(parsing, img);
        }
    }
}

/// The Windows icon of anything the shell can name (a path, an AppsFolder
/// id), or the picture itself for an image, as PNG bytes at `px` square.
/// COM must be initialized on this thread.
pub(crate) fn icon_png(parsing: &str, px: u32) -> Option<Vec<u8>> {
    // Images show their picture; everything else its icon, not a thumbnail.
    let ext = std::path::Path::new(parsing).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let flags = if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "svg" | "heic") { 0 } else { SIIGBF_ICONONLY };
    image(&image_factory(parsing)?, px, flags)
}

/// A file's thumbnail, as Explorer shows it, as PNG bytes at most `px` wide
/// and high; none if Windows can't make one. COM as for [`icon_png`].
pub(crate) fn thumbnail_png(path: &str, px: u32) -> Option<Vec<u8>> {
    image(&image_factory(path)?, px, SIIGBF_THUMBNAILONLY)
}

fn image_factory(parsing: &str) -> Option<Com> {
    let w = wide(parsing);
    let mut p = null_mut();
    if unsafe { windows_sys::Win32::UI::Shell::SHCreateItemFromParsingName(w.as_ptr(), null_mut(), &IID_ISHELL_ITEM_IMAGE_FACTORY, &mut p) } < 0 {
        return None;
    }
    Com::new(p)
}

/// The icon size in device pixels for the system DPI.
fn icon_pixels() -> u32 {
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96);
    (ICON_PX * dpi).div_ceil(96)
}

/// IShellItemImageFactory::GetImage (slot 3) as PNG bytes.
fn image(factory: &Com, px: u32, flags: i32) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::SIZE;
    use windows_sys::Win32::Graphics::Gdi::HBITMAP;
    unsafe {
        let f: extern "system" fn(*mut c_void, SIZE, i32, *mut HBITMAP) -> i32 = std::mem::transmute(factory.slot(3));
        let mut hbm: HBITMAP = null_mut();
        if f(factory.0, SIZE { cx: px as i32, cy: px as i32 }, flags, &mut hbm) < 0 || hbm.is_null() {
            return None;
        }
        let rgba = bitmap_rgba(hbm);
        windows_sys::Win32::Graphics::Gdi::DeleteObject(hbm);
        let (w, h, rgba) = rgba?;
        encode_png(w, h, &rgba)
    }
}

/// A 32bpp bitmap's pixels as straight-alpha RGBA, top row first.
unsafe fn bitmap_rgba(hbm: windows_sys::Win32::Graphics::Gdi::HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Graphics::Gdi::*;
    let mut bm: BITMAP = std::mem::zeroed();
    if GetObjectW(hbm, std::mem::size_of::<BITMAP>() as i32, &mut bm as *mut BITMAP as *mut c_void) == 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
    if w <= 0 || h <= 0 || w > 1024 || h > 1024 {
        return None;
    }
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h, // top-down
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    let dc = GetDC(null_mut());
    let lines = GetDIBits(dc, hbm, 0, h as u32, px.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
    ReleaseDC(null_mut(), dc);
    if lines != h {
        return None;
    }
    bgra_premultiplied_to_rgba(&mut px);
    Some((w as u32, h as u32, px))
}

/// Shell bitmaps are BGRA with premultiplied alpha; bitmaps with no alpha
/// at all (every byte 0) are opaque.
fn bgra_premultiplied_to_rgba(px: &mut [u8]) {
    let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
    for p in px.chunks_exact_mut(4) {
        p.swap(0, 2);
        if !has_alpha {
            p[3] = 255;
        } else if p[3] != 0 && p[3] != 255 {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().ok()?;
    writer.write_image_data(rgba).ok()?;
    writer.finish().ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_by_parsing_name() {
        let _com = ComApartment::enter();
        let is_png = |b: Option<Vec<u8>>| b.is_some_and(|b| b.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(is_png(icon_png(r"C:\Windows\notepad.exe", 48)), "exe");
        assert!(icon_png(r"C:\Windows\no such file.exe", 48).is_none());
        // an image gives its picture: a 2x2 red PNG
        let dir = std::env::temp_dir().join(format!("drawer-nick-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("red.png");
        std::fs::write(&file, encode_png(2, 2, &[255, 0, 0, 255].repeat(4)).unwrap()).unwrap();
        let png = icon_png(&file.to_string_lossy(), 48);
        let thumb = thumbnail_png(&file.to_string_lossy(), 96);
        let text = dir.join("not an image.png");
        std::fs::write(&text, "text").unwrap();
        let none = thumbnail_png(&text.to_string_lossy(), 96);
        std::fs::remove_dir_all(&dir).ok();
        assert!(is_png(png), "png");
        assert!(is_png(thumb) && none.is_none(), "thumbnail");
        // an app by its AppsFolder id
        let (apps, _) = read_apps();
        let app = apps.first().expect("some app");
        assert!(is_png(icon_png(&format!("{APPS_FOLDER}{}", app.parsing), 48)), "{}", app.parsing);
    }

    #[test]
    fn hides_uninstallers_and_documents() {
        assert!(hidden("Uninstall WizTree", Some(r"C:\Program Files\WizTree\unins000.exe")));
        assert!(hidden("Foo Uninstall", None));
        assert!(hidden("Setup", Some(r"C:\Program Files\Foo\uninst.exe")));
        assert!(hidden("Manual", Some(r"C:\Games\X\Manual.pdf")));
        assert!(hidden("Foo on the Web", Some("https://example.com/")));
        assert!(!hidden("Revo Uninstaller", Some(r"C:\Program Files\VS Revo Group\Revo Uninstaller\RevoUnin.exe")));
        assert!(!hidden("Pirates!", Some("steam://rungameid/3920")));
        assert!(!hidden("Terminal", None));
    }

    #[test]
    fn unpremultiplies() {
        let mut px = vec![0, 0, 128, 128, 10, 20, 30, 0];
        bgra_premultiplied_to_rgba(&mut px);
        assert_eq!(px, vec![255, 0, 0, 128, 30, 20, 10, 0]);
        let mut opaque = vec![1, 2, 3, 0];
        bgra_premultiplied_to_rgba(&mut opaque);
        assert_eq!(opaque, vec![3, 2, 1, 255]);
    }

    /// Reads the real Applications folder: `cargo test real_index -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_index() {
        let _com = ComApartment::enter();
        let t = Instant::now();
        let (apps, items) = read_apps();
        let took = t.elapsed();
        let n = items.len();
        load_icons(items);
        println!("{} apps in {took:?}; {n} icons in {:?}", apps.len(), t.elapsed() - took);
        for a in apps.iter().take(8) {
            println!("  {} | {} | {:?} | {:?}", a.name, a.parsing, a.target, a.package_dir);
        }
        assert!(apps.len() > 10);
        *INDEX.lock().unwrap() = Some(Arc::new(Index { apps, built: Instant::now() }));
        let t = Instant::now();
        let (again, todo) = read_apps();
        println!("re-read: {} apps, {} icons to load, in {:?}", again.len(), todo.len(), t.elapsed());

        let src = Apps::new();
        for q in ["note", "term", "chrome", "code"] {
            let items = src.search(&Query { text: q.into(), limit: 5 }, &AtomicBool::new(false)).unwrap();
            println!("{q:?}:");
            for it in &items {
                let hit = it.data::<AppHit>().unwrap();
                println!("  {} [{}] boost {} icon {:?}", it.title, it.subtitle, it.boost, hit.icon.as_ref().map(|i| i.bytes().len()));
            }
        }
        let note = src.search(&Query { text: "note".into(), limit: 10 }, &AtomicBool::new(false)).unwrap();
        assert!(note.iter().any(|i| i.title.to_lowercase().contains("notepad")));

        let icons = ICONS.lock().unwrap();
        let icons = icons.as_ref().expect("no icons");
        println!("{} icons cached", icons.len());
        let png = icons.values().next().unwrap().bytes().to_vec();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let dec = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        let info = dec.info();
        println!("icon {}x{}", info.width, info.height);
        assert!(info.width >= ICON_PX);
    }
}
