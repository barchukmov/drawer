//! Clipboard round-trip: save everything, borrow the clipboard, put it all back.
//!
//! Our temporary text is marked so Win+V history, cloud clipboard and
//! clipboard managers skip it. It is offered with delayed rendering only to
//! learn *who* reads it and when: the target app reading it means it has
//! noticed the new clipboard and will not paste from a stale cache. Every
//! reader gets the data (declining makes CopyQ retry ~100x in a tight loop,
//! holding the clipboard open so the target's paste fails).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

pub const CF_UNICODETEXT: u32 = 13;
const CF_LOCALE: u32 = 16;

static PENDING: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// The app we paste into; set before offering text.
pub static TARGET_PID: AtomicU32 = AtomicU32::new(0);
/// Set once the target (or a windowless reader, which is how WinRT/OLE
/// clipboard listeners read) has fetched our text.
pub static TARGET_READ: AtomicBool = AtomicBool::new(false);
/// Set once anyone has fetched our text. After that it sits on the clipboard
/// as plain data and further reads go unnoticed.
pub static RENDERED: AtomicBool = AtomicBool::new(false);
/// From `snapshot` until the clipboard is given back: what's on it meanwhile is
/// nobody's copy, and the history leaves it alone.
static BORROWED: AtomicBool = AtomicBool::new(false);
/// The sequence number after we last put something back.
static RESTORED: AtomicU32 = AtomicU32::new(0);

pub fn borrowed() -> bool {
    BORROWED.load(Ordering::SeqCst)
}

pub fn restored() -> u32 {
    RESTORED.load(Ordering::SeqCst)
}

/// Also when a job ends, however it ended.
pub fn give_back() {
    BORROWED.store(false, Ordering::SeqCst);
}

pub struct Saved(Vec<(u32, Vec<u8>)>);

impl Saved {
    /// A clipboard holding just `text`, for restoring something known.
    pub fn text(text: &str) -> Saved {
        Saved(vec![(CF_UNICODETEXT, text.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect())])
    }
}

/// GDI-handle formats (not HGLOBAL) and OLE plumbing that cannot be revived
/// from raw bytes. Images survive through CF_DIB / CF_DIBV5.
fn skip_format(fmt: u32, name: &str) -> bool {
    matches!(fmt, 2 | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E | 0x300..=0x3FF)
        || name == "DataObject"
        || name == "Ole Private Data"
}

pub fn format_name(fmt: u32) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClipboardFormatNameW(fmt, buf.as_mut_ptr(), buf.len() as i32) };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        format!("#{fmt}")
    }
}

struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

fn open(hwnd: HWND) -> Option<Open> {
    for _ in 0..100 {
        if unsafe { OpenClipboard(hwnd) } != 0 {
            return Some(Open);
        }
        crate::pump_for(10);
    }
    crate::log!("OpenClipboard failed (held by {:?})", unsafe { GetOpenClipboardWindow() });
    None
}

/// Like `open`, for the history's thread: sleeps between tries, as pumping
/// there would handle the next copy inside this one.
pub fn open_waiting(hwnd: HWND) -> Option<impl Drop> {
    for _ in 0..40 {
        if unsafe { OpenClipboard(hwnd) } != 0 {
            return Some(Open);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    crate::log!("a copy wasn't kept: the clipboard stayed open");
    None
}

/// A format's bytes, if it's there, with the clipboard open.
pub fn data(fmt: u32) -> Option<Vec<u8>> {
    unsafe {
        if IsClipboardFormatAvailable(fmt) == 0 {
            return None;
        }
        global_bytes(GetClipboardData(fmt))
    }
}

/// CF_UNICODETEXT's bytes as text, up to its zero.
pub fn text_of(b: &[u8]) -> String {
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

unsafe fn global_bytes(h: HANDLE) -> Option<Vec<u8>> {
    if h.is_null() {
        return None;
    }
    let size = GlobalSize(h);
    let p = GlobalLock(h) as *const u8;
    if p.is_null() {
        return None;
    }
    let v = std::slice::from_raw_parts(p, size).to_vec();
    GlobalUnlock(h);
    Some(v)
}

unsafe fn global_from(bytes: &[u8]) -> HANDLE {
    let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
    if h.is_null() {
        return h;
    }
    let p = GlobalLock(h) as *mut u8;
    if p.is_null() {
        GlobalFree(h);
        return std::ptr::null_mut();
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    GlobalUnlock(h);
    h
}

fn snapshot() -> Option<Saved> {
    BORROWED.store(true, Ordering::SeqCst);
    let mut v = Vec::new();
    let mut fmt = 0;
    loop {
        fmt = unsafe { EnumClipboardFormats(fmt) };
        if fmt == 0 {
            break;
        }
        let name = format_name(fmt);
        if skip_format(fmt, &name) {
            continue;
        }
        if let Some(b) = unsafe { global_bytes(GetClipboardData(fmt)) } {
            v.push((fmt, b));
        }
    }
    if v.is_empty() && unsafe { CountClipboardFormats() } > 0 {
        give_back();
        return None;
    }
    Some(Saved(v))
}

pub fn begin_calibration(hwnd: HWND, target: HWND, sentinel: &str) -> Result<Saved, String> {
    let (saved, before) = begin_copy(hwnd, target)?;
    finish(hwnd, Saved::text(sentinel), Some(before))?;
    Ok(saved)
}

pub fn finish_calibration(hwnd: HWND, saved: Saved, sentinel: &str) -> bool {
    replace(hwnd, &saved.0, || still_ours(hwnd) && data(CF_UNICODETEXT).is_some_and(|b| text_of(&b) == sentinel))
}

/// Puts these formats on the clipboard, not as a new copy for the history.
pub fn put(hwnd: HWND, formats: &[(u32, Vec<u8>)]) -> bool {
    replace(hwnd, formats, || true)
}

/// The same as a copy of the user's own, which the history keeps.
pub fn copy(hwnd: HWND, formats: &[(u32, Vec<u8>)]) -> bool {
    give_back();
    write(hwnd, formats, false, || true)
}

fn replace(hwnd: HWND, formats: &[(u32, Vec<u8>)], current: impl FnOnce() -> bool) -> bool {
    write(hwnd, formats, true, current)
}

// Check the clipboard while it is open. Another application can change it
// during the retry loop in open(). `private`: not a copy for the history.
fn write(hwnd: HWND, formats: &[(u32, Vec<u8>)], private: bool, current: impl FnOnce() -> bool) -> bool {
    let mut ok = true;
    {
        let Some(_o) = open(hwnd) else { return false };
        if !current() || unsafe { EmptyClipboard() } == 0 {
            return false;
        }
        for (fmt, b) in formats {
            unsafe {
                let data = global_from(b);
                if data.is_null() {
                    ok = false;
                } else if SetClipboardData(*fmt, data).is_null() {
                    GlobalFree(data);
                    ok = false;
                }
            }
        }
        // Noted before anyone hears of the change, which is on closing.
        if private {
            RESTORED.store(seq(), Ordering::SeqCst);
        }
    }
    // Closing counts too if a format was made from another (CF_TEXT).
    if private && unsafe { GetClipboardOwner() } == hwnd {
        RESTORED.store(seq(), Ordering::SeqCst);
    }
    ok
}

// Caller holds the clipboard lock. Reading delayed data may change focus.
fn borrow_open(target: HWND) -> Result<Saved, String> {
    let saved = snapshot().ok_or("Could not save the clipboard")?;
    if !crate::in_front(target) || unsafe { EmptyClipboard() } == 0 {
        give_back();
        return Err("The target or clipboard is unavailable".into());
    }
    Ok(saved)
}

/// Save and clear under a single clipboard lock for one Ctrl+C.
pub fn begin_copy(hwnd: HWND, target: HWND) -> Result<(Saved, u32), String> {
    let _o = open(hwnd).ok_or("Could not open the clipboard")?;
    let saved = borrow_open(target)?;
    Ok((saved, seq()))
}

/// Accept delayed rendering of our own paste, but never restore over a new owner.
pub fn finish(hwnd: HWND, saved: Saved, copied: Option<u32>) -> Result<(), String> {
    let ok = replace(hwnd, &saved.0, || copied.map_or_else(|| still_ours(hwnd), |expected| seq() == expected));
    give_back();
    forget();
    if ok { Ok(()) } else { Err("Clipboard changed or could not be restored".into()) }
}

fn owner_pid() -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetClipboardOwner(), &mut pid) };
    pid
}

pub fn seq() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub fn has_text() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 }
}

/// Read only the text and the editor metadata that distinguishes a whole-line copy.
pub fn selection(hwnd: HWND, pid: u32, expected: u32) -> Result<(String, bool, u32), String> {
    let _o = open(hwnd).ok_or("Could not read the clipboard")?;
    let owner = owner_pid();
    if seq() != expected || (owner != 0 && owner != pid) {
        return Err("Clipboard changed while copying the selection".into());
    }
    let bytes = data(CF_UNICODETEXT).ok_or("Could not read the selected text")?;
    let mut whole_line = false;
    let mut fmt = 0;
    loop {
        fmt = unsafe { EnumClipboardFormats(fmt) };
        if fmt == 0 {
            break;
        }
        if fmt >= 0xC000 && format_name(fmt).to_ascii_lowercase().contains("metadata") {
            if let Some(bytes) = data(fmt) {
                whole_line = String::from_utf8_lossy(&bytes).replace(' ', "").contains("\"is_entire_line\":true");
                if whole_line {
                    break;
                }
            }
        }
    }
    Ok((text_of(&bytes), whole_line, seq()))
}

pub fn register(name: &str) -> u32 {
    let w: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe { RegisterClipboardFormatW(w.as_ptr()) }
}

/// Keep our temporary text out of Win+V history, cloud clipboard and
/// clipboard managers (Ditto etc. honour the first marker).
unsafe fn mark_private() {
    let zero = 0u32.to_le_bytes();
    SetClipboardData(register("ExcludeClipboardContentFromMonitorProcessing"), global_from(&zero));
    SetClipboardData(register("CanIncludeInClipboardHistory"), global_from(&zero));
    SetClipboardData(register("CanUploadToCloudClipboard"), global_from(&zero));
    // Older convention honoured by CopyQ, Ditto, ClipX and most clipboard managers.
    SetClipboardData(register("Clipboard Viewer Ignore"), global_from(&zero));
}

/// `lcid` goes into CF_LOCALE so apps that ask for ANSI CF_TEXT get it
/// converted with the right code page (otherwise Hebrew becomes "????").
pub fn offer_text(hwnd: HWND, target: HWND, text: &str, lcid: u32) -> Result<Saved, String> {
    let _o = open(hwnd).ok_or("Could not open the clipboard")?;
    let saved = borrow_open(target)?;
    *PENDING.lock().unwrap() = Some(text.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect());
    TARGET_READ.store(false, Ordering::SeqCst);
    RENDERED.store(false, Ordering::SeqCst);
    unsafe {
        mark_private();
        SetClipboardData(CF_LOCALE, global_from(&lcid.to_le_bytes()));
        SetClipboardData(CF_UNICODETEXT, std::ptr::null_mut()); // delayed rendering
    }
    Ok(saved)
}

/// WM_RENDERFORMAT: the clipboard is already open by the requester.
pub fn render(fmt: u32) {
    if fmt != CF_UNICODETEXT {
        return;
    }
    let Some(bytes) = PENDING.lock().unwrap().clone() else { return };
    unsafe {
        let handle = global_from(&bytes);
        if handle.is_null() {
            return;
        }
        if SetClipboardData(CF_UNICODETEXT, handle).is_null() {
            GlobalFree(handle);
            return;
        }
    }
    RENDERED.store(true, Ordering::SeqCst);
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetOpenClipboardWindow(), &mut pid) };
    if pid == 0 || pid == TARGET_PID.load(Ordering::SeqCst) {
        TARGET_READ.store(true, Ordering::SeqCst);
    }
    crate::log!("clipboard text rendered for {}", crate::process_name(pid));
}

/// WM_RENDERALLFORMATS: exiting while still owning delayed data.
pub fn render_all(hwnd: HWND) {
    if unsafe { OpenClipboard(hwnd) } == 0 {
        return;
    }
    if unsafe { GetClipboardOwner() } == hwnd {
        render(CF_UNICODETEXT);
    }
    unsafe { CloseClipboard() };
}

pub fn still_ours(hwnd: HWND) -> bool {
    unsafe { GetClipboardOwner() == hwnd && IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 }
}

pub fn forget() {
    *PENDING.lock().unwrap() = None;
}

/// Puts plain text on the clipboard for good (unlike `offer_text`, which
/// borrows the clipboard for one paste). Visible to clipboard history.
pub fn set_text(hwnd: HWND, text: &str) -> bool {
    let bytes: Vec<u8> = text.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect();
    copy(hwnd, &[(CF_UNICODETEXT, bytes)])
}
