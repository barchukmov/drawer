//! Notices every copy and puts it in the history. On a thread of its own,
//! with its own window: a program can take its time to hand over what it
//! put on the clipboard, and the shortcuts mustn't wait for that.

use super::picture::{Copied, Picture};
use crate::clip;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// After a change, until the program is done writing: some do it in steps.
const SETTLE_MS: u32 = 150;
/// Not kept beyond these.
const MAX_TEXT: usize = 16 << 20;
const MAX_FORMATTED: usize = 4 << 20;

pub const CF_DIB: u32 = 8;
pub const CF_HDROP: u32 = 15;

/// Drawer quits: what's copied from then on is none of its business.
static STOPPED: AtomicBool = AtomicBool::new(false);
/// The window that hears of copies, once there's one.
static WATCH: AtomicIsize = AtomicIsize::new(0);

/// Who keeps the copies. All of it is called on this thread.
pub struct Keeper {
    /// Once, before any copy is noticed. False: it can't keep any.
    pub open: fn() -> bool,
    /// Whether copies are to be kept now. Asked before one is read.
    pub wants: fn() -> bool,
    /// A copy, as what Drawer put it there if it did, and else what the program
    /// that copied it calls itself.
    pub keep: fn(Copied, Option<clip::Record>, &dyn Fn() -> String),
}

static KEEPER: OnceLock<Keeper> = OnceLock::new();

thread_local! {
    /// A copy that isn't Drawer borrowing the clipboard, not read yet.
    static FRESH: Cell<bool> = const { Cell::new(false) };
    /// The exe it came from.
    static FROM: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Once.
pub fn start(keeper: Keeper) {
    let keeper = KEEPER.get_or_init(|| keeper);
    let spawned = std::thread::Builder::new().name("clipboard".into()).spawn(|| unsafe {
        if !(keeper.open)() {
            crate::log!("not watching the clipboard");
            return;
        }
        let class = crate::platform::wide("DrawerClipboardWatch");
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = GetModuleHandleW(std::ptr::null());
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), wc.hInstance, std::ptr::null());
        if hwnd.is_null() || AddClipboardFormatListener(hwnd) == 0 {
            crate::log!("can't watch the clipboard (error {})", GetLastError());
            return;
        }
        WATCH.store(hwnd as isize, Ordering::SeqCst);
        if stopped() {
            return; // too early for `stop` to reach the window
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
    });
    if let Err(e) = spawned {
        crate::log!("can't watch the clipboard: {e}");
    }
}

/// From any thread: no copy is kept after this, also if a program is just
/// handing one over. Doesn't wait for that.
pub fn stop() {
    STOPPED.store(true, Ordering::SeqCst);
    let watch = WATCH.load(Ordering::SeqCst) as HWND;
    if !watch.is_null() {
        unsafe { PostMessageW(watch, WM_CLOSE, 0, 0) };
    }
}

fn stopped() -> bool {
    STOPPED.load(Ordering::SeqCst)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE | WM_TIMER if stopped() => 0,
        WM_DESTROY => {
            RemoveClipboardFormatListener(hwnd);
            PostQuitMessage(0);
            0
        }
        WM_CLIPBOARDUPDATE => {
            if !clip::borrowed() && clip::seq() != clip::restored() {
                FRESH.set(true);
                FROM.set(source_exe());
            }
            SetTimer(hwnd, 1, SETTLE_MS, None);
            0
        }
        WM_TIMER => {
            if clip::borrowed() {
                return 0; // it's given back soon; look again then
            }
            KillTimer(hwnd, 1);
            let fresh = FRESH.replace(false);
            // Drawer put back what was there before: nothing new, unless it
            // was borrowed before we got to read that.
            if !fresh && clip::seq() == clip::restored() {
                return 0;
            }
            let from = if fresh { FROM.take() } else { source_exe() };
            if let Some(keeper) = KEEPER.get().filter(|k| (k.wants)()) {
                // Reading may take a while, and Drawer have quit meanwhile.
                if let Some((copied, ours)) = to_keep(hwnd).filter(|_| !stopped()) {
                    (keeper.keep)(copied, ours, &|| app_name(&from));
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// The program that copied: the clipboard's owner, or if it has none (some
/// programs hand it over to Windows) the one in front.
fn source_exe() -> String {
    unsafe {
        let mut h = GetClipboardOwner();
        if h.is_null() {
            h = GetForegroundWindow();
        }
        let mut pid = 0;
        if h.is_null() || GetWindowThreadProcessId(h, &mut pid) == 0 {
            return String::new();
        }
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(p);
        if ok == 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }
}

/// What a program calls itself: its exe's description ("Google Chrome"), or
/// the exe's name.
fn app_name(exe: &str) -> String {
    let stem = std::path::Path::new(exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    for (is, name) in [("explorer", "Explorer"), ("drawer", "Drawer")] {
        if stem.eq_ignore_ascii_case(is) {
            return name.into();
        }
    }
    description(exe).filter(|d| !d.is_empty() && d.chars().count() <= 40).unwrap_or(stem)
}

fn description(exe: &str) -> Option<String> {
    use crate::platform::wide;
    let path = wide(exe);
    unsafe {
        let n = GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut());
        if n == 0 {
            return None;
        }
        let mut data = vec![0u32; (n as usize).div_ceil(4)];
        if GetFileVersionInfoW(path.as_ptr(), 0, n, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let value = |what: &str| -> Option<(*const u16, usize)> {
            let (mut p, mut len) = (std::ptr::null_mut(), 0);
            let ok = VerQueryValueW(data.as_ptr().cast(), wide(what).as_ptr(), &mut p, &mut len);
            (ok != 0 && !p.is_null() && len > 0).then_some((p as *const u16, len as usize))
        };
        let (lang, bytes) = value("\\VarFileInfo\\Translation")?;
        if bytes < 4 {
            return None;
        }
        let (text, len) = value(&format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", *lang, *lang.add(1)))?;
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        Some(s.trim_end_matches('\0').trim().to_string())
    }
}

/// What's on the clipboard, for the history, and as what Drawer put it there if
/// it did. None if the History has it already. That's looked up
/// with the clipboard open, so it's about what is read, whatever was there when
/// its change was noticed.
pub(super) fn to_keep(hwnd: HWND) -> Option<(Copied, Option<clip::Record>)> {
    let open = clip::open_waiting(hwnd)?;
    let ours = clip::written();
    if matches!(ours, Some(clip::Record::Kept | clip::Record::Private)) {
        return None;
    }
    Some((contents(open)?, ours))
}

/// The clipboard's content, whoever put it there.
pub fn read(hwnd: HWND) -> Option<Copied> {
    contents(clip::open_waiting(hwnd)?)
}

/// In the form that says most: files, then text (a spreadsheet offers a
/// picture of its cells too), then an image. `open`: while it is.
fn contents<Open>(open: Open) -> Option<Copied> {
    if clip::is_private() {
        return None;
    }
    if let Some(files) = clip::data(CF_HDROP).map(|b| dropped_files(&b)).filter(|f| !f.is_empty()) {
        return Some(Copied::Files(files));
    }
    if let Some(text) = clip::data(clip::CF_UNICODETEXT).map(|b| clip::text_of(&b)).filter(|t| !t.trim().is_empty()) {
        if text.len() > MAX_TEXT {
            crate::log!("not kept: {} MB of text", text.len() >> 20);
            return None;
        }
        let formatted = |name: &str| clip::data(clip::register(name)).filter(|b| b.len() <= MAX_FORMATTED);
        return Some(Copied::Text { text, html: formatted("HTML Format"), rtf: formatted("Rich Text Format") });
    }
    let png = clip::data(clip::register("PNG"));
    let dib = if png.is_none() { clip::data(CF_DIB) } else { None };
    drop(open); // unpacking takes a while; others may want the clipboard
    if let Some(mut png) = png {
        let picture = Picture::from_png(&png)?;
        // The memory it came in may be longer than the image.
        if let Some(end) = png.windows(8).rposition(|w| w == b"IEND\xAE\x42\x60\x82") {
            png.truncate(end + 8);
        }
        return Some(Copied::Image { png, picture });
    }
    let picture = Picture::from_dib(&dib?)?;
    Some(Copied::Image { png: picture.to_png()?, picture })
}

/// CF_HDROP's paths: a DROPFILES header, then each path, zero-terminated,
/// and a zero after the last.
fn dropped_files(b: &[u8]) -> Vec<String> {
    let n = |at: usize| b.get(at..at + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    let (Some(start), Some(wide)) = (n(0), n(16)) else { return Vec::new() };
    let Some(list) = b.get(start as usize..).filter(|_| wide != 0) else { return Vec::new() };
    let w: Vec<u16> = list.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    w.split(|&c| c == 0).take_while(|p| !p.is_empty()).map(String::from_utf16_lossy).collect()
}

/// The same, to put files on the clipboard.
pub fn drop_files(files: &[String]) -> Vec<u8> {
    let mut b: Vec<u8> = [20u32, 0, 0, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
    for f in files {
        b.extend(f.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    }
    b.extend([0, 0]);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_and_back() {
        let files = vec!["C:\\a b\\ג.mov".to_string(), "D:\\x".into()];
        assert_eq!(dropped_files(&drop_files(&files)), files);
        assert!(dropped_files(&[1, 2, 3]).is_empty());
        assert!(dropped_files(&[0xFF; 20]).is_empty());
    }

    /// Nothing reads the clipboard once Drawer begins to quit, whatever is still
    /// to finish. No other test sends these messages.
    #[test]
    fn a_copy_made_as_drawer_quits_is_not_noticed() {
        use crate::platform::fake::{self, OTHER, TRAY};
        let hear = || {
            fake::copies(OTHER, "mine");
            unsafe { wndproc(TRAY, WM_CLIPBOARDUPDATE, 0, 0) };
            FRESH.get()
        };
        assert!(hear());
        stop(); // before it's read
        fake::at(fake::next_open(1), || panic!("it was read"));
        unsafe { wndproc(TRAY, WM_TIMER, 1, 0) };
        FRESH.set(false);
        assert!(!hear());
        STOPPED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn programs_by_their_description() {
        let windows = std::env::var("WINDIR").unwrap();
        assert_eq!(app_name(&format!("{windows}\\explorer.exe")), "Explorer");
        assert!(description(&format!("{windows}\\System32\\cmd.exe")).is_some_and(|d| !d.is_empty()));
        assert_eq!(app_name("C:\\nowhere\\Some Tool.exe"), "Some Tool");
        assert_eq!(app_name(""), "");
    }
}
