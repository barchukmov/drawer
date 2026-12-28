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

use crate::platform::shell::{self, LaunchOutcome};
use crate::platform::{com::{Com, ComApartment}, images, wide};
use crate::search::item::{Evidence, Icon, Item, Query, PLAIN};
use crate::search::source::{elevates, only_opens, opens, Activation, Answer, Source, Weight};
use crate::spotlight::fuzzy::fuzzy;
use crate::spotlight::links;
use crate::core::commands::{after_launch, Act, Offer};
use crate::core::registry::Registry;
use gpui_kit::{Image, ImageFormat};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows_sys::core::GUID;

pub const NAME: &str = "apps";
/// Apps beat files that match equally well (for good matches, the ranker adds
/// what `Weight::Launch` is worth).
const BOOST: f32 = 15.;
/// A search re-reads the list (in the background) when it is older than this.
const STALE: Duration = Duration::from_secs(60);
/// How long the first search waits for the first list.
const FIRST_WAIT: Duration = Duration::from_millis(1500);
/// Icon size in logical pixels; the row draws it at 24.
const ICON_PX: u32 = 24;
const APPS_FOLDER: &str = "shell:AppsFolder\\";

/// One app, to open it.
struct AppHit {
    /// AUMID for Store apps and most desktop apps, else a path that may start
    /// with a known folder's GUID. `shell:AppsFolder\<this>` launches it.
    parsing: String,
    /// What a desktop app's shortcut points at (an exe, a steam:// URL...).
    target: Option<String>,
    /// A Store app's package folder.
    package_dir: Option<String>,
    store: bool,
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

/// In the tray, when a shortcut opens an app: the list, read ahead. No icons from
/// now on, as they cost memory and time, and the tray shows none.
pub fn prewarm_for_shortcuts() {
    NO_ICONS.store(true, Ordering::Relaxed);
    prewarm();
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

pub struct Apps<'a>(pub &'a Registry);

/// How it can be opened. A Store app always asks Windows itself whether it may
/// run as administrator, and what isn't a program or a file (a Steam game, a web
/// page) can't.
fn ways(hit: &AppHit) -> Vec<Activation> {
    let file = hit.target.as_deref().filter(|t| is_file_path(t));
    // Without a target, its own name may be the program's path.
    let program = if hit.target.is_some() { file } else { Some(hit.parsing.as_str()) };
    let mut ways = vec![Activation::Open];
    if file.is_some() || hit.package_dir.is_some() {
        ways.push(Activation::Reveal);
    }
    if !hit.store && program.is_some_and(elevates) {
        ways.push(Activation::Admin);
    }
    ways
}

fn launch(hit: &AppHit, title: &str, how: Activation) -> LaunchOutcome {
    if !ways(hit).contains(&how) {
        if let Err(e) = only_opens(how) {
            return LaunchOutcome::Failed(e);
        }
    }
    let launch = format!("{APPS_FOLDER}{}", hit.parsing);
    match how {
        Activation::Open => shell::open(&launch),
        Activation::Admin => match hit.target.as_deref().filter(|t| is_file_path(t) && t.to_ascii_lowercase().ends_with(".exe")) {
            Some(exe) => shell::run_as_admin(exe, std::path::Path::new(exe).parent()),
            None => shell::run_as_admin(&launch, None),
        },
        Activation::Reveal => {
            if let Some(t) = hit.target.as_deref().filter(|t| is_file_path(t)) {
                return shell::reveal(std::path::Path::new(t));
            }
            if let Some(d) = &hit.package_dir {
                return shell::open(d);
            }
            LaunchOutcome::Failed(format!("{title} has no file to show."))
        }
    }
}

impl Source for Apps<'_> {
    fn name(&self) -> &str {
        NAME
    }

    fn search(&self, query: &Query, cancel: &AtomicBool) -> Answer {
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
            let (score, evidence) = match (by_name, by_exe) {
                (Some(m), _) => (m.score, Evidence::marked(m.ranges)),
                // Only the exe matched, which its title doesn't tell.
                (None, Some(s)) => (s * 0.7, Evidence::other_name(s)),
                (None, None) => continue,
            };
            let mut item = app_item(app);
            item.evidence = evidence;
            item.boost = BOOST;
            found.push((score, item));
        }
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        found.truncate(query.candidates);
        Ok(found
            .into_iter()
            .enumerate()
            .map(|(rank, (_, mut item))| {
                item.source_rank = rank;
                item
            })
            .collect())
    }

    fn weight(&self) -> Weight {
        Weight::Launch
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        let parsing = id.strip_prefix(APPS_FOLDER)?;
        let index = index()?;
        let mut item = app_item(index.apps.iter().find(|a| a.parsing == parsing)?);
        item.boost = BOOST;
        Some(item)
    }

    fn activate(&self, item: &Item, how: Activation) -> LaunchOutcome {
        let Some(hit) = item.data::<AppHit>() else { return LaunchOutcome::Failed("not an app".into()) };
        launch(hit, &item.title, how)
    }

    fn offers(&self, item: &Item, _query: &str) -> Option<Vec<Offer>> {
        let Some(hit) = item.data::<AppHit>() else { return Some(Vec::new()) };
        let open = |how| {
            let item = item.clone();
            Act::Work(Arc::new(move || after_launch(item.data::<AppHit>().map_or(LaunchOutcome::Declined, |hit| launch(hit, &item.title, how)))))
        };
        // Some are a web page.
        let url = hit.target.as_deref().and_then(|t| links::copy(self.0, t));
        Some(opens(self.0, &ways(hit), open).into_iter().chain(url).collect())
    }
}

/// An app's row, without match marks or boost: only its name. Where it is, or
/// what Windows calls it, says nothing to anyone.
fn app_item(app: &Entry) -> Item {
    let hit = AppHit { parsing: app.parsing.clone(), target: app.target.clone(), package_dir: app.package_dir.clone(), store: app.store() };
    let mut it = Item::new(NAME, PLAIN, format!("{APPS_FOLDER}{}", app.parsing), app.name.clone(), String::new(), 0, Arc::new(hit));
    // Its own comes with a later search, if it isn't read yet.
    it.icon = Some(icon(&app.parsing).map_or_else(|| Icon::Sign("app-window".into()), Icon::Image));
    it
}

/// An app that opens `target`, or one of the Store.
#[cfg(test)]
pub(crate) fn sample(target: Option<&str>, store: bool) -> Item {
    app_item(&Entry { name: "X".into(), parsing: "Some.App".into(), target: target.map(Into::into), package_dir: store.then(|| r"C:\Program Files\WindowsApps\X".into()), exe: None })
}

fn is_file_path(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() > 2 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')) || s.starts_with("\\\\")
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
    let px = images::icon_pixels(ICON_PX);
    for (parsing, item) in items {
        if let Some(png) = images::item_icon_png(&item, px) {
            let img = Arc::new(Image::from_bytes(ImageFormat::Png, png));
            ICONS.lock().unwrap().get_or_insert_with(HashMap::new).insert(parsing, img);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::source::{ADMIN, COPY_URL, OPEN, REVEAL};

    #[test]
    fn icon_by_apps_folder_id() {
        let _com = ComApartment::enter();
        use crate::platform::images::icon_png;
        let (apps, _) = read_apps();
        let app = apps.first().expect("some app");
        assert!(icon_png(&format!("{APPS_FOLDER}{}", app.parsing), 48).is_some_and(|png| png.starts_with(b"\x89PNG\r\n\x1a\n")), "{}", app.parsing);
    }

    /// Whatever it is, it isn't a file to drag, show or convert.
    #[test]
    fn an_app_offers_what_its_target_allows() {
        let r = crate::search::fake::commands();
        for (target, store, want) in [
            (Some("https://a.b"), false, vec![OPEN, COPY_URL]),
            (Some("steam://rungameid/1"), false, vec![OPEN]),
            (Some(r"C:\none\a.exe"), false, vec![OPEN, REVEAL, ADMIN]),
            (None, true, vec![OPEN, REVEAL]),
            (None, false, vec![OPEN]),
        ] {
            let it = sample(target, store);
            assert_eq!(Apps(&r).offers(&it, "").unwrap().iter().map(|o| o.meta.id.clone()).collect::<Vec<_>>(), want, "{target:?}");
            assert!(Apps(&r).files(&it).is_empty() && Apps(&r).preview(&it).is_none());
            assert_eq!((&it.icon, it.kind), (&Some(Icon::Sign("app-window".into())), PLAIN)); // until its own is read
        }
        // What another source made isn't an app.
        assert!(Apps(&r).offers(&crate::search::fake::item(NAME, "x"), "").unwrap().is_empty());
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

        let src = Apps(crate::core::registry::shared());
        for q in ["note", "term", "chrome", "code"] {
            let items = src.search(&Query { text: q.into(), candidates: 5 }, &AtomicBool::new(false)).unwrap();
            println!("{q:?}:");
            for it in &items {
                println!("  {} [{}] boost {} icon {}", it.title, it.subtitle, it.boost, matches!(it.icon, Some(Icon::Image(_))));
            }
        }
        let note = src.search(&Query { text: "note".into(), candidates: 10 }, &AtomicBool::new(false)).unwrap();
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
