//! What was dictated: a list in `dictation\history.jsonl` next to the exe,
//! newest first, and beside it each one's recording, `<id>.wav`. Only the
//! tray writes here; the window reads the list and asks the tray for changes.
//! Two trays may still overlap for a moment, one ending as the other starts:
//! every change is made with the list locked, and what a crash cut off is only
//! looked for while no other store is open (`in-use.lock`).
//!
//! A removed recording is `<id>.gone` until the list without it is saved, so
//! a failed save or a crash in between loses nothing: the list on disk says
//! whether it goes or comes back.

use super::wav;
use crate::base::storage;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Default)]
pub enum State {
    /// Being turned into text (again).
    Working,
    #[default]
    Done,
    /// Why there's no text, or why it isn't cleaned up. The recording is kept.
    Failed(String),
    /// Stopped with Esc: not transcribed, but the recording is kept.
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Entry {
    pub id: String,
    /// Seconds since 1970.
    pub time: u64,
    /// The program it was dictated into.
    pub app: String,
    /// How long the recording is.
    pub ms: u64,
    /// As the speech engine heard it.
    pub raw: String,
    /// Cleaned up; empty if that failed or is off.
    pub text: String,
    pub state: State,
}

pub const INTERRUPTED: &str = "Drawer was closed before this finished";

/// Why nothing is saved once the list is gone while Drawer runs. What's in
/// memory may be old: written again, it could bring back what was removed.
pub const LOST: &str = "The list of dictations is gone (history.jsonl in Drawer's dictation folder), so nothing more is kept. Put it back, or restart Drawer to make a new one from the recordings.";

pub fn dir() -> PathBuf {
    std::env::current_exe().map(|p| p.with_file_name("dictation")).unwrap_or_else(|_| "dictation".into())
}

pub fn list_path(dir: &Path) -> PathBuf {
    dir.join("history.jsonl")
}

pub fn recording(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.wav"))
}

fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// Only what `new_id` makes, as ids name files.
pub fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

impl Entry {
    fn to_line(&self) -> String {
        let (state, why) = match &self.state {
            State::Working => ("working", ""),
            State::Done => ("done", ""),
            State::Failed(e) => ("failed", e.as_str()),
            State::Cancelled => ("cancelled", ""),
        };
        json!({"id": self.id, "time": self.time, "app": self.app, "ms": self.ms, "raw": self.raw, "text": self.text, "state": state, "error": why}).to_string()
    }

    /// Every build so far wrote all of these, so one that's missing or isn't
    /// what it should be is damage: with a default for it, the next save would
    /// lose what's left.
    fn from_line(line: &str) -> Option<Entry> {
        let v: Value = serde_json::from_str(line).ok()?;
        let s = |k: &str| v[k].as_str().map(str::to_string);
        let n = |k: &str| v[k].as_u64();
        let why = s("error")?;
        let state = match v["state"].as_str()? {
            "working" => State::Working,
            "done" => State::Done,
            "failed" => State::Failed(why),
            "cancelled" => State::Cancelled,
            _ => return None,
        };
        let id = s("id").filter(|id| is_id(id))?;
        Some(Entry { id, time: n("time")?, app: s("app")?, ms: n("ms")?, raw: s("raw")?, text: s("text")?, state })
    }
}

/// The list as saved; empty if there's none yet.
pub fn read(dir: &Path) -> io::Result<Vec<Entry>> {
    storage::read(&list_path(dir))?.map_or(Ok(Vec::new()), |t| parse(&t))
}

/// One bad line fails all: the next save would drop it, and its text.
fn parse(text: &str) -> io::Result<Vec<Entry>> {
    let mut ids = HashSet::new();
    let bad = |i| io::Error::new(io::ErrorKind::InvalidData, format!("line {} of history.jsonl is damaged. The files were left as they are.", i + 1));
    text.lines().enumerate().map(|(i, line)| Entry::from_line(line).filter(|e| ids.insert(e.id.clone())).ok_or_else(|| bad(i))).collect()
}

pub struct Store {
    dir: PathBuf,
    entries: Vec<Entry>,
    ids: u64,
    /// The list was on disk: if it isn't there now, someone took it away.
    seen: bool,
    /// Locked, shared, for as long as the store is open.
    in_use: File,
}

impl Store {
    /// For the tray alone (`open_store`). Fails if there's a list that can't
    /// be read, rather than start an empty one over it.
    pub(super) fn open(dir: PathBuf) -> Result<Store, String> {
        std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        let failed = |e: io::Error| format!("Could not open the dictations: {e}");
        let in_use = File::options().write(true).create(true).truncate(false).open(dir.join("in-use.lock")).map_err(failed)?;
        // Another tray may be saving a recording or transcribing one: that
        // isn't cut off, and looks just the same.
        let alone = match in_use.try_lock() {
            Ok(()) => true,
            Err(TryLockError::WouldBlock) => false,
            Err(TryLockError::Error(e)) => return Err(failed(e)),
        };
        let mut s = Store { dir, entries: Vec::new(), ids: 0, seen: false, in_use };
        s.locked(|s| Ok(alone && s.recover()?))?;
        if alone {
            s.in_use.unlock().map_err(failed)?;
        }
        s.in_use.lock_shared().map_err(failed)?;
        Ok(s)
    }

    /// What Drawer was in the middle of when it stopped. Tells if anything
    /// was.
    fn recover(&mut self) -> Result<bool, String> {
        let mut changed = self.adopt().map_err(|e| format!("Could not look for recordings: {e}"))?;
        for e in self.entries.iter_mut().filter(|e| e.state == State::Working) {
            e.state = State::Failed(INTERRUPTED.into());
            changed = true;
        }
        Ok(changed)
    }

    /// The files named by an id: that, what follows it, and where it is.
    fn files(&self) -> io::Result<Vec<(String, String, PathBuf)>> {
        let mut files = Vec::new();
        for f in std::fs::read_dir(&self.dir)? {
            let f = f?;
            if let Some((id, what)) = f.file_name().to_string_lossy().split_once('.').filter(|(id, _)| is_id(id)) {
                files.push((id.to_string(), what.to_string(), f.path()));
            }
        }
        Ok(files)
    }

    /// Recordings set aside by a removal that was cut off, or just made: back
    /// if the list still has them, or if there's no list to say; else they go.
    /// Only with the list locked and just read.
    ///
    /// One the list has can wait for the next time. Without a list it can't:
    /// the one written next wouldn't have it, and so would have it deleted.
    fn settle_removed(&self, listed: bool) -> Result<(), String> {
        let wait = |e: String| {
            if !listed {
                return Err(e);
            }
            crate::log!("dictation: could not reconcile recordings");
            Ok(())
        };
        let files = match self.files() {
            Ok(files) => files,
            Err(e) => return wait(format!("Could not look for recordings: {e}")),
        };
        for (id, _, aside) in files.into_iter().filter(|(_, what, _)| what == "gone") {
            let to = recording(&self.dir, &id);
            let done = if listed && self.get(&id).is_none() {
                std::fs::remove_file(&aside)
            } else {
                to.try_exists().and_then(|there| if there { Ok(()) } else { patiently(|| std::fs::rename(&aside, &to)) })
            };
            if let Err(e) = done {
                wait(format!("Could not put recording {id} back, or remove it: {e}"))?;
            }
        }
        Ok(())
    }

    /// A recording no entry has: Drawer was stopped between writing it and
    /// the list. It comes back, to be transcribed. Only names we make.
    fn adopt(&mut self) -> io::Result<bool> {
        let mut found = false;
        for (id, what, path) in self.files()? {
            if what == "tmp" {
                let _ = std::fs::remove_file(path); // half a recording
            } else if what == "wav" && self.get(&id).is_none() {
                let time = id.split('-').next().and_then(|ms| ms.parse::<u64>().ok()).unwrap_or(0) / 1000;
                let ms = path.metadata().map_or(0, |m| m.len().saturating_sub(44) * 1000 / (wav::RATE as u64 * 2));
                self.entries.push(Entry { id, time, ms, state: State::Failed(INTERRUPTED.into()), ..Default::default() });
                found = true;
            }
        }
        if found {
            self.entries.sort_by_key(|e| std::cmp::Reverse(e.time));
        }
        Ok(found)
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn new_id(&mut self) -> String {
        loop {
            self.ids += 1;
            let id = format!("{}-{}", now().as_millis(), self.ids);
            if self.get(&id).is_none() && !recording(&self.dir, &id).exists() {
                return id;
            }
        }
    }

    /// The list as it's on disk now. A damaged one is left alone, and one
    /// that's gone since isn't written again from memory.
    fn refresh(&mut self, list: Option<&str>) -> Result<(), String> {
        match list {
            Some(text) => {
                self.entries = parse(text).map_err(|e| format!("Could not read the dictations: {e}"))?;
                self.seen = true;
            }
            None if self.seen => return Err(LOST.into()),
            None => self.entries.clear(),
        }
        self.settle_removed(list.is_some())
    }

    /// `change` has the list to itself, as it is on disk now. If it says so,
    /// what it made of it is saved, entirely or not at all.
    fn locked(&mut self, change: impl FnOnce(&mut Store) -> Result<bool, String>) -> Result<(), String> {
        let mut before = self.entries.clone();
        let mut nothing_new = false;
        let saved = storage::edit(&list_path(&self.dir), |old| {
            self.refresh(old)?;
            before = self.entries.clone();
            if !change(self)? {
                nothing_new = true;
                return Err(String::new()); // refused, so nothing is written
            }
            Ok(self.entries.iter().map(|e| e.to_line() + "\n").collect())
        });
        match saved {
            Ok(()) => self.seen = true,
            Err(_) if nothing_new => {}
            Err(e) => {
                self.entries = before;
                return Err(e.about("the dictations"));
            }
        }
        Ok(())
    }

    fn edit(&mut self, change: impl FnOnce(&mut Store) -> Result<(), String>) -> Result<(), String> {
        self.locked(|s| change(s).map(|()| true))
    }

    /// A new one comes first; then the oldest past `keep` go. Without a `keep`
    /// all stay: how many the user wants isn't known.
    pub fn add(&mut self, id: String, app: String, ms: u64, keep: Option<usize>, state: State) -> Result<(), String> {
        let new = Entry { id, time: now().as_secs(), app, ms, state, ..Default::default() };
        let first = |s: &mut Store| {
            let Some(e) = s.entries.iter_mut().find(|e| e.id == new.id) else {
                s.entries.insert(0, new);
                return Ok(());
            };
            // Another Drawer started, found the recording without an entry and
            // took it for one that was cut off.
            if e.state == State::Failed(INTERRUPTED.into()) && e.raw.is_empty() && e.text.is_empty() {
                *e = new;
            }
            Ok(())
        };
        let mut n = 0;
        self.drop_where(first, |_| {
            n += 1;
            keep.is_some_and(|keep| n > keep.max(1))
        })
    }

    /// Changes an entry. False if it's gone.
    pub fn update(&mut self, id: &str, f: impl FnOnce(&mut Entry)) -> Result<bool, String> {
        let mut found = false;
        self.edit(|s| {
            if let Some(e) = s.entries.iter_mut().find(|e| e.id == id) {
                f(e);
                found = true;
            }
            Ok(())
        })?;
        Ok(found)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        let can = |s: &mut Store| match s.get(id) {
            None => Err("That dictation is gone.".into()),
            Some(e) if e.state == State::Working => Err("It can't be removed while it's being transcribed.".into()),
            Some(_) => Ok(()),
        };
        self.drop_where(can, |e| e.id == id)?;
        // Playing, say. Gone from the list alone, it would come back.
        if self.get(id).is_some() { Err("Its recording is in use, so it wasn't removed.".into()) } else { Ok(()) }
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.drop_where(|_| Ok(()), |_| true)?;
        if self.entries.iter().all(|e| e.state == State::Working) { Ok(()) } else { Err("A recording is in use, so not all dictations were cleared.".into()) }
    }

    /// After `first`, an entry goes with its recording; it stays while that's
    /// in use, or being transcribed. If the list can't be saved it's as before
    /// again, and so are the recordings.
    fn drop_where(&mut self, first: impl FnOnce(&mut Store) -> Result<(), String>, mut gone: impl FnMut(&Entry) -> bool) -> Result<(), String> {
        let dir = self.dir.clone();
        let mut removed = Vec::new();
        let saved = self.edit(|s| {
            first(s)?;
            s.entries.retain(|e| {
                if !gone(e) || e.state == State::Working {
                    return true;
                }
                match set_aside(&dir, &e.id) {
                    Ok(()) => removed.push(e.id.clone()),
                    Err(_) => crate::log!("could not remove recording"),
                }
                removed.last() != Some(&e.id)
            });
            Ok(())
        });
        // The list on disk decides what becomes of them, so it's locked and
        // read again: another tray may have changed it since. If that fails,
        // the next edit does it.
        if !removed.is_empty() {
            if self.locked(|_| Ok(false)).is_err() {
                crate::log!("dictation: could not reconcile recordings");
            }
        }
        saved
    }
}

/// Takes a recording out of the way, if it's there. Fails while it's in use;
/// the window stops playing it first, which takes a moment.
fn set_aside(dir: &Path, id: &str) -> io::Result<()> {
    match patiently(|| std::fs::rename(recording(dir, id), dir.join(format!("{id}.gone")))) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Another program, a virus scanner say, may be using a file for a moment.
fn patiently(mut f: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 0..10 {
        match f() {
            Err(e) if e.kind() != io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(20)),
            r => return r,
        }
    }
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> (Temp, Store) {
        let dir = std::env::temp_dir().join(format!("drawer-test-dict-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Temp(dir.clone()), Store::open(dir).unwrap())
    }

    /// Starts Drawer again, once it ended.
    fn again(s: Store) -> Store {
        let dir = s.dir.clone();
        drop(s);
        Store::open(dir).unwrap()
    }

    fn record(s: &Store, id: &str, samples: usize) {
        wav::write(&recording(s.dir(), id), &vec![0; samples]).unwrap();
    }

    fn aside(s: &Store, id: &str) -> PathBuf {
        s.dir().join(format!("{id}.gone"))
    }

    /// Others can read it, but not rename or delete it.
    fn hold(path: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        File::options().read(true).share_mode(1).open(path).unwrap()
    }

    fn add(s: &mut Store, keep: usize) -> String {
        let id = s.new_id();
        record(s, &id, 3);
        s.add(id.clone(), "Zed".into(), 1500, Some(keep), State::Working).unwrap();
        id
    }

    fn ids(s: &Store) -> Vec<&str> {
        s.entries.iter().map(|e| e.id.as_str()).collect()
    }

    fn done(s: &mut Store, id: &str) {
        assert!(s.update(id, |e| e.state = State::Done).unwrap());
    }

    #[test]
    fn saved_and_read_back() {
        let (_t, mut s) = temp("saved");
        let (a, b) = (add(&mut s, 10), add(&mut s, 10));
        s.update(&a, |e| (e.raw, e.text, e.state) = ("um \"hi\"\nשלום".into(), "Hi".into(), State::Done)).unwrap();
        s.update(&b, |e| e.state = State::Failed("no \t model".into())).unwrap();
        assert_eq!(read(s.dir()).unwrap(), s.entries);
        assert_eq!(ids(&s), [b.as_str(), a.as_str()]);
        assert_eq!(Store::open(s.dir().into()).unwrap().entries, s.entries);
        assert!(!s.update("0-0", |_| panic!()).unwrap()); // gone meanwhile
    }

    #[test]
    fn a_cancelled_one_stays_cancelled() {
        let (_t, mut s) = temp("cancelled");
        let id = s.new_id();
        record(&s, &id, 3);
        s.add(id.clone(), "Zed".into(), 1500, Some(10), State::Cancelled).unwrap();
        assert_eq!(read(s.dir()).unwrap(), s.entries);
        let back = again(s);
        assert_eq!(back.get(&id).map(|e| &e.state), Some(&State::Cancelled));
        assert!(recording(back.dir(), &id).exists());
    }

    #[test]
    fn interrupted_ones_come_back_as_failed() {
        let (_t, mut s) = temp("interrupted");
        let a = add(&mut s, 10);
        let lost = "4102444800000-7"; // no entry; later than any
        record(&s, lost, 16000);
        std::fs::write(s.dir().join("5-5.tmp"), "half").unwrap();
        std::fs::write(s.dir().join("mine.wav"), "not ours").unwrap();
        let s = again(s);
        assert_eq!(ids(&s), [lost, a.as_str()]);
        assert!(s.entries.iter().all(|e| e.state == State::Failed(INTERRUPTED.into())));
        assert_eq!((s.entries[0].ms, s.entries[0].time), (1000, 4102444800));
        assert_eq!(read(s.dir()).unwrap(), s.entries); // the window sees it too
        assert!(!s.dir().join("5-5.tmp").exists() && s.dir().join("mine.wav").exists());
    }

    #[test]
    fn oldest_go_with_their_recordings() {
        let (_t, mut s) = temp("trim");
        let first = add(&mut s, 2);
        let second = add(&mut s, 2);
        done(&mut s, &second);
        let third = add(&mut s, 2);
        // The oldest is still being transcribed, so it stays for now.
        assert_eq!(ids(&s), [third.as_str(), &second, &first]);
        done(&mut s, &first);
        let fourth = add(&mut s, 2);
        assert_eq!(ids(&s), [fourth.as_str(), &third]);
        assert!(!recording(s.dir(), &first).exists() && !recording(s.dir(), &second).exists());
        assert!(recording(s.dir(), &third).exists());
    }

    #[test]
    fn removed_only_when_the_recording_goes() {
        let (_t, mut s) = temp("remove");
        let (a, b) = (add(&mut s, 10), add(&mut s, 10));
        assert!(s.remove(&a).is_err()); // working
        done(&mut s, &a);
        let playing = hold(&recording(s.dir(), &a));
        assert!(s.remove(&a).is_err() && s.clear().is_err());
        assert_eq!(ids(&s), [b.as_str(), a.as_str()]);
        drop(playing);
        s.remove(&a).unwrap();
        s.clear().unwrap();
        assert_eq!(ids(&s), [b.as_str()]); // working still
        done(&mut s, &b);
        s.clear().unwrap();
        assert!(s.entries.is_empty() && read(s.dir()).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(s.dir()).unwrap().count(), 3); // the list and the two locks alone
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let (_t, mut s) = temp("rollback");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        let before = s.entries.clone();
        let _held = hold(&list_path(s.dir())); // can be read, not replaced
        assert!(s.remove(&a).is_err() && s.clear().is_err());
        assert!(s.update(&a, |e| e.text = "new".into()).is_err());
        let b = s.new_id();
        assert!(s.add(b, "Zed".into(), 1, Some(1), State::Working).is_err()); // it would push `a` out
        assert_eq!((&s.entries, &read(s.dir()).unwrap()), (&before, &before));
        assert!(recording(s.dir(), &a).exists() && !aside(&s, &a).exists());
    }

    #[test]
    fn edits_start_from_what_is_on_disk() {
        let (_t, mut a) = temp("fresh");
        let mut b = Store::open(a.dir().into()).unwrap();
        let first = add(&mut a, 10);
        let second = "4102444800000-1".to_string();
        b.add(second.clone(), "Zed".into(), 1, Some(10), State::Done).unwrap();
        a.update(&first, |e| e.text = "x".into()).unwrap();
        assert_eq!(ids(&a), [second.as_str(), &first]);
        assert_eq!(read(a.dir()).unwrap(), a.entries);
    }

    #[test]
    fn a_list_gone_while_drawer_runs_is_not_written_from_memory() {
        let (_t, mut a) = temp("gone-meanwhile");
        let first = add(&mut a, 10);
        done(&mut a, &first);
        let mut b = Store::open(a.dir().into()).unwrap();
        b.remove(&first).unwrap(); // which `a` hasn't heard of
        let kept = add(&mut b, 10);
        done(&mut b, &kept);
        let moved = a.dir().join("elsewhere");
        std::fs::rename(list_path(a.dir()), &moved).unwrap();
        let before = a.entries.clone();
        let new = a.new_id();
        record(&a, &new, 3);
        let lost = || LOST.to_string();
        assert_eq!(a.add(new.clone(), "Zed".into(), 1, Some(1), State::Working), Err(lost()));
        assert_eq!((a.update(&first, |_| panic!()), a.remove(&first), a.clear()), (Err(lost()), Err(lost()), Err(lost())));
        assert_eq!(b.clear(), Err(lost()));
        assert!(!list_path(a.dir()).exists() && a.entries == before);
        assert!(recording(a.dir(), &kept).exists() && recording(a.dir(), &new).exists());
        // Back, it's used as it is...
        std::fs::rename(&moved, list_path(a.dir())).unwrap();
        a.add(new.clone(), "Zed".into(), 1, Some(10), State::Done).unwrap();
        assert_eq!(ids(&a), [new.as_str(), &kept]);
        // ...and if it's not back by the next start, the recordings are listed.
        std::fs::remove_file(list_path(a.dir())).unwrap();
        drop(b);
        assert_eq!(again(a).entries.len(), 2);
    }

    #[test]
    fn without_a_known_limit_nothing_is_trimmed() {
        let (_t, s) = temp("no-limit");
        let line = |n: u64| Entry { id: format!("{n}-1"), time: n, ..Default::default() }.to_line() + "\n";
        std::fs::write(list_path(s.dir()), (1..=800).rev().map(line).collect::<String>()).unwrap();
        for n in 1..=800 {
            std::fs::write(recording(s.dir(), &format!("{n}-1")), "").unwrap();
        }
        let mut s = again(s);
        // As at a start where drawer.ini can't be read: its defaults say 200.
        let ini = s.dir().join("drawer.ini");
        std::fs::create_dir(&ini).unwrap();
        let add = |s: &mut Store| {
            let (id, cfg) = (s.new_id(), crate::settings::load_at(&ini));
            record(s, &id, 3);
            s.add(id, "Zed".into(), 1, cfg.dictation_limit(), State::Done).unwrap();
            let recordings = s.files().unwrap().iter().filter(|(_, what, _)| what == "wav").count();
            (s.entries.len(), recordings)
        };
        assert_eq!(add(&mut s), (801, 801));
        std::fs::remove_dir(&ini).unwrap();
        std::fs::write(&ini, "dictation_keep=1,000").unwrap();
        assert_eq!(add(&mut s), (802, 802));
        std::fs::write(&ini, "dictation_keep=1000").unwrap();
        assert_eq!(add(&mut s), (803, 803));
        std::fs::write(&ini, "dictation_keep=700").unwrap();
        assert_eq!(add(&mut s), (700, 700));
    }

    #[test]
    fn a_second_store_takes_nothing_from_the_first() {
        let (_t, mut a) = temp("two");
        let working = add(&mut a, 10);
        let id = a.new_id();
        record(&a, &id, 3);
        let half = a.dir().join("6-6.tmp");
        std::fs::write(&half, "being written").unwrap();
        let mut b = Store::open(a.dir().into()).unwrap(); // before the first adds it
        assert_eq!((ids(&b), &b.entries[0].state), (vec![working.as_str()], &State::Working));
        assert!(half.exists());
        a.add(id.clone(), "Zed".into(), 1500, Some(10), State::Working).unwrap();
        done(&mut b, &working);
        done(&mut a, &id);
        assert_eq!(read(a.dir()).unwrap(), a.entries);
        assert_eq!(ids(&a), [id.as_str(), &working]);
        // The first ends: a third isn't alone either, so it doesn't look.
        let cut_off = add(&mut a, 10);
        drop(a);
        assert_eq!(Store::open(b.dir().into()).unwrap().get(&cut_off).unwrap().state, State::Working);
        assert_eq!(again(b).get(&cut_off).unwrap().state, State::Failed(INTERRUPTED.into()));
    }

    /// By a build from before `in-use.lock`, say.
    #[test]
    fn a_recording_adopted_meanwhile_is_not_listed_twice() {
        let (_t, mut a) = temp("adopted");
        let id = a.new_id();
        record(&a, &id, 3);
        a.edit(|s| s.recover().map(|found| assert!(found))).unwrap();
        a.add(id.clone(), "Zed".into(), 1500, Some(10), State::Working).unwrap();
        let e = &a.entries[0];
        assert_eq!((a.entries.len(), e.app.as_str(), e.ms, &e.state), (1, "Zed", 1500, &State::Working));
        assert_eq!(read(a.dir()).unwrap(), a.entries);
        // One with a text by now keeps it.
        a.update(&id, |e| (e.raw, e.state) = ("hi".into(), State::Done)).unwrap();
        let before = a.entries.clone();
        a.add(id, "Zed".into(), 1, Some(10), State::Working).unwrap();
        assert_eq!((&a.entries, &read(a.dir()).unwrap()), (&before, &before));
    }

    #[test]
    fn a_recording_that_cannot_come_back_is_not_given_up() {
        let (_t, mut s) = temp("blocked");
        let (a, b) = (add(&mut s, 10), add(&mut s, 10));
        done(&mut s, &a);
        done(&mut s, &b);
        let (dir, gone) = (s.dir.clone(), aside(&s, &a));
        std::fs::rename(recording(&dir, &a), &gone).unwrap();
        let scanned = hold(&gone);
        // The list has it, so it can wait, and the others needn't.
        let s = again(s);
        assert!(s.entries.len() == 2 && gone.exists());
        drop(s);
        // No list: a new one without it would have it deleted next time.
        std::fs::remove_file(list_path(&dir)).unwrap();
        for _ in 0..2 {
            assert!(Store::open(dir.clone()).is_err());
            assert!(gone.exists() && !list_path(&dir).exists());
        }
        drop(scanned);
        let s = Store::open(dir.clone()).unwrap();
        assert!(s.get(&a).is_some() && s.get(&b).is_some());
        assert!(recording(&dir, &a).exists() && !gone.exists());
    }

    #[test]
    fn a_list_damaged_meanwhile_is_left_alone() {
        let (_t, mut s) = temp("damaged-meanwhile");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        let before = s.entries.clone();
        for bad in [&b"{\"id\":\n"[..], &[0xff], &[0; 9]] {
            std::fs::write(list_path(s.dir()), bad).unwrap();
            assert!(s.remove(&a).is_err() && s.clear().is_err() && s.update(&a, |e| e.text = "x".into()).is_err());
            assert_eq!((std::fs::read(list_path(s.dir())).unwrap(), &s.entries), (bad.to_vec(), &before));
            assert!(recording(s.dir(), &a).exists());
        }
    }

    #[test]
    fn a_damaged_list_is_left_alone() {
        let (_t, mut s) = temp("damaged");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        let good = std::fs::read_to_string(list_path(s.dir())).unwrap();
        let mut damaged = vec![format!("{good}{{\"id\":\n"), format!("{good}{good}")];
        // JSON still, but not what we write: of another type, or missing.
        let fields: Value = serde_json::from_str(&good).unwrap();
        for key in fields.as_object().unwrap().keys() {
            let mut line = fields.clone();
            for wrong in [Value::Null, json!(["x"]), json!(-1.5)] {
                line[key] = wrong;
                damaged.push(format!("{line}\n"));
            }
            line.as_object_mut().unwrap().remove(key);
            damaged.push(format!("{line}\n"));
        }
        for bad in damaged {
            std::fs::write(list_path(s.dir()), &bad).unwrap();
            assert!(read(s.dir()).is_err() && Store::open(s.dir().into()).is_err(), "{bad}");
            assert!(s.update(&a, |_| panic!()).is_err() && s.clear().is_err());
            assert_eq!(std::fs::read_to_string(list_path(s.dir())).unwrap(), bad);
            assert!(recording(s.dir(), &a).exists());
        }
    }

    #[test]
    fn a_removal_cut_off_is_finished_or_undone() {
        let (_t, mut s) = temp("cut-off");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        std::fs::rename(recording(s.dir(), &a), aside(&s, &a)).unwrap(); // the list still has it
        std::fs::write(aside(&s, "7-7"), "removed").unwrap(); // the list hasn't
        let before = s.entries.clone();
        let s = again(s);
        assert_eq!(s.entries, before);
        assert!(recording(s.dir(), &a).exists() && !aside(&s, &a).exists() && !aside(&s, "7-7").exists());
        // without a list, nothing is thrown away
        std::fs::rename(recording(s.dir(), &a), aside(&s, &a)).unwrap();
        std::fs::remove_file(list_path(s.dir())).unwrap();
        let s = again(s);
        assert_eq!(ids(&s), [a.as_str()]);
        assert!(recording(s.dir(), &a).exists());
    }

    #[test]
    fn ids_name_files_so_only_ours() {
        assert!(is_id("1766400000000-12"));
        for id in ["", "..", r"..\x", "a", "1.2", "1/2", &"1".repeat(41)] {
            assert!(!is_id(id), "{id}");
        }
        let good = Entry { id: "1-1".into(), ..Default::default() }.to_line();
        assert!(Entry::from_line(&good).is_some());
        assert!(Entry::from_line(&good.replace("1-1", r"..\\x")).is_none());
        assert!(Entry::from_line(&good.replace("done", "?")).is_none());
        assert!(Entry::from_line("junk").is_none());
    }
}
