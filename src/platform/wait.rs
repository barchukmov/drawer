//! Waiting on a thread that has windows, without holding up its messages.

use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Runs `f` on a worker thread and waits for it while servicing messages,
/// so clipboard requests, the tray and the settings window stay responsive.
pub fn background<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    receive(rx).expect("worker thread died")
}

/// Wait for either a one-off job or a reply from the store while servicing the tray.
pub fn receive<T>(rx: Receiver<T>) -> Option<T> {
    let mut out = None;
    pump_until(u64::MAX / 4, || match rx.try_recv() {
        Ok(v) => {
            out = Some(v);
            true
        }
        Err(TryRecvError::Empty) => false,
        Err(_) => true,
    });
    out
}

/// Waits while still servicing messages (WM_RENDERFORMAT arrives as a sent
/// message from the target app and must be answered during waits).
pub fn pump_until(ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    // Quitting is for the main loop, after the job that waits here: put back
    // at the end, or drawer would stay on without a window.
    let mut quit = false;
    let over = loop {
        if done() {
            break true;
        }
        let now = Instant::now();
        if now >= end {
            break false;
        }
        let left = (end - now).as_millis().min(10) as u32;
        unsafe {
            MsgWaitForMultipleObjects(0, std::ptr::null(), 0, left, QS_ALLINPUT);
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                quit |= msg.message == WM_QUIT;
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    };
    if quit {
        unsafe { PostQuitMessage(0) };
    }
    over
}

pub fn pump_for(ms: u64) {
    pump_until(ms, || false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_keeps_the_quit_message() {
        unsafe { PostQuitMessage(0) };
        assert!(!pump_until(30, || false));
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        assert!(unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0);
        assert_eq!(msg.message, WM_QUIT);
    }
}
