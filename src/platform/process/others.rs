//! Other processes of Drawer, also ones still ending.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

/// What only one process of the signed-in user has at a time, until it's dropped
/// or the process has ended. For the thread that took it.
pub struct Only(OwnedHandle);

impl Drop for Only {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.0.as_raw_handle()) };
    }
}

/// Takes it; None if another still has it after `patience`.
pub fn only(name: &str, patience: Duration) -> Option<Only> {
    let name = crate::platform::wide(&format!("Local\\{name}"));
    let end = Instant::now() + patience;
    loop {
        // There's none to be had while a process run as administrator has it,
        // and we aren't.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if !mutex.is_null() {
            let mutex = unsafe { OwnedHandle::from_raw_handle(mutex) };
            // Abandoned: who had it ended without a word.
            if matches!(unsafe { WaitForSingleObject(mutex.as_raw_handle(), 0) }, WAIT_OBJECT_0 | WAIT_ABANDONED) {
                return Some(Only(mutex));
            }
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_has_it_until_it_lets_go_or_ends() {
        let name = format!("DrawerTest{}", std::process::id());
        let has = |patience| only(&name, patience);
        let first = has(Duration::ZERO).unwrap();
        let another = || std::thread::scope(|s| s.spawn(|| has(Duration::from_millis(60)).is_some()).join().unwrap());
        assert!(!another());
        drop(first);
        assert!(another());
        // One that ends with it, as a process that's killed does.
        std::thread::scope(|s| s.spawn(|| std::mem::forget(has(Duration::ZERO).unwrap())).join().unwrap());
        assert!(has(Duration::from_secs(10)).is_some());
    }
}
