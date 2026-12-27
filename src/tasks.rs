//! Work that takes minutes, in the tray but out of the way: each task has its
//! own thread, and shortcuts and other jobs go on meanwhile. What it says goes
//! through [`NEWS`] to the UI thread, which has the toast.

use crate::ui::{self, Kind, Place};
use crate::{cleanup, log, settings, toast, WM_TASK};
use std::os::windows::io::AsRawHandle as _;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, TerminateJobObject};
use windows_sys::Win32::System::Threading::TerminateProcess;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// What a task ends with: a message, and where its button leads.
pub struct Finished {
    pub text: String,
    pub place: Option<Place>,
}

enum News {
    Step(String),
    End(Result<Finished, String>),
}

/// The way to stop a task: its programs are in a job object, which goes with
/// Drawer, too.
struct Stop {
    asked: AtomicBool,
    job: isize,
}

impl Drop for Stop {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.job as _) };
    }
}

/// The tasks that run: their number, what each does (its key), and its stop.
static RUNNING: Mutex<Vec<(u64, String, Arc<Stop>)>> = Mutex::new(Vec::new());
static NEWS: Mutex<Vec<(u64, News)>> = Mutex::new(Vec::new());

/// A task's way to say how far it is.
pub struct Task {
    id: u64,
    tray: isize,
    stop: Arc<Stop>,
}

impl Task {
    /// A line break ends the title, as in `ui::notify`.
    pub fn say(&self, text: String) {
        self.post(News::Step(text));
    }

    #[cfg(test)]
    pub fn alone() -> Task {
        Task { id: u64::MAX - 1, tray: 0, stop: Arc::new(Stop { asked: AtomicBool::new(false), job: crate::platform::new_job() as isize }) }
    }

    /// Takes a program the task started: Cancel ends it.
    pub fn own(&self, child: &Child) {
        unsafe {
            AssignProcessToJobObject(self.stop.job as _, child.as_raw_handle() as _);
            if self.canceled() {
                TerminateJobObject(self.stop.job as _, 1); // asked just before
                // Just terminated, the job may have refused it.
                TerminateProcess(child.as_raw_handle() as _, 1);
            }
        }
    }

    pub fn canceled(&self) -> bool {
        self.stop.asked.load(Ordering::SeqCst)
    }

    fn post(&self, news: News) {
        NEWS.lock().unwrap_or_else(|p| p.into_inner()).push((self.id, news));
        unsafe { PostMessageW(self.tray as HWND, WM_TASK, 0, 0) };
    }
}

/// Something is running: Drawer shouldn't restart by itself.
pub fn busy() -> bool {
    !RUNNING.lock().unwrap_or_else(|p| p.into_inner()).is_empty()
}

/// The Cancel button. The task ends by itself, soon after.
pub fn cancel(id: u64) {
    if let Some((_, _, stop)) = RUNNING.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|r| r.0 == id) {
        stop.asked.store(true, Ordering::SeqCst);
        unsafe { TerminateJobObject(stop.job as _, 1) };
    }
}

/// Runs `f`, unless a task with the same `key` runs already. On the UI thread.
pub fn start(tray: HWND, key: String, title: &'static str, f: impl FnOnce(&Task) -> Result<Finished, String> + Send + 'static) {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stop = Arc::new(Stop { asked: AtomicBool::new(false), job: crate::platform::new_job() as isize });
    let id = LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    {
        let mut running = RUNNING.lock().unwrap_or_else(|p| p.into_inner());
        if running.iter().any(|r| r.1 == key) {
            return ui::notify("Already on it", Kind::Hint);
        }
        running.push((id, key, stop.clone()));
    }
    toast::task(id, &format!("{title}\nStarting"), true);
    let task = Task { id, tray: tray as isize, stop };
    let spawned = std::thread::Builder::new().name("task".into()).spawn(move || {
        let t = Instant::now();
        let end = f(&task);
        match &end {
            Ok(_) => log!("{title}: done in {} s", t.elapsed().as_secs()),
            Err(e) => log!("{title}: failed after {} s: {}", t.elapsed().as_secs(), cleanup::redact(e, &settings::get())),
        }
        task.post(News::End(end));
    });
    if let Err(e) = spawned {
        ended(id);
        ui::notify(&format!("Could not start: {e}"), Kind::Error);
    }
}

/// Whether it was canceled.
fn ended(id: u64) -> bool {
    let mut running = RUNNING.lock().unwrap_or_else(|p| p.into_inner());
    let at = running.iter().position(|r| r.0 == id);
    at.is_some_and(|i| running.remove(i).2.asked.load(Ordering::SeqCst))
}

/// On WM_TASK. A step only shows while the toast is still the task's: clicked
/// away, or another message since, it stays away until the task ends.
pub fn show_news() {
    let news = std::mem::take(&mut *NEWS.lock().unwrap_or_else(|p| p.into_inner()));
    for (id, news) in news {
        match news {
            News::Step(text) => toast::task(id, &text, false),
            News::End(end) => {
                let canceled = ended(id);
                match end {
                    Err(_) if canceled => ui::notify("Canceled", Kind::Hint),
                    Ok(f) => toast::done(&f.text, f.place),
                    Err(e) => ui::notify(&cleanup::redact(&e, &settings::get()), Kind::Error),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt as _;

    #[test]
    fn cancel_ends_its_programs() {
        let ping = || std::process::Command::new("ping").args(["-n", "30", "127.0.0.1"]).creation_flags(0x0800_0000).stdout(std::process::Stdio::null()).spawn().unwrap();
        let stop = Arc::new(Stop { asked: AtomicBool::new(false), job: crate::platform::new_job() as isize });
        let task = Task { id: u64::MAX, tray: 0, stop: stop.clone() };
        RUNNING.lock().unwrap().push((task.id, "test".into(), stop));
        let t = Instant::now();
        let mut child = ping();
        task.own(&child);
        assert!(child.try_wait().unwrap().is_none() && !task.canceled());
        cancel(task.id);
        child.wait().unwrap();
        // One started just after ends, too.
        let mut late = ping();
        task.own(&late);
        late.wait().unwrap();
        assert!(t.elapsed().as_secs() < 10 && task.canceled());
        assert!(ended(task.id) && !ended(task.id));
    }
}
