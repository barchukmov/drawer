//! Other programs' windows: which is in front, and whose it is.

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM};
use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::WindowsAndMessaging::{BringWindowToTop, EnumWindows, GetClassNameW, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow, SW_RESTORE};

#[cfg(test)]
use super::fake::{children, front, pid_of as pid};

#[cfg(not(test))]
fn front() -> HWND {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }
}

#[cfg(not(test))]
fn pid(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(window, &mut pid) };
    pid
}

#[cfg(not(test))]
fn children(window: HWND) -> Vec<HWND> {
    unsafe extern "system" fn add(child: HWND, out: LPARAM) -> i32 {
        (*(out as *mut Vec<HWND>)).push(child);
        1
    }
    let mut out = Vec::new();
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::EnumChildWindows(window, Some(add), &mut out as *mut Vec<HWND> as LPARAM) };
    out
}

pub fn in_front(target: HWND) -> bool {
    !target.is_null() && front() == target
}

/// 0 without a window.
pub fn pid_of(window: HWND) -> u32 {
    if window.is_null() { 0 } else { pid(window) }
}

/// The processes with a window in this one, its own first: a program that shows
/// a web page (WebView2) has it in another process, which is the one that
/// copies and pastes. Empty without a window.
pub fn pids_in(window: HWND) -> Vec<u32> {
    if window.is_null() {
        return Vec::new();
    }
    let mut pids = vec![pid(window)];
    for child in children(window) {
        let pid = pid(child);
        if pid != 0 && !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    pids
}

/// The exe name of the program a window belongs to; empty without one.
pub fn program_of(window: HWND) -> String {
    match pid_of(window) {
        0 => String::new(),
        pid => process_name(pid),
    }
}

pub fn process_name(pid: u32) -> String {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return format!("pid {pid}");
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 {
            return format!("pid {pid}");
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit('\\').next().unwrap_or(&full).to_string()
    }
}

/// What Windows calls when another window comes in front.
pub type ForegroundChanged = unsafe extern "system" fn(hook: HANDLE, event: u32, window: HWND, object: i32, child: i32, thread: u32, time: u32);

// windows-sys gates this behind its accessibility feature, and turning a
// feature on rebuilds GPUI.
#[link(name = "user32", kind = "raw-dylib")]
extern "system" {
    fn SetWinEventHook(min: u32, max: u32, module: HMODULE, f: ForegroundChanged, process: u32, thread: u32, flags: u32) -> HANDLE;
}

/// Has `f` called whenever another window comes in front: out of context, so on
/// this thread, as it pumps its messages. Ends with the process. False if
/// Windows wouldn't.
pub fn on_foreground_change(f: ForegroundChanged) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::EVENT_SYSTEM_FOREGROUND;
    !unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, std::ptr::null_mut(), f, 0, 0, 0) }.is_null()
}

pub fn class_name(hwnd: HWND) -> String {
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

/// The windows of this class, the highest first.
pub fn windows_of_class(class: &str, visible_only: bool) -> Vec<HWND> {
    let mut ctx = EnumCtx { class: class.to_string(), visible_only, out: Vec::new() };
    unsafe { EnumWindows(Some(enum_cb), &mut ctx as *mut EnumCtx as LPARAM) };
    ctx.out
}

/// Brings it to the front, if Windows lets us.
pub fn activate(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
    }
}
