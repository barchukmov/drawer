//! Work that takes minutes, in the tray but out of the way: each task has its
//! own thread, and shortcuts and other jobs go on meanwhile. What it says goes
//! through [`NEWS`] to the UI thread, which has the toast. The toast may go to
//! something else meanwhile: the task is a record in [`RUNNING`], and the tray's
//! menu lists them all, each with its Cancel.

use crate::ui::{self, Kind};
use crate::base::messages::WM_TASK;
use crate::base::notices::{Button, Problem, TaskId};
use crate::base::redact;
use crate::{log, toast};
use std::os::windows::io::AsRawHandle as _;
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, TerminateJobObject};
use windows_sys::Win32::System::Threading::TerminateProcess;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// What a task ends with: a message, and where its button leads.
pub struct Finished {
    pub text: String,
    pub button: Option<Button>,
}

enum News {
    Step(String),
    End(Result<Finished, Problem>),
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

/// The tray and toast only need the ID and the last display line(s). A snapshot
/// stays valid when the worker reports again, or finishes while a menu is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    id: TaskId,
    text: Arc<str>,
}

impl Snapshot {
    pub(crate) fn new(id: TaskId, text: &str) -> Self {
        Self { id, text: redact::text(text).into() }
    }

    pub fn id(&self) -> TaskId {
        self.id
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

struct Record {
    key: String,
    latest: Snapshot,
    stop: Arc<Stop>,
}

impl Record {
    fn canceled(&self) -> bool {
        self.stop.asked.load(Ordering::SeqCst)
    }
}

/// Locked only to look something up: never while anything is shown.
static RUNNING: Mutex<Vec<Record>> = Mutex::new(Vec::new());
static NEWS: Mutex<Vec<(TaskId, News)>> = Mutex::new(Vec::new());

/// A task's way to say how far it is.
pub struct Task {
    id: TaskId,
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
        Task { id: TaskId(u64::MAX - 1), tray: 0, stop: Arc::new(Stop { asked: AtomicBool::new(false), job: crate::platform::new_job() as isize }) }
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
    !records().is_empty()
}

fn records() -> MutexGuard<'static, Vec<Record>> {
    RUNNING.lock().unwrap_or_else(|p| p.into_inner())
}

/// What can be canceled: each task's number, and the last it said.
pub fn running() -> Vec<Snapshot> {
    records().iter().filter(|r| !r.canceled()).map(|r| r.latest.clone()).collect()
}

/// The Cancel button, and the tray menu's. The task ends by itself, soon
/// after. Nothing if it ended already.
pub fn cancel(id: TaskId) {
    let stop = {
        let running = records();
        let Some(r) = running.iter().find(|r| r.latest.id == id && !r.canceled()) else { return };
        r.stop.asked.store(true, Ordering::SeqCst);
        r.stop.clone()
    };
    unsafe {
        TerminateJobObject(stop.job as _, 1);
    }
}

/// Records a new task. If one with its `key` runs already, that one's number,
/// and the last it said. One that's being canceled doesn't count: it's
/// started again.
fn enter(key: String, text: &str) -> Result<(Snapshot, Arc<Stop>), Snapshot> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let mut running = records();
    if let Some(r) = running.iter().find(|r| r.key == key && !r.canceled()) {
        return Err(r.latest.clone());
    }
    let latest = Snapshot::new(TaskId(LAST.fetch_add(1, Ordering::Relaxed) + 1), text);
    let stop = Arc::new(Stop { asked: AtomicBool::new(false), job: crate::platform::new_job() as isize });
    running.push(Record { key, latest: latest.clone(), stop: stop.clone() });
    Ok((latest, stop))
}

/// Runs `f`, unless a task with the same `key` runs already: then its toast
/// comes back, with its Cancel. On the UI thread. The log only gets the `kind`:
/// a `title` may be anyone's.
pub fn start(tray: HWND, key: String, kind: &'static str, title: impl Into<String>, f: impl FnOnce(&Task) -> Result<Finished, Problem> + Send + 'static) {
    let text = format!("{}\nStarting", title.into());
    let (latest, stop) = match enter(key, &text) {
        Ok((latest, stop)) => (latest, Some(stop)),
        Err(latest) => (latest, None),
    };
    let id = latest.id;
    toast::task(&latest, true);
    let Some(stop) = stop else { return };
    let task = Task { id, tray: tray as isize, stop };
    let spawned = std::thread::Builder::new().name("task".into()).spawn(move || {
        let end = work(&task, kind, f);
        task.post(News::End(end));
    });
    if let Err(e) = spawned {
        ended(id);
        ui::notify(&format!("Could not start: {e}"), Kind::Error);
    }
}

/// Does it, and logs how it went.
pub(crate) fn work(task: &Task, kind: &'static str, f: impl FnOnce(&Task) -> Result<Finished, Problem>) -> Result<Finished, Problem> {
    let t = Instant::now();
    let end = f(task);
    log!("{}", logged(kind, &end, t.elapsed().as_secs()));
    end
}

/// A task's end, for the log. Not what it made or why it failed: both can name
/// the user's files, and only the toast says them.
fn logged(kind: &'static str, end: &Result<Finished, Problem>, secs: u64) -> String {
    match end {
        Ok(_) => format!("{kind}: done in {secs} s"),
        Err(_) => format!("{kind}: failed after {secs} s"),
    }
}

fn ended(id: TaskId) -> Option<Record> {
    let mut running = records();
    let at = running.iter().position(|r| r.latest.id == id)?;
    Some(running.remove(at))
}

/// What a task's news comes to, once its record is brought up to date.
enum Shown {
    Step(Snapshot),
    Canceled,
    End(Result<Finished, Problem>),
}

/// None for what isn't worth saying: how far a canceled task still got.
fn take_in(id: TaskId, news: News) -> Option<Shown> {
    match news {
        News::Step(text) => {
            let mut running = records();
            let r = running.iter_mut().find(|r| r.latest.id == id && !r.canceled())?;
            r.latest = Snapshot::new(id, &text);
            Some(Shown::Step(r.latest.clone()))
        }
        // Canceled as it finished, it's still what was asked for.
        News::End(end) => match ended(id) {
            Some(r) if r.canceled() => {
                let again = records().iter().any(|other| other.key == r.key);
                (!again).then_some(Shown::Canceled) // else the toast is the new one's
            }
            _ => Some(Shown::End(end)),
        },
    }
}

/// On WM_TASK. A step only shows while the toast is still the task's: clicked
/// away, or another message since, it stays away until the task ends.
pub fn show_news() {
    let news = std::mem::take(&mut *NEWS.lock().unwrap_or_else(|p| p.into_inner()));
    for (id, news) in news {
        match take_in(id, news) {
            None => {}
            Some(Shown::Step(text)) => toast::task(&text, false),
            Some(Shown::Canceled) => ui::notify("Canceled", Kind::Hint),
            Some(Shown::End(Ok(f))) => toast::done(&f.text, f.button),
            Some(Shown::End(Err(e))) => ui::notify(e, Kind::Error),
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
        let (snapshot, stop) = enter("programs".into(), "").ok().unwrap();
        let task = Task { id: snapshot.id, tray: 0, stop };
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
        assert!(ended(task.id).is_some_and(|r| r.canceled()) && ended(task.id).is_none());
    }

    fn step(text: &str) -> News {
        News::Step(text.into())
    }

    fn finished() -> News {
        News::End(Ok(Finished { text: "Done".into(), button: None }))
    }

    /// Of the test's own: others run at the same time.
    fn listed(ids: &[TaskId]) -> Vec<(TaskId, String)> {
        running().into_iter().filter(|r| ids.contains(&r.id)).map(|r| (r.id, r.text.to_string())).collect()
    }

    #[test]
    fn the_log_names_no_file() {
        let why = "Could not separate Tax 2025.pdf\nUnfinished files are left in C:\\Users\\me\\Tax 2025 pages";
        assert_eq!(logged("Separating", &Err(why.into()), 3), "Separating: failed after 3 s");
        let made = Finished { text: "PDF separated\nTax 2025 1.pdf".into(), button: None };
        assert_eq!(logged("Separating", &Ok(made), 4), "Separating: done in 4 s");
    }

    /// Reads the code: no line logged by a task, or by what starts one, is
    /// given its title, its text or its key.
    #[test]
    fn nothing_logged_of_a_task_names_it() {
        let mut lines = 0;
        for source in [include_str!("tasks.rs"), include_str!("patterns.rs"), include_str!("converting.rs")] {
            for line in source.split(concat!("log", "!(")).skip(1).map(|l| &l[..l.find(");").unwrap()]) {
                lines += 1;
                for private in ["title", "text", "key", "meta", "name", "Problem"] {
                    assert!(!line.contains(private), "{private} is logged: {line}");
                }
            }
        }
        assert_eq!(lines, 3);
    }

    #[test]
    fn each_running_task_has_its_own_cancel() {
        let start = |key: &str| enter(key.into(), "Starting").ok().unwrap().0.id;
        let (a, b) = (start("list a"), start("list b"));
        assert!(busy() && matches!(take_in(b, step("50%")), Some(Shown::Step(t)) if t.text() == "50%"));
        assert_eq!(listed(&[a, b]), [(a, "Starting".into()), (b, "50%".into())]);
        cancel(b);
        assert_eq!(listed(&[a, b]), [(a, "Starting".into())]);
        // Nothing of it shows any more but that it was canceled, even if it
        // got to its end.
        assert!(take_in(b, step("90%")).is_none());
        assert!(matches!(take_in(b, finished()), Some(Shown::Canceled)));
        // One that's over can't be, and its number is no other's.
        cancel(b);
        let c = start("list b");
        assert!(c != b && listed(&[a, b, c]).len() == 2);
        // Those not canceled end as they do, and are off the list.
        assert!(matches!(take_in(a, finished()), Some(Shown::End(Ok(f))) if f.text == "Done"));
        assert!(matches!(take_in(c, News::End(Err("No".into()))), Some(Shown::End(Err(e))) if e.text == "No"));
        assert!(listed(&[a, b, c]).is_empty());
    }

    #[test]
    fn the_same_task_again_brings_its_toast_back() {
        let enter = || enter("twice".into(), "Starting").map(|(s, _)| s.id).map_err(|s| (s.id, s.text.to_string()));
        let id = enter().unwrap();
        assert_eq!(enter(), Err((id, "Starting".into())));
        take_in(id, step("Converting, 40%\na.mp4"));
        assert_eq!(enter(), Err((id, "Converting, 40%\na.mp4".into())));
        assert_eq!(listed(&[id]).len(), 1);
        // Canceled, it can be started again before it's quite over, and its end
        // doesn't take the new one's toast.
        cancel(id);
        let again = enter().unwrap();
        assert!(again != id && take_in(id, News::End(Err("Stopped".into()))).is_none());
        assert_eq!(enter(), Err((again, "Starting".into())));
        assert!(matches!(take_in(again, finished()), Some(Shown::End(Ok(_)))));
    }
}
