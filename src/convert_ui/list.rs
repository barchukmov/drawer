//! The files in the window, and how far each is. What the tray says of a batch
//! comes in here.

use super::functions::{what, Function, What};
use super::SaveTo;
use crate::base::messages::{BatchNews, Converting};
use crate::base::redact;
use crate::convert::Job;
use crate::converting::Request;
use crate::media::Info;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What the disk says of a file.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// The files among these that can be converted, a folder's own too, and how many
/// others were given. For a worker thread.
pub fn find(given: Vec<PathBuf>) -> (Vec<Found>, usize) {
    let (mut found, mut others) = (Vec::new(), 0);
    let read = |path: PathBuf| {
        let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file() && what(&path).is_some())?;
        Some(Found { size: meta.len(), modified: meta.modified().ok(), path })
    };
    for path in given {
        if path.is_dir() {
            let mut inside: Vec<PathBuf> = std::fs::read_dir(&path).into_iter().flatten().flatten().map(|e| e.path()).collect();
            inside.sort_by_key(|p| p.to_string_lossy().to_lowercase());
            found.extend(inside.into_iter().filter_map(read));
        } else {
            match std::path::absolute(&path).ok().and_then(read) {
                Some(f) => found.push(f),
                None => others += 1,
            }
        }
    }
    (found, others)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Known {
    /// Not asked for yet.
    Not,
    Reading,
    Media(Info),
    Pages(usize),
    Unreadable(String),
}

/// What Start asks for one file. A row keeps it, whatever is chosen after that.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    pub function: Function,
    /// For this file alone, but for PDFs that are combined.
    pub what: Request,
    pub save: SaveTo,
}

impl Asked {
    pub fn job(&self) -> Option<&Job> {
        if let Request::Files(jobs) = &self.what { jobs.first() } else { None }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Ready,
    /// In percent, once its turn has come.
    Running(Option<u32>),
    Done(PathBuf),
    Failed(String),
}

pub struct File {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub known: Known,
    pub state: State,
    /// What it was last sent for, and in which batch.
    asked: Option<Asked>,
    batch: u64,
}

impl File {
    pub fn info(&self) -> Option<&Info> {
        if let Known::Media(info) = &self.known { Some(info) } else { None }
    }

    /// Of its picture.
    pub fn pixels(&self) -> Option<(u32, u32)> {
        self.info()?.video.as_ref().map(|v| (v.width, v.height))
    }

    pub fn fps(&self) -> Option<f64> {
        self.info()?.video.as_ref().map(|v| v.fps).filter(|f| *f > 0.)
    }

    /// What its state is about. None: it wasn't sent, or didn't get to its turn.
    pub fn asked(&self) -> Option<&Asked> {
        self.asked.as_ref().filter(|_| self.state != State::Ready)
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, State::Running(_))
    }

    /// Whether Start is for it: not if it's being made, or just that was made.
    pub fn wants(&self, next: &Asked) -> bool {
        match self.state {
            State::Ready | State::Failed(_) => true,
            State::Running(_) => false,
            State::Done(_) => self.asked.as_ref() != Some(next),
        }
    }

    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// What the tray was asked for.
struct Batch {
    id: u64,
    /// In the order of its jobs.
    files: Vec<PathBuf>,
    /// They're one job.
    joined: bool,
    /// The tray has it.
    accepted: bool,
    stopping: bool,
}

#[derive(Default)]
pub struct List {
    pub files: Vec<File>,
    selected: Option<PathBuf>,
    batches: Vec<Batch>,
}

impl List {
    /// Those that are new to it. How many that were.
    pub fn add(&mut self, found: Vec<Found>) -> usize {
        let same = |a: &Path, b: &Path| a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase();
        let before = self.files.len();
        for f in found {
            if !self.files.iter().any(|g| same(&g.path, &f.path)) {
                self.files.push(File { path: f.path, size: f.size, modified: f.modified, known: Known::Not, state: State::Ready, asked: None, batch: 0 });
            }
        }
        if self.selected.is_none() {
            self.selected = self.files.first().map(|f| f.path.clone());
        }
        self.files.len() - before
    }

    pub fn is_running(&self) -> bool {
        !self.batches.is_empty()
    }

    #[cfg(test)]
    pub fn running(&self) -> Vec<u64> {
        self.batches.iter().map(|b| b.id).collect()
    }

    pub fn get(&self, path: &Path) -> Option<&File> {
        self.files.iter().find(|f| f.path == path)
    }

    pub fn get_mut(&mut self, path: &Path) -> Option<&mut File> {
        self.files.iter_mut().find(|f| f.path == path)
    }

    pub fn selected(&self) -> Option<&File> {
        self.get(self.selected.as_ref()?)
    }

    pub fn index(&self) -> Option<usize> {
        self.files.iter().position(|f| Some(&f.path) == self.selected.as_ref())
    }

    pub fn select(&mut self, path: &Path) {
        if self.get(path).is_some() {
            self.selected = Some(path.into());
        }
    }

    pub fn step(&mut self, by: isize) {
        let Some(at) = self.index() else { return };
        self.selected = Some(self.files[at.saturating_add_signed(by).min(self.files.len() - 1)].path.clone());
    }

    /// Takes the selected one out, unless it's being converted. The next one is
    /// selected then.
    pub fn remove(&mut self) -> Option<PathBuf> {
        let at = self.index()?;
        if self.files[at].is_running() {
            return None;
        }
        let gone = self.files.remove(at).path;
        self.selected = self.files.get(at).or(self.files.last()).map(|f| f.path.clone());
        Some(gone)
    }

    /// Takes all out but those that are being converted.
    pub fn clear(&mut self) -> Vec<PathBuf> {
        let (kept, gone) = std::mem::take(&mut self.files).into_iter().partition(File::is_running);
        self.files = kept;
        if self.selected().is_none() {
            self.selected = self.files.first().map(|f| f.path.clone());
        }
        gone.into_iter().map(|f: File| f.path).collect()
    }

    /// Puts a file where another one is.
    pub fn move_to(&mut self, file: &Path, over: &Path) {
        let at = |p: &Path| self.files.iter().position(|f| f.path == p);
        if let (Some(from), Some(to)) = (at(file), at(over)) {
            crate::bindings::move_to(&mut self.files, from, to);
        }
    }

    /// They're on their way to the tray.
    pub fn sent(&mut self, id: u64, files: Vec<(PathBuf, Asked)>, joined: bool) {
        let mut paths = Vec::new();
        for (path, asked) in files {
            if let Some(f) = self.get_mut(&path) {
                (f.state, f.asked, f.batch) = (State::Running(None), Some(asked), id);
            }
            paths.push(path);
        }
        self.batches.push(Batch { id, files: paths, joined, accepted: false, stopping: false });
    }

    /// The tray took it. Whether it's to be stopped already.
    pub fn accepted(&mut self, id: u64) -> bool {
        let batch = self.batches.iter_mut().find(|b| b.id == id);
        batch.is_some_and(|b| {
            b.accepted = true;
            b.stopping
        })
    }

    /// Stops them all. Those the tray is to be told of now; it doesn't know the
    /// others yet.
    pub fn stop(&mut self) -> Vec<u64> {
        let tell = self.batches.iter().filter(|b| b.accepted && !b.stopping).map(|b| b.id).collect();
        self.batches.iter_mut().for_each(|b| b.stopping = true);
        tell
    }

    pub fn can_stop(&self) -> bool {
        self.batches.iter().any(|b| !b.stopping)
    }

    /// The batch is over, or the tray doesn't have it: what isn't finished can be
    /// started again.
    pub fn over(&mut self, id: u64) {
        self.batches.retain(|b| b.id != id);
        for f in self.files.iter_mut().filter(|f| f.batch == id && f.is_running()) {
            f.state = State::Ready;
        }
    }

    pub fn heard(&mut self, news: &BatchNews) {
        let Some(batch) = self.batches.iter().find(|b| b.id == news.id) else { return };
        let (file, state) = match &news.what {
            Converting::Ended { .. } => return self.over(news.id),
            Converting::At { file, percent } => (*file, State::Running(Some((*percent).min(100)))),
            Converting::Made { file, path } => (*file, State::Done(path.clone())),
            Converting::Failed { file, why } => (*file, State::Failed(redact::text(why))),
        };
        let of: &[PathBuf] = if batch.joined { &batch.files } else { batch.files.get(file..file + 1).unwrap_or_default() };
        // It may be in a later batch by now.
        for f in self.files.iter_mut().filter(|f| f.batch == news.id && of.contains(&f.path)) {
            f.state = state.clone();
        }
    }

    /// How many are done, and failed.
    pub fn ends(&self) -> (usize, usize) {
        let count = |is: fn(&State) -> bool| self.files.iter().filter(|f| is(&f.state)).count();
        (count(|s| matches!(s, State::Done(_))), count(|s| matches!(s, State::Failed(_))))
    }

    pub fn has(&self, kind: What) -> bool {
        self.files.iter().any(|f| what(&f.path) == Some(kind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::{Format::H264, Goal, Size, Sound};

    fn found(names: &[&str]) -> Vec<Found> {
        names.iter().map(|n| Found { path: n.into(), size: 1, modified: None }).collect()
    }

    fn list(names: &[&str]) -> List {
        let mut l = List::default();
        l.add(found(names));
        l
    }

    fn names(l: &List) -> Vec<String> {
        l.files.iter().map(File::name).collect()
    }

    fn news(id: u64, what: Converting) -> BatchNews {
        BatchNews { id, what }
    }

    fn asked(file: &str, level: u32) -> (PathBuf, Asked) {
        let job = Job { file: file.into(), format: H264, goal: Goal::Level(level), size: Size::Same, crop: None, trim: None, fps: None, sound: Sound::Keep, audio_rate: None };
        (file.into(), Asked { function: Function::To(H264), what: Request::Files(vec![job]), save: SaveTo::Beside })
    }

    fn send(l: &mut List, id: u64, files: &[&str], joined: bool) {
        l.sent(id, files.iter().map(|f| asked(f, 18)).collect(), joined);
    }

    fn states(l: &List) -> Vec<State> {
        l.files.iter().map(|f| f.state.clone()).collect()
    }

    use State::*;

    #[test]
    fn files_come_once_and_the_selection_stays_near() {
        let mut l = list(&["a.mp4", "b.mp4"]);
        assert_eq!(l.add(found(&["A.MP4", "c.mp4", "c.mp4"])), 1);
        assert_eq!((names(&l), l.index()), (vec!["a.mp4".to_string(), "b.mp4".into(), "c.mp4".into()], Some(0)));
        l.select(Path::new("b.mp4"));
        assert_eq!((l.remove(), l.index()), (Some("b.mp4".into()), Some(1)));
        l.step(9);
        l.remove();
        assert_eq!(l.selected().unwrap().name(), "a.mp4");
        l.remove();
        assert!(l.selected().is_none() && l.remove().is_none());
        l.step(1);
        l.add(found(&["d.mp4"]));
        assert_eq!(l.index(), Some(0));
    }

    #[test]
    fn a_file_is_moved_to_the_place_of_another() {
        let mut l = list(&["a", "b", "c"]);
        l.move_to(Path::new("a"), Path::new("c"));
        assert_eq!(names(&l), ["b", "c", "a"]);
        l.move_to(Path::new("a"), Path::new("b"));
        assert_eq!(names(&l), ["a", "b", "c"]);
        l.move_to(Path::new("gone"), Path::new("b"));
        assert_eq!((names(&l).len(), l.index()), (3, Some(0)));
    }

    #[test]
    fn news_of_a_batch_are_its_files_states() {
        let mut l = list(&["a", "b", "c", "d"]);
        send(&mut l, 7, &["b", "c", "d"], false);
        assert_eq!(states(&l), [Ready, Running(None), Running(None), Running(None)]);
        // Reordered meanwhile: a job is its file, not its row.
        l.move_to(Path::new("d"), Path::new("a"));
        l.heard(&news(7, Converting::At { file: 0, percent: 43 }));
        l.heard(&news(7, Converting::Failed { file: 1, why: "No".into() }));
        l.heard(&news(7, Converting::At { file: 9, percent: 1 }));
        assert_eq!((names(&l).concat(), states(&l)), ("dabc".into(), vec![Running(None), Ready, Running(Some(43)), Failed("No".into())]));
        l.heard(&news(7, Converting::Made { file: 0, path: "b2".into() }));
        l.heard(&news(7, Converting::Ended { canceled: true }));
        assert_eq!(states(&l), [Ready, Ready, Done("b2".into()), Failed("No".into())]);
        assert_eq!((l.is_running(), l.ends()), (false, (1, 1)));
    }

    #[test]
    fn news_of_another_batch_or_a_late_one_change_nothing() {
        let mut l = list(&["a"]);
        send(&mut l, 1, &["a"], false);
        l.heard(&news(2, Converting::Made { file: 0, path: "x".into() }));
        assert_eq!(states(&l), [Running(None)]);
        l.over(1); // refused
        l.heard(&news(1, Converting::At { file: 0, percent: 5 }));
        l.over(1);
        assert_eq!((states(&l), l.is_running()), (vec![Ready], false));
    }

    #[test]
    fn a_combined_file_is_all_of_its_parts() {
        let mut l = list(&["a.pdf", "b.pdf", "c.png"]);
        send(&mut l, 1, &["a.pdf", "b.pdf"], true);
        l.heard(&news(1, Converting::Made { file: 0, path: "a 2.pdf".into() }));
        assert_eq!(states(&l), [Done("a 2.pdf".into()), Done("a 2.pdf".into()), Ready]);
    }

    /// A file that's done goes into a second batch while the first still runs.
    #[test]
    fn two_batches_keep_to_their_own_files() {
        let mut l = list(&["a", "b", "c"]);
        send(&mut l, 1, &["a", "b"], false);
        l.heard(&news(1, Converting::Made { file: 0, path: "a2".into() }));
        l.sent(2, vec![asked("a", 30), asked("c", 30)], false);
        assert_eq!(states(&l), [Running(None), Running(None), Running(None)]);
        l.heard(&news(1, Converting::At { file: 0, percent: 99 }));
        l.heard(&news(1, Converting::Made { file: 1, path: "b2".into() }));
        l.heard(&news(1, Converting::Ended { canceled: false }));
        assert_eq!((states(&l), l.is_running()), (vec![Running(None), Done("b2".into()), Running(None)], true));
        l.heard(&news(2, Converting::At { file: 0, percent: 5 }));
        assert_eq!(l.files[0].state, Running(Some(5)));
    }

    #[test]
    fn a_done_file_wants_only_something_else() {
        let mut l = list(&["a"]);
        let (same, other) = (asked("a", 18).1, asked("a", 30).1);
        assert!(l.files[0].wants(&same) && l.files[0].asked().is_none());
        send(&mut l, 1, &["a"], false);
        assert!(!l.files[0].wants(&other));
        l.heard(&news(1, Converting::Made { file: 0, path: "a2".into() }));
        assert!(!l.files[0].wants(&same) && l.files[0].wants(&other));
        assert_eq!(l.files[0].asked(), Some(&same));
        l.files[0].state = Failed("No".into());
        assert!(l.files[0].wants(&same));
    }

    /// One that isn't with the tray yet is stopped once it is.
    #[test]
    fn stopping_reaches_every_batch_once() {
        let mut l = list(&["a", "b", "c"]);
        send(&mut l, 1, &["a"], false);
        assert!(!l.accepted(1));
        send(&mut l, 2, &["b"], false);
        assert_eq!((l.stop(), l.can_stop()), (vec![1], false));
        assert!(l.accepted(2));
        send(&mut l, 3, &["c"], false);
        assert!(l.can_stop() && !l.accepted(3));
        assert_eq!(l.stop(), [3]);
    }

    /// The tray has them: they stay in the list.
    #[test]
    fn running_files_are_not_removed() {
        let mut l = list(&["a", "b"]);
        send(&mut l, 1, &["b"], false);
        l.select(Path::new("b"));
        assert_eq!(l.remove(), None);
        l.select(Path::new("a"));
        assert_eq!((l.clear(), names(&l), l.index()), (vec!["a".into()], vec!["b".to_string()], Some(0)));
        l.over(1);
        l.clear();
        assert!(l.files.is_empty() && l.selected().is_none());
    }

    #[test]
    fn a_folder_gives_what_can_be_converted_in_it() {
        let dir = std::env::temp_dir().join(format!("drawer-convert-list-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("in.mp4")).unwrap();
        for f in ["B.mp4", "a.png", "c.txt", "in.mp4/deep.mp4"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        let (all, others) = find(vec![dir.clone(), dir.join("c.txt"), dir.join("gone.mp4"), dir.join("B.mp4")]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((all.iter().map(|f| f.path.file_name().unwrap().to_str().unwrap()).collect::<Vec<_>>(), others), (vec!["a.png", "B.mp4", "B.mp4"], 2));
    }
}
