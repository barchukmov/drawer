//! Explorer helper tools: Windows Terminal and Zed here, 7-Zip zip/extract.
//! Explorer COM access is done through raw vtables (windows-sys has no COM wrappers).
//! Callers are on an STA thread with COM already initialized (`jobs::launch`),
//! several at once when the user opens several things.

use crate::platform::{shell::{self, LaunchOutcome}, wide};
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, FILE_ATTRIBUTE_DIRECTORY};
use windows_sys::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, SHGetKnownFolderPath, SHGetPathFromIDListW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, EnumWindows, FindWindowExW, GetClassNameW,
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow, ShowWindow, ASFW_ANY,
    SW_RESTORE,
};

// ---------------------------------------------------------------- helpers

unsafe fn from_wide_ptr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

/// A `Path` value from the registry, with `%VARS%` expanded.
fn registry_path(root: windows_sys::Win32::System::Registry::HKEY, key: &str) -> String {
    use windows_sys::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ};
    let (key, name) = (wide(key), wide("Path"));
    let mut buf = vec![0u16; 32 * 1024];
    let mut n = (buf.len() * 2) as u32;
    let ok = unsafe { RegGetValueW(root, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, null_mut(), buf.as_mut_ptr().cast(), &mut n) } == 0;
    if !ok {
        return String::new();
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Finds `name` (e.g. `es.exe`) the way a new terminal would: on our own
/// PATH, then on the *current* user and system PATH read from the registry
/// (a tool installed with winget after Drawer started isn't on our copy),
/// then in winget's Links folder and its package folders. Links are resolved
/// to the real file, so a tool's DLLs next to it still load.
pub fn find_tool(name: &str) -> Option<std::path::PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let local = env("LOCALAPPDATA").unwrap_or_default();
    let winget = Path::new(&local).join(r"Microsoft\WinGet");
    let paths = [
        std::env::var("PATH").unwrap_or_default(),
        registry_path(HKEY_CURRENT_USER, "Environment"),
        registry_path(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"),
    ]
    .join(";");
    let mut dirs: Vec<std::path::PathBuf> = std::env::split_paths(&paths).collect();
    dirs.push(winget.join("Links"));
    if let Ok(pkgs) = std::fs::read_dir(winget.join("Packages")) {
        dirs.extend(pkgs.flatten().map(|e| e.path()));
    }
    let found = dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())?;
    // Scoop puts a small program there that only starts the real one, which
    // then outlives it when it's stopped. The file beside it says where.
    let real = std::fs::read_to_string(found.with_extension("shim")).ok().and_then(|s| s.lines().find_map(|l| Some(l.strip_prefix("path = ")?.trim().trim_matches('"').to_string())));
    if let Some(real) = real.map(std::path::PathBuf::from).filter(|p| p.is_file()) {
        return Some(real);
    }
    Some(match std::fs::canonicalize(&found) {
        Ok(c) => {
            let s = c.to_string_lossy().into_owned();
            s.strip_prefix(r"\\?\").map(Into::into).unwrap_or(c)
        }
        Err(_) => found,
    })
}

fn is_dir(path: &str) -> bool {
    let w = wide(path);
    let a = unsafe { GetFileAttributesW(w.as_ptr()) };
    a != u32::MAX && a & FILE_ATTRIBUTE_DIRECTORY != 0
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

struct EnumCtx {
    class: String,
    visible_only: bool,
    out: Vec<HWND>,
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> i32 {
    let ctx = &mut *(lparam as *mut EnumCtx);
    if ctx.visible_only && IsWindowVisible(hwnd) == 0 {
        return 1;
    }
    if class_name(hwnd) == ctx.class {
        ctx.out.push(hwnd);
    }
    1
}

pub(crate) fn windows_of_class(class: &str, visible_only: bool) -> Vec<HWND> {
    let mut ctx = EnumCtx { class: class.to_string(), visible_only, out: Vec::new() };
    unsafe { EnumWindows(Some(enum_cb), &mut ctx as *mut EnumCtx as LPARAM) };
    ctx.out
}

/// Start a process via CreateProcessW; closes the handles right away.
fn spawn(cmdline: &str) -> bool {
    let mut cmd = wide(cmdline);
    unsafe {
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessW(
            null(),
            cmd.as_mut_ptr(),
            null(),
            null(),
            0,
            0,
            null(),
            null(),
            &si,
            &mut pi,
        );
        if ok == 0 {
            return false;
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        true
    }
}

pub(crate) fn activate(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
    }
}

// ---------------------------------------------------------------- raw COM

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID { data1: d1, data2: d2, data3: d3, data4: d4 }
}

const CLSID_SHELL_WINDOWS: GUID =
    guid(0x9BA05972, 0xF6A8, 0x11CF, [0xA4, 0x42, 0x00, 0xA0, 0xC9, 0x0A, 0x8F, 0x39]);
const IID_ISHELL_WINDOWS: GUID =
    guid(0x85CB6900, 0x4D95, 0x11CF, [0x96, 0x0C, 0x00, 0x80, 0xC7, 0xF4, 0xEE, 0x85]);
const IID_IWEB_BROWSER2: GUID =
    guid(0xD30C1661, 0xCDAF, 0x11D0, [0x8A, 0x3E, 0x00, 0xC0, 0x4F, 0xC9, 0xE2, 0x6E]);
const IID_ISERVICE_PROVIDER: GUID =
    guid(0x6D5140C1, 0x7436, 0x11CE, [0x80, 0x34, 0x00, 0xAA, 0x00, 0x60, 0x09, 0xFA]);
const SID_STOP_LEVEL_BROWSER: GUID =
    guid(0x4C96BE40, 0x915C, 0x11CF, [0x99, 0xD3, 0x00, 0xAA, 0x00, 0x4A, 0xE8, 0x37]);
const IID_ISHELL_BROWSER: GUID =
    guid(0x000214E2, 0x0000, 0x0000, [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
const IID_IFOLDER_VIEW: GUID =
    guid(0xCDE725B0, 0xCCC9, 0x4519, [0x91, 0x7E, 0x32, 0x5D, 0x72, 0xFA, 0xB4, 0xCE]);
const IID_IPERSIST_FOLDER2: GUID =
    guid(0x1AC3D9F0, 0x175C, 0x11D1, [0x95, 0xBE, 0x00, 0x60, 0x97, 0x97, 0xEA, 0x4F]);
const IID_ISHELL_ITEM_ARRAY: GUID =
    guid(0xB63EA76D, 0x1F85, 0x456F, [0xA1, 0x9C, 0x48, 0x15, 0x9E, 0xFA, 0x85, 0x8B]);

const SVGIO_SELECTION: u32 = 1;
const SIGDN_FILESYSPATH: i32 = 0x8005_8000u32 as i32;
const VT_I4: u16 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct Variant {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    val: [u64; 2], // 24 bytes total (x64 layout)
}

/// Owned COM interface pointer; Release on drop.
struct Com(*mut c_void);

impl Drop for Com {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let f: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.slot(2));
                f(self.0);
            }
        }
    }
}

impl Com {
    fn new(p: *mut c_void) -> Option<Com> {
        if p.is_null() {
            None
        } else {
            Some(Com(p))
        }
    }

    unsafe fn slot(&self, idx: usize) -> *const c_void {
        let vtbl = *(self.0 as *const *const *const c_void);
        *vtbl.add(idx)
    }

    /// QueryInterface (vtable 0).
    fn qi(&self, iid: &GUID) -> Option<Com> {
        unsafe {
            let f: extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 =
                std::mem::transmute(self.slot(0));
            let mut out = null_mut();
            if f(self.0, iid, &mut out) < 0 {
                return None;
            }
            Com::new(out)
        }
    }
}

/// Find the shell view of the active tab of Explorer window `fg`.
fn active_view(fg: HWND) -> Option<Com> {
    unsafe {
        // Active tab window (Windows 11 tabs); null when there are no tabs.
        let tab_class = wide("ShellTabWindowClass");
        let active_tab = FindWindowExW(fg, null_mut(), tab_class.as_ptr(), null());

        let mut sw_ptr = null_mut();
        let hr = CoCreateInstance(
            &CLSID_SHELL_WINDOWS,
            null_mut(),
            CLSCTX_ALL,
            &IID_ISHELL_WINDOWS,
            &mut sw_ptr,
        );
        if hr < 0 {
            return None;
        }
        let shell_windows = Com::new(sw_ptr)?;

        // IShellWindows: IDispatch(0-6), get_Count = 7, Item = 8
        let get_count: extern "system" fn(*mut c_void, *mut i32) -> i32 =
            std::mem::transmute(shell_windows.slot(7));
        let item: extern "system" fn(*mut c_void, Variant, *mut *mut c_void) -> i32 =
            std::mem::transmute(shell_windows.slot(8));
        let mut count = 0i32;
        if get_count(shell_windows.0, &mut count) < 0 {
            return None;
        }

        for i in 0..count {
            let v = Variant { vt: VT_I4, r1: 0, r2: 0, r3: 0, val: [i as u32 as u64, 0] };
            let mut disp = null_mut();
            if item(shell_windows.0, v, &mut disp) < 0 {
                continue;
            }
            let Some(disp) = Com::new(disp) else { continue };
            let Some(wb) = disp.qi(&IID_IWEB_BROWSER2) else { continue };

            // IWebBrowser2 : IWebBrowserApp : IWebBrowser : IDispatch.
            // IWebBrowser methods are 7..=31 (get_Busy = 31); IWebBrowserApp starts at
            // Quit = 32 ... get_Name = 36, get_HWND = 37.
            let get_hwnd: extern "system" fn(*mut c_void, *mut isize) -> i32 =
                std::mem::transmute(wb.slot(37));
            let mut h: isize = 0;
            if get_hwnd(wb.0, &mut h) < 0 || h != fg as isize {
                continue;
            }

            let Some(sp) = wb.qi(&IID_ISERVICE_PROVIDER) else { continue };
            // IServiceProvider::QueryService = 3
            let query_service: extern "system" fn(
                *mut c_void,
                *const GUID,
                *const GUID,
                *mut *mut c_void,
            ) -> i32 = std::mem::transmute(sp.slot(3));
            let mut sb_ptr = null_mut();
            if query_service(sp.0, &SID_STOP_LEVEL_BROWSER, &IID_ISHELL_BROWSER, &mut sb_ptr) < 0 {
                continue;
            }
            let Some(sb) = Com::new(sb_ptr) else { continue };

            if !active_tab.is_null() {
                // IShellBrowser::GetWindow = 3
                let get_window: extern "system" fn(*mut c_void, *mut HWND) -> i32 =
                    std::mem::transmute(sb.slot(3));
                let mut tab: HWND = null_mut();
                if get_window(sb.0, &mut tab) < 0 || tab != active_tab {
                    continue;
                }
            }

            // IShellBrowser::QueryActiveShellView = 15
            let query_view: extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
                std::mem::transmute(sb.slot(15));
            let mut view = null_mut();
            if query_view(sb.0, &mut view) < 0 {
                continue;
            }
            if let Some(v) = Com::new(view) {
                return Some(v);
            }
        }
        None
    }
}

/// Folder of the active tab of Explorer window `fg` (class CabinetWClass), or None.
pub fn explorer_folder(fg: HWND) -> Option<String> {
    unsafe {
        let view = active_view(fg)?;
        let fv = view.qi(&IID_IFOLDER_VIEW)?;
        // IFolderView::GetFolder = 5
        let get_folder: extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 =
            std::mem::transmute(fv.slot(5));
        let mut pf = null_mut();
        if get_folder(fv.0, &IID_IPERSIST_FOLDER2, &mut pf) < 0 {
            return None;
        }
        let pf = Com::new(pf)?;
        // IPersistFolder2::GetCurFolder = 5
        let get_cur: extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
            std::mem::transmute(pf.slot(5));
        let mut pidl = null_mut();
        if get_cur(pf.0, &mut pidl) < 0 || pidl.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let ok = SHGetPathFromIDListW(pidl as *const _, buf.as_mut_ptr());
        CoTaskMemFree(pidl);
        if ok == 0 {
            return None;
        }
        let s = from_wide_ptr(buf.as_ptr());
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

/// Filesystem paths selected in the active tab of Explorer window `fg`.
pub fn explorer_selection(fg: HWND) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let Some(view) = active_view(fg) else { return out };
        let Some(fv) = view.qi(&IID_IFOLDER_VIEW) else { return out };
        // IFolderView::Items = 8
        let items: extern "system" fn(*mut c_void, u32, *const GUID, *mut *mut c_void) -> i32 =
            std::mem::transmute(fv.slot(8));
        let mut arr = null_mut();
        if items(fv.0, SVGIO_SELECTION, &IID_ISHELL_ITEM_ARRAY, &mut arr) < 0 {
            return out;
        }
        let Some(arr) = Com::new(arr) else { return out };
        // IShellItemArray::GetCount = 7, GetItemAt = 8
        let get_count: extern "system" fn(*mut c_void, *mut u32) -> i32 =
            std::mem::transmute(arr.slot(7));
        let get_item: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(arr.slot(8));
        let mut n = 0u32;
        if get_count(arr.0, &mut n) < 0 {
            return out;
        }
        for i in 0..n {
            let mut it = null_mut();
            if get_item(arr.0, i, &mut it) < 0 {
                continue;
            }
            let Some(it) = Com::new(it) else { continue };
            // IShellItem::GetDisplayName = 5
            let get_name: extern "system" fn(*mut c_void, i32, *mut *mut u16) -> i32 =
                std::mem::transmute(it.slot(5));
            let mut name: *mut u16 = null_mut();
            if get_name(it.0, SIGDN_FILESYSPATH, &mut name) < 0 || name.is_null() {
                continue;
            }
            let s = from_wide_ptr(name);
            CoTaskMemFree(name as *const c_void);
            if !s.is_empty() {
                out.push(s);
            }
        }
    }
    out
}

// ---------------------------------------------------------------- tools

fn desktop_dir() -> Option<String> {
    unsafe {
        let mut p: *mut u16 = null_mut();
        let hr = SHGetKnownFolderPath(&FOLDERID_Desktop, 0, null_mut(), &mut p);
        let s = if hr >= 0 { from_wide_ptr(p) } else { String::new() };
        if !p.is_null() {
            CoTaskMemFree(p as *const c_void);
        }
        if s.is_empty() {
            env("USERPROFILE").map(|u| format!(r"{u}\Desktop"))
        } else {
            Some(s)
        }
    }
}

/// Where "here" is for the window `fg`: with `selection`, the files and
/// folders selected in Explorer (or on the desktop); otherwise, or with none
/// selected, the folder it shows. Empty for any other window.
fn here(fg: HWND, selection: bool) -> Vec<String> {
    let class = if fg.is_null() { String::new() } else { class_name(fg) };
    let desktop = class == "Progman" || class == "WorkerW";
    if !desktop && class != "CabinetWClass" {
        return Vec::new();
    }
    let selected = if selection { explorer_selection(fg) } else { Vec::new() };
    if !selected.is_empty() {
        return selected;
    }
    let folder = if desktop { desktop_dir() } else { explorer_folder(fg) };
    folder.filter(|p| is_dir(p)).into_iter().collect()
}

/// What's in front when a launched window finally appears.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Front {
    /// Nothing, as while a UAC prompt is up on its own desktop.
    Nothing,
    /// What was in front when it was launched.
    Launched,
    /// The new window itself, or another new one of its program: a hand-off
    /// window, or a launch right before this one.
    New,
    /// A UAC prompt, where it isn't on its own desktop.
    Uac,
    Other,
}

/// Whether a new window may come to the front. It can take long (a UAC
/// prompt, a slow start), and by then the user may be typing elsewhere: a
/// window they went to themselves keeps the focus, and the new one waits
/// behind it. `launched_visible`: if the window the launch was for is closed
/// or hidden, Windows picked the next one, not the user.
fn may_take_front(front: Front, launched_visible: bool) -> bool {
    front != Front::Other || !launched_visible
}

fn front(class: &str, before: &[HWND], launched_from: [HWND; 2]) -> Front {
    let now = unsafe { GetForegroundWindow() };
    if now.is_null() {
        return Front::Nothing;
    }
    if launched_from.contains(&now) {
        return Front::Launched;
    }
    let its_class = class_name(now);
    if its_class == class && !before.contains(&now) {
        return Front::New;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(now, &mut pid) };
    if its_class == "Credential Dialog Xaml Host" || crate::platform::window::process_name(pid).eq_ignore_ascii_case("consent.exe") {
        return Front::Uac;
    }
    Front::Other
}

/// Takes a window of `now` that's neither in `before` nor already taken by
/// another launch, so two launches at once each get their own.
fn claim(claimed: &mut Vec<isize>, before: &[HWND], now: &[HWND]) -> Option<HWND> {
    let h = *now.iter().find(|h| !before.contains(h) && !claimed.contains(&(**h as isize)))?;
    claimed.push(h as isize);
    Some(h)
}

/// Waits up to `secs` for a window of `class` not in `before` that stays (a
/// first window may be a hand-off that closes at once), then brings it
/// forward, unless the user has moved on. `launched_from` is the window that
/// was in front when the launch was asked for.
fn activate_new_window(class: &str, before: &[HWND], launched_from: HWND, secs: u64, pump: &dyn Fn(u64)) -> bool {
    static CLAIMED: Mutex<Vec<isize>> = Mutex::new(Vec::new());
    // One at a time, or two new windows would keep taking the front from
    // each other.
    static FRONT: Mutex<()> = Mutex::new(());
    let deadline = Instant::now() + Duration::from_secs(secs);
    // Picked in the search bar, the window Windows went to as the bar hid
    // counts too. Not the bar itself: in front now, the user is in it.
    let now = unsafe { GetForegroundWindow() };
    let from = [launched_from, if now == crate::spotlight::find() { null_mut() } else { now }];
    while Instant::now() < deadline {
        let new = {
            let mut claimed = CLAIMED.lock().unwrap_or_else(|p| p.into_inner());
            claimed.retain(|&h| unsafe { IsWindow(h as HWND) } != 0);
            claim(&mut claimed, before, &windows_of_class(class, false))
        };
        let Some(hwnd) = new else {
            pump(50);
            continue;
        };
        pump(400);
        if unsafe { IsWindow(hwnd) } == 0 {
            continue; // the hand-off window
        }
        let _turn = FRONT.lock().unwrap_or_else(|p| p.into_inner());
        for _ in 0..5 {
            if !may_take_front(front(class, before, from), unsafe { IsWindowVisible(launched_from) } != 0) {
                crate::log!("{class}: opened behind the window the user went to");
                break;
            }
            activate(hwnd);
            pump(100);
            if unsafe { GetForegroundWindow() } == hwnd {
                break;
            }
        }
        return true;
    }
    false
}

/// Windows Terminal in the folder the window `fg` shows, else in the user's
/// own. `pump(ms)` waits while dispatching messages.
pub fn open_terminal(fg: HWND, pump: &dyn Fn(u64)) -> LaunchOutcome {
    const TERMINAL: &str = "CASCADIA_HOSTING_WINDOW_CLASS";

    let mut dir = here(fg, false).pop().or_else(|| env("USERPROFILE")).unwrap_or_else(|| r"C:\".into());
    let seen = windows_of_class(TERMINAL, false);
    // Elevated without a UAC prompt, when that's set up in Settings.
    let started = if crate::elevate::launch(&crate::elevate::Launch::Terminal { dir: dir.clone() }, pump) {
        LaunchOutcome::Opened
    } else {
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        // A trailing backslash would escape the closing quote.
        if dir.ends_with('\\') {
            dir.push('.');
        }
        // Through the shell, as Explorer and AutoHotkey's Run do: wt.exe is an
        // app alias, and a profile set to run as administrator makes it re-launch
        // itself elevated, which works reliably from ShellExecute.
        match shell::start_program("wt.exe", &format!("-d \"{dir}\"")) {
            LaunchOutcome::Failed(_) => LaunchOutcome::Failed("Windows Terminal (wt.exe) not found".into()),
            other => other,
        }
    };

    // With an elevated profile, a first window opens and closes at once and
    // the real one follows after the UAC prompt, so wait for a window that stays.
    with_window(started, || activate_new_window(TERMINAL, &seen, fg, 30, pump))
}

/// Only a terminal that was started gets a window to wait for (`appeared`):
/// after a no, the next one to come would be another launch's.
fn with_window(started: LaunchOutcome, appeared: impl FnOnce() -> bool) -> LaunchOutcome {
    match started {
        LaunchOutcome::Opened if appeared() => LaunchOutcome::Opened,
        LaunchOutcome::Opened => LaunchOutcome::Failed("Windows Terminal window did not appear".into()),
        LaunchOutcome::Declined => LaunchOutcome::Declined,
        LaunchOutcome::Failed(e) => LaunchOutcome::Failed(e),
    }
}

/// Zed on what the active Explorer window shows: its selected files and
/// folders, else the folder itself (the desktop's, on the desktop). With
/// nothing to open, Zed just comes up. Through the shell, like the terminal:
/// Zed may be set to run as administrator, which needs ShellExecute.
pub fn open_zed(fg: HWND, exe: &str, pump: &dyn Fn(u64)) -> LaunchOutcome {
    let targets = here(fg, true);
    // Elevated without a UAC prompt, when that's set up in Settings. The
    // helper can't hand us the foreground, so bring its window up ourselves;
    // a running Zed may open the paths in a window it already has.
    let seen = windows_of_class("Zed::Window", false);
    if crate::elevate::launch(&crate::elevate::Launch::Zed { exe: exe.to_string(), paths: targets.clone() }, pump) {
        activate_new_window("Zed::Window", &seen, fg, 10, pump);
        return LaunchOutcome::Opened;
    }
    // A trailing backslash would escape the closing quote.
    let args: Vec<String> = targets.iter().map(|t| format!("\"{}\"", if t.ends_with('\\') { format!("{t}.") } else { t.clone() })).collect();
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    match shell::start_program(exe, &args.join(" ")) {
        LaunchOutcome::Failed(e) => LaunchOutcome::Failed(format!("Zed: {e}")),
        other => other,
    }
}

/// Returns number of 7-Zip jobs started.
pub fn zip_or_extract(fg: HWND, seven_zip: &str) -> Result<usize, String> {
    let sel = explorer_selection(fg);
    if sel.is_empty() {
        return Err("Select an archive or folder first".into());
    }
    let mut started = 0;
    for path in &sel {
        let cmd = if is_dir(path) {
            format!("\"{seven_zip}\" a -tzip \"{path}.zip\" \"{path}\"")
        } else {
            let p = Path::new(path);
            let parent = p.parent().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
            let parent = parent.trim_end_matches('\\');
            let stem = p.file_stem().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
            format!("\"{seven_zip}\" x \"{path}\" -o\"{parent}\\{stem}\\\" -spe")
        };
        if spawn(&cmd) {
            started += 1;
        }
    }
    if started == 0 {
        return Err(format!("Could not start 7-Zip: {seven_zip}"));
    }
    Ok(started)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_windows_dont_steal_the_focus() {
        for f in [Front::Nothing, Front::Launched, Front::New, Front::Uac] {
            assert!(may_take_front(f, true), "{f:?}");
        }
        assert!(!may_take_front(Front::Other, true)); // the user went there
        assert!(may_take_front(Front::Other, false)); // Windows did
    }

    #[test]
    fn only_a_started_terminal_is_waited_for() {
        use LaunchOutcome::*;
        let never = || panic!("waited for a window");
        assert_eq!(with_window(Declined, never), Declined);
        assert_eq!(with_window(Failed("not found".into()), never), Failed("not found".into()));
        assert_eq!(with_window(Opened, || true), Opened);
        assert_eq!(with_window(Opened, || false), Failed("Windows Terminal window did not appear".into()));
    }

    #[test]
    fn launches_at_once_take_different_windows() {
        let w = |n: usize| n as HWND;
        let mut claimed = Vec::new();
        let before = [w(1)];
        assert_eq!(claim(&mut claimed, &before, &[w(1)]), None);
        assert_eq!(claim(&mut claimed, &before, &[w(2), w(1)]), Some(w(2)));
        assert_eq!(claim(&mut claimed, &before, &[w(2), w(1)]), None); // the other launch's
        assert_eq!(claim(&mut claimed, &before, &[w(3), w(2), w(1)]), Some(w(3)));
    }

    #[test]
    fn here_is_nowhere_without_explorer() {
        assert!(here(null_mut(), true).is_empty());
    }
}
