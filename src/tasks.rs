//! Each long-running task has its own worker. The registry keeps the latest
//! progress even if the user dismisses the toast or another notice replaces it.
//! WM_TASK asks the tray to collect the news. Workers never draw the UI.

use crate::base::messages::WM_TASK;
use crate::base::notices::{Button, Problem, TaskId};
use crate::base::redact;
use crate::log;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// What a task ends with: a message, and where its button leads.
pub struct Finished {
    pub text: String,
    pub button: Option<Button>,
}

pub enum News {
    /// Only a new request (including a duplicate) can reclaim the toast.
    Progress { snapshot: Snapshot, reveal: bool },
    Canceled(Option<&'static str>),
    End(Result<Finished, Problem>),
}

/// The way to stop a task. It asks [`Task::canceled`] as it works, and so does
/// what runs its programs (`platform::process::Helper`), which alone ends them:
/// it knows when they've let go of their files.
#[derive(Default)]
struct Stop {
    asked: AtomicBool,
    hint: OnceLock<&'static str>,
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

    pub fn cancel_button(&self) -> Button {
        Button::CancelTask(self.id())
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

/// News the tray hasn't taken yet, and of which task.
struct Waiting {
    key: String,
    id: TaskId,
    news: News,
}

struct Registry {
    last: u64,
    active: Vec<Record>,
    pending: Vec<Waiting>,
}

static RUNNING: Mutex<Registry> = Mutex::new(Registry::new());

fn registry() -> MutexGuard<'static, Registry> {
    RUNNING.lock().unwrap_or_else(|p| p.into_inner())
}

impl Registry {
    const fn new() -> Self {
        Self { last: 0, active: Vec::new(), pending: Vec::new() }
    }

    fn snapshots(&self) -> Vec<Snapshot> {
        self.active.iter().filter(|r| !r.canceled()).map(|r| r.latest.clone()).collect()
    }

    /// Only a new request gets a worker. A canceled task may still
    /// be cleaning up when its replacement starts.
    fn enter(&mut self, key: String, title: &str) -> (TaskId, Option<Arc<Stop>>) {
        // Just done, and the user is about to hear of it: not once more.
        if let Some(ended) = self.pending.iter().find(|w| w.key == key && matches!(w.news, News::End(_))) {
            return (ended.id, None);
        }
        // Of an earlier one: this one goes on.
        self.pending.retain(|w| w.key != key || !matches!(w.news, News::Canceled(_)));
        let (snapshot, worker) = if let Some(r) = self.active.iter().find(|r| r.key == key && !r.canceled()) {
            (r.latest.clone(), None)
        } else {
            self.last += 1;
            let latest = Snapshot::new(TaskId(self.last), &format!("{title}\nStarting"));
            let stop = Arc::new(Stop::default());
            self.active.push(Record { key: key.clone(), latest: latest.clone(), stop: stop.clone() });
            (latest, Some(stop))
        };
        let id = snapshot.id;
        self.clear_progress(id);
        self.pending.push(Waiting { key, id, news: News::Progress { snapshot, reveal: true } });
        (id, worker)
    }

    /// Store progress before waking the tray. Replace a queued step in place
    /// so a busy tray never replays older progress over a restored toast.
    fn step(&mut self, latest: Snapshot) -> bool {
        let Some(r) = self.active.iter_mut().find(|r| r.latest.id == latest.id && !r.canceled()) else { return false };
        r.latest = latest.clone();
        for item in self.pending.iter_mut().filter(|w| w.id == latest.id) {
            if let News::Progress { snapshot, .. } = &mut item.news {
                *snapshot = latest;
                return false;
            }
        }
        self.pending.push(Waiting { key: r.key.clone(), id: latest.id, news: News::Progress { snapshot: latest, reveal: false } });
        true
    }

    fn clear_progress(&mut self, id: TaskId) {
        self.pending.retain(|w| w.id != id || !matches!(w.news, News::Progress { .. }));
    }

    /// Progress first: a result is said once, and shouldn't be covered at once.
    fn take(&mut self) -> Vec<News> {
        let mut news: Vec<News> = std::mem::take(&mut self.pending).into_iter().map(|w| w.news).collect();
        news.sort_by_key(|n| !matches!(n, News::Progress { .. }));
        news
    }

    /// Whether it was running.
    fn cancel(&mut self, id: TaskId) -> bool {
        let Some(r) = self.active.iter().find(|r| r.latest.id == id && !r.canceled()) else { return false };
        r.stop.asked.store(true, Ordering::SeqCst);
        self.clear_progress(id);
        true
    }

    fn finish(&mut self, id: TaskId, result: Result<Finished, Problem>) {
        let Some(at) = self.active.iter().position(|r| r.latest.id == id) else { return };
        let r = self.active.remove(at);
        self.clear_progress(id);
        if r.canceled() && self.active.iter().any(|other| other.key == r.key) {
            return; // a restarted task keeps its toast while the old worker exits
        }
        // Canceled too late, it's done, and what it made is there.
        let news = if r.canceled() && result.is_err() { News::Canceled(r.stop.hint.get().copied()) } else { News::End(result) };
        self.pending.push(Waiting { key: r.key, id, news });
    }
}

/// A task's way to say how far it is.
pub struct Task {
    id: TaskId,
    tray: isize,
    stop: Arc<Stop>,
}

impl Task {
    /// A line break ends the title, as in `ui::notify`.
    pub fn say(&self, text: String) {
        let latest = Snapshot::new(self.id, &text);
        if registry().step(latest) {
            wake(self.tray as HWND);
        }
    }

    #[cfg(test)]
    pub fn alone() -> Task {
        Task { id: TaskId(u64::MAX - 1), tray: 0, stop: Arc::default() }
    }

    /// Optional detail below "Canceled", once the worker has stopped.
    pub fn cancel_hint(&self, hint: &'static str) {
        let _ = self.stop.hint.set(hint);
    }

    pub fn canceled(&self) -> bool {
        self.stop.asked.load(Ordering::SeqCst)
    }
}

fn wake(tray: HWND) {
    if !tray.is_null() {
        unsafe { PostMessageW(tray, WM_TASK, 0, 0) };
    }
}

/// Wait for cleanup and delivery of the result before an automatic restart.
pub fn busy() -> bool {
    let registry = registry();
    !registry.active.is_empty() || !registry.pending.is_empty()
}

pub fn running() -> Vec<Snapshot> {
    registry().snapshots()
}

/// Whether there's any to take: a WM_TASK can get lost, if the tray's queue is
/// full, so its timer looks too.
pub fn has_news() -> bool {
    !registry().pending.is_empty()
}

/// The tray draws these after releasing the registry lock.
pub fn take_news() -> Vec<News> {
    registry().take()
}

/// Both Cancel buttons revalidate the original ID. A menu can outlive its task.
pub fn cancel(id: TaskId) {
    registry().cancel(id);
}

/// Request a task or bring back its progress. Only the static kind may be logged.
pub fn start(tray: HWND, key: String, kind: &'static str, title: impl Into<String>, f: impl FnOnce(&Task) -> Result<Finished, Problem> + Send + 'static) -> TaskId {
    let (id, worker) = registry().enter(key, &title.into());
    wake(tray);
    let Some(stop) = worker else { return id };
    let task = Task { id, tray: tray as isize, stop };
    let spawned = std::thread::Builder::new().name("task".into()).spawn(move || {
        let end = work(&task, kind, f);
        registry().finish(id, end);
        wake(task.tray as HWND);
    });
    if let Err(e) = spawned {
        registry().finish(id, Err(format!("Could not start: {e}").into()));
        wake(tray);
    }
    id
}

/// Does it, and logs how it went.
pub(crate) fn work(task: &Task, kind: &'static str, f: impl FnOnce(&Task) -> Result<Finished, Problem>) -> Result<Finished, Problem> {
    let t = Instant::now();
    let end = f(task);
    let outcome = Outcome::of(&end, task.canceled());
    log!("{}", logged(kind, outcome, t.elapsed().as_secs()));
    end
}

enum Outcome {
    Done,
    Failed,
    Canceled,
}

impl Outcome {
    fn of(end: &Result<Finished, Problem>, canceled: bool) -> Self {
        if end.is_ok() {
            Self::Done
        } else if canceled {
            Self::Canceled
        } else {
            Self::Failed
        }
    }
}

/// Neither the request nor the result text can reach the log formatter.
fn logged(kind: &'static str, outcome: Outcome, secs: u64) -> String {
    match outcome {
        Outcome::Done => format!("{kind}: done in {secs} s"),
        Outcome::Failed => format!("{kind}: failed after {secs} s"),
        Outcome::Canceled => format!("{kind}: canceled after {secs} s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(tasks: &Registry) -> Vec<&News> {
        tasks.pending.iter().map(|w| &w.news).collect()
    }

    fn finished() -> Result<Finished, Problem> {
        Ok(Finished { text: "Done".into(), button: None })
    }

    #[test]
    fn the_log_names_no_file() {
        let why = "Could not separate Tax 2025.pdf\nUnfinished files are left in C:\\Users\\me\\Tax 2025 pages";
        let failed = Err(why.into());
        assert_eq!(logged("Separating", Outcome::of(&failed, false), 3), "Separating: failed after 3 s");
        assert_eq!(logged("Separating", Outcome::of(&failed, true), 5), "Separating: canceled after 5 s");
        let made = Finished { text: "PDF separated\nTax 2025 1.pdf".into(), button: None };
        assert_eq!(logged("Separating", Outcome::of(&Ok(made), false), 4), "Separating: done in 4 s");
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
        let mut tasks = Registry::new();
        let (a, _) = tasks.enter("list a".into(), "A");
        let (b, _) = tasks.enter("list b".into(), "B");
        tasks.step(Snapshot::new(b, "50%"));
        let menu = tasks.snapshots();
        assert_eq!(menu, [Snapshot::new(a, "A\nStarting"), Snapshot::new(b, "50%")]);
        assert!(tasks.cancel(b));
        assert_eq!(tasks.snapshots(), [menu[0].clone()]);
        assert!(!tasks.step(Snapshot::new(b, "90%")));
        tasks.finish(b, Err("Stopped".into()));
        assert!(matches!(tasks.pending.pop().map(|w| w.news), Some(News::Canceled(None))));
        let (c, _) = tasks.enter("list b".into(), "C");
        assert_ne!(b, c);
        assert!(!tasks.cancel(menu[1].id()));
        assert_eq!(tasks.snapshots().len(), 2);
        tasks.finish(a, finished());
        tasks.finish(c, Err("No".into()));
        assert!(tasks.snapshots().is_empty());
        // A stale menu cannot turn an already finished result into "Canceled".
        assert!(!tasks.cancel(a));
        assert!(matches!(&waiting(&tasks)[..], [News::End(Ok(f)), News::End(Err(e))] if f.text == "Done" && e.text == "No"));
    }

    #[test]
    fn cancel_hint_belongs_to_one_worker_and_never_replaces_a_restart() {
        let mut tasks = Registry::new();
        for restart in [false, true] {
            let (id, stop) = tasks.enter("download".into(), "Downloading");
            let task = Task { id, tray: 0, stop: stop.unwrap() };
            task.cancel_hint("Kept");
            tasks.cancel(id);
            if restart {
                tasks.enter("download".into(), "Restarted");
            }
            tasks.finish(id, Err("Stopped".into()));
            if restart {
                assert!(matches!(&waiting(&tasks)[..], [News::Progress { reveal: true, .. }]));
            } else {
                assert!(matches!(tasks.pending.pop().map(|w| w.news), Some(News::Canceled(Some("Kept")))));
            }
        }
    }

    #[test]
    fn the_same_task_again_brings_its_toast_back() {
        let mut tasks = Registry::new();
        let (id, worker) = tasks.enter("twice".into(), "Converting");
        assert!(worker.is_some());
        let (same, duplicate) = tasks.enter("twice".into(), "Ignored");
        assert!(same == id && duplicate.is_none());
        assert_eq!(tasks.snapshots(), [Snapshot::new(id, "Converting\nStarting")]);
        tasks.cancel(id);
        let (again, next) = tasks.enter("twice".into(), "Restarted");
        assert!(again != id && next.is_some());
        tasks.finish(id, Err("Stopped".into()));
        assert!(matches!(&waiting(&tasks)[..], [News::Progress { snapshot, reveal: true }] if snapshot.id == again));
        tasks.finish(again, finished());
        assert!(matches!(&waiting(&tasks)[..], [News::End(Ok(_))]));
    }

    #[test]
    fn progress_survives_a_hidden_toast_and_old_snapshots_stay_put() {
        let mut tasks = Registry::new();
        let (id, _) = tasks.enter("private request".into(), "Converting");
        tasks.pending.clear();
        let original = tasks.snapshots();
        assert!(tasks.step(Snapshot::new(id, "Converting, 40%\na.mp4")));
        let menu = tasks.snapshots();
        assert!(!tasks.step(Snapshot::new(id, "Converting, 60%\na.mp4")));
        assert!(matches!(&waiting(&tasks)[..], [News::Progress { snapshot, reveal: false }] if snapshot.text().contains("60%")));
        let (same, duplicate) = tasks.enter("private request".into(), "Ignore");
        assert!(same == id && duplicate.is_none());
        assert!(matches!(&waiting(&tasks)[..], [News::Progress { snapshot, reveal: true }]
            if snapshot.id() == id && snapshot.text() == "Converting, 60%\na.mp4"));
        assert_eq!(original[0].text(), "Converting\nStarting");
        assert_eq!(menu[0].text(), "Converting, 40%\na.mp4");
    }

    /// The tray hasn't said yet that it's done.
    #[test]
    fn what_just_ended_is_not_done_again() {
        let mut tasks = Registry::new();
        for end in [finished(), Err("No".into())] {
            let (id, _) = tasks.enter("twice".into(), "Converting");
            tasks.finish(id, end);
            let (same, worker) = tasks.enter("twice".into(), "Converting");
            assert!(same == id && worker.is_none() && tasks.snapshots().is_empty());
            assert!(matches!(&tasks.take()[..], [News::End(_)]));
            let (new, worker) = tasks.enter("twice".into(), "Converting");
            assert!(new != id && worker.is_some());
            tasks.active.clear();
            tasks.pending.clear();
        }
    }

    #[test]
    fn a_restart_is_not_told_of_as_canceled() {
        let mut tasks = Registry::new();
        let (old, _) = tasks.enter("again".into(), "Converting");
        let (other, _) = tasks.enter("other".into(), "Other");
        tasks.cancel(old);
        tasks.cancel(other);
        tasks.finish(old, Err("Stopped".into()));
        tasks.finish(other, Err("Stopped".into()));
        let (new, worker) = tasks.enter("again".into(), "Converting");
        assert!(worker.is_some());
        assert!(matches!(&tasks.take()[..], [News::Progress { snapshot, .. }, News::Canceled(None)] if snapshot.id == new));
    }

    #[test]
    fn a_result_is_shown_over_progress() {
        let mut tasks = Registry::new();
        let (a, _) = tasks.enter("a".into(), "A");
        tasks.finish(a, finished());
        tasks.enter("b".into(), "B");
        assert!(matches!(&tasks.take()[..], [News::Progress { reveal: true, .. }, News::End(Ok(_))]));
        assert!(tasks.pending.is_empty());
    }

    /// What it made is there, whatever the toast says.
    #[test]
    fn canceled_too_late_it_says_what_was_done() {
        let mut tasks = Registry::new();
        let (id, _) = tasks.enter("late".into(), "Combining");
        assert!(tasks.cancel(id));
        tasks.finish(id, finished());
        assert!(matches!(&tasks.take()[..], [News::End(Ok(f))] if f.text == "Done"));
    }
}
