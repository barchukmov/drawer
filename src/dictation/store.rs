//! What was dictated: a list in `dictation\history.jsonl` next to the exe,
//! newest first, and beside it each one's recording, `<id>.wav`. Only the
//! tray writes here; the window reads the list and asks the tray for changes.
//!
//! A removed recording is `<id>.gone` until the list without it is saved, so
//! a failed save or a crash in between loses nothing.

use super::wav;
use crate::base::storage;
use serde_json::{json, Value};
use std::collections::HashSet;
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

    fn from_line(line: &str) -> Option<Entry> {
        let v: Value = serde_json::from_str(line).ok()?;
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let n = |k: &str| v[k].as_u64().unwrap_or(0);
        let state = match v["state"].as_str()? {
            "working" => State::Working,
            "done" => State::Done,
            "failed" => State::Failed(s("error")),
            "cancelled" => State::Cancelled,
            _ => return None,
        };
        let id = s("id");
        is_id(&id).then(|| Entry { id, time: n("time"), app: s("app"), ms: n("ms"), raw: s("raw"), text: s("text"), state })
    }
}

/// The list as saved; empty if there's none yet.
pub fn read(dir: &Path) -> std::io::Result<Vec<Entry>> {
    storage::read(&list_path(dir))?.map_or(Ok(Vec::new()), |t| parse(&t))
}

/// One bad line fails all: the next save would drop it, and its text.
fn parse(text: &str) -> std::io::Result<Vec<Entry>> {
    let mut ids = HashSet::new();
    let bad = |i| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("line {} of history.jsonl is damaged. The files were left as they are.", i + 1));
    text.lines().enumerate().map(|(i, line)| Entry::from_line(line).filter(|e| ids.insert(e.id.clone())).ok_or_else(|| bad(i))).collect()
}

pub struct Store {
    dir: PathBuf,
    entries: Vec<Entry>,
    ids: u64,
}

impl Store {
    /// Fails if there's a list that can't be read, rather than start an
    /// empty one over it.
    pub fn open(dir: PathBuf) -> Result<Store, String> {
        std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        let failed = |e: std::io::Error| format!("Could not read the dictations: {e}");
        let list = storage::read(&list_path(&dir)).map_err(|e| failed(e.into()))?;
        let entries = parse(list.as_deref().unwrap_or_default()).map_err(failed)?;
        let mut s = Store { dir, entries, ids: 0 };
        s.settle_removed(list.is_some());
        if s.recover() {
            s.edit(|s| {
                s.recover();
                Ok(())
            })?;
        }
        Ok(s)
    }

    /// What Drawer was in the middle of when it stopped. Tells if anything
    /// was. Once done, there's nothing more to it.
    fn recover(&mut self) -> bool {
        let mut changed = self.adopt();
        for e in self.entries.iter_mut().filter(|e| e.state == State::Working) {
            e.state = State::Failed(INTERRUPTED.into());
            changed = true;
        }
        changed
    }

    /// Recordings being removed when Drawer stopped: back if the list still
    /// has them, or if there's no list to say; else they go now.
    fn settle_removed(&self, listed: bool) {
        for f in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".gone").filter(|id| is_id(id)) else { continue };
            if listed && self.get(id).is_none() {
                let _ = std::fs::remove_file(f.path());
            } else if !recording(&self.dir, id).exists() {
                let _ = std::fs::rename(f.path(), recording(&self.dir, id));
            }
        }
    }

    /// A recording no entry has: Drawer was stopped between writing it and
    /// the list. It comes back, to be transcribed. Only names we make.
    fn adopt(&mut self) -> bool {
        let mut found = false;
        for f in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            let Some((id, what)) = name.split_once('.').filter(|(id, _)| is_id(id)) else { continue };
            if what == "tmp" {
                let _ = std::fs::remove_file(f.path()); // half a recording
            } else if what == "wav" && self.get(id).is_none() {
                let time = id.split('-').next().and_then(|ms| ms.parse::<u64>().ok()).unwrap_or(0) / 1000;
                let ms = f.metadata().map_or(0, |m| m.len().saturating_sub(44) * 1000 / (wav::RATE as u64 * 2));
                self.entries.push(Entry { id: id.into(), time, ms, state: State::Failed(INTERRUPTED.into()), ..Default::default() });
                found = true;
            }
        }
        if found {
            self.entries.sort_by_key(|e| std::cmp::Reverse(e.time));
        }
        found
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

    /// `change` works on the list as it is on disk now, and is saved entirely
    /// or not at all. A list that's damaged meanwhile is left alone, as in
    /// `open`; if it's gone, ours is written again.
    fn edit(&mut self, change: impl FnOnce(&mut Store) -> Result<(), String>) -> Result<(), String> {
        let mut before = self.entries.clone();
        let saved = storage::edit(&list_path(&self.dir), |old| {
            if let Some(text) = old {
                self.entries = parse(text).map_err(|e| format!("Could not save the dictations: {e}"))?;
                before = self.entries.clone();
            }
            change(self)?;
            Ok(self.entries.iter().map(|e| e.to_line() + "\n").collect())
        });
        saved.map_err(|e| {
            self.entries = before;
            e.about("the dictations")
        })
    }

    /// A new one comes first; then the oldest past `keep` go.
    pub fn add(&mut self, id: String, app: String, ms: u64, keep: usize, state: State) -> Result<(), String> {
        let new = Entry { id, time: now().as_secs(), app, ms, state, ..Default::default() };
        let first = |s: &mut Store| {
            s.entries.insert(0, new);
            Ok(())
        };
        let mut n = 0;
        self.drop_where(first, |_| {
            n += 1;
            n > keep.max(1)
        })
    }

    /// Changes an entry, if it's still there.
    pub fn update(&mut self, id: &str, f: impl FnOnce(&mut Entry)) -> Result<(), String> {
        self.edit(|s| {
            if let Some(e) = s.entries.iter_mut().find(|e| e.id == id) {
                f(e);
            }
            Ok(())
        })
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
                    Err(err) => crate::log!("could not remove recording {}: {err}", e.id),
                }
                removed.last() != Some(&e.id)
            });
            Ok(())
        });
        for id in removed {
            let aside = dir.join(format!("{id}.gone"));
            let _ = if saved.is_ok() { std::fs::remove_file(aside) } else { std::fs::rename(aside, recording(&dir, &id)) };
        }
        saved
    }
}

/// Takes a recording out of the way, if it's there. Fails while it's in use.
fn set_aside(dir: &Path, id: &str) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(recording(dir, id), dir.join(format!("{id}.gone"))) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            // The window stops playing it first, which takes a moment.
            Err(_) if tries < 10 => std::thread::sleep(Duration::from_millis(20)),
            r => return r,
        }
        tries += 1;
    }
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

    fn add(s: &mut Store, keep: usize) -> String {
        let id = s.new_id();
        wav::write(&recording(s.dir(), &id), &[1, 2, 3]).unwrap();
        s.add(id.clone(), "Zed".into(), 1500, keep, State::Working).unwrap();
        id
    }

    fn ids(s: &Store) -> Vec<&str> {
        s.entries.iter().map(|e| e.id.as_str()).collect()
    }

    fn done(s: &mut Store, id: &str) {
        s.update(id, |e| e.state = State::Done).unwrap();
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
        s.update("0-0", |_| panic!()).unwrap(); // gone meanwhile
    }

    #[test]
    fn a_cancelled_one_stays_cancelled() {
        let (_t, mut s) = temp("cancelled");
        let id = s.new_id();
        wav::write(&recording(s.dir(), &id), &[1, 2, 3]).unwrap();
        s.add(id.clone(), "Zed".into(), 1500, 10, State::Cancelled).unwrap();
        assert_eq!(read(s.dir()).unwrap(), s.entries);
        let back = Store::open(s.dir().into()).unwrap();
        assert_eq!(back.get(&id).map(|e| &e.state), Some(&State::Cancelled));
        assert!(recording(s.dir(), &id).exists());
    }

    #[test]
    fn interrupted_ones_come_back_as_failed() {
        let (_t, mut s) = temp("interrupted");
        let a = add(&mut s, 10);
        let lost = "4102444800000-7"; // no entry; later than any
        wav::write(&recording(s.dir(), lost), &vec![0; 16000]).unwrap();
        std::fs::write(s.dir().join("5-5.tmp"), "half").unwrap();
        std::fs::write(s.dir().join("mine.wav"), "not ours").unwrap();
        let s = Store::open(s.dir().into()).unwrap();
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
        use std::os::windows::fs::OpenOptionsExt;
        let (_t, mut s) = temp("remove");
        let (a, b) = (add(&mut s, 10), add(&mut s, 10));
        assert!(s.remove(&a).is_err()); // working
        done(&mut s, &a);
        let playing = std::fs::OpenOptions::new().read(true).share_mode(1).open(recording(s.dir(), &a)).unwrap();
        assert!(s.remove(&a).is_err() && s.clear().is_err());
        assert_eq!(ids(&s), [b.as_str(), a.as_str()]);
        drop(playing);
        s.remove(&a).unwrap();
        s.clear().unwrap();
        assert_eq!(ids(&s), [b.as_str()]); // working still
        done(&mut s, &b);
        s.clear().unwrap();
        assert!(s.entries.is_empty() && read(s.dir()).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(s.dir()).unwrap().count(), 2); // the list and its lock alone
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let (_t, mut s) = temp("rollback");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        let before = s.entries.clone();
        std::fs::create_dir(s.dir().join("history.tmp")).unwrap(); // can't be written
        assert!(s.remove(&a).is_err() && s.clear().is_err());
        assert!(s.update(&a, |e| e.text = "new".into()).is_err());
        let b = s.new_id();
        assert!(s.add(b, "Zed".into(), 1, 1, State::Working).is_err()); // it would push `a` out
        assert_eq!((&s.entries, &read(s.dir()).unwrap()), (&before, &before));
        assert!(recording(s.dir(), &a).exists());
    }

    #[test]
    fn edits_start_from_what_is_on_disk() {
        let (_t, mut a) = temp("fresh");
        let mut b = Store::open(a.dir().into()).unwrap();
        let first = add(&mut a, 10);
        let second = "4102444800000-1".to_string();
        b.add(second.clone(), "Zed".into(), 1, 10, State::Done).unwrap();
        a.update(&first, |e| e.text = "x".into()).unwrap();
        assert_eq!(ids(&a), [second.as_str(), &first]);
        assert_eq!(read(a.dir()).unwrap(), a.entries);
        // the list lost while Drawer runs isn't an empty one
        std::fs::remove_file(list_path(a.dir())).unwrap();
        done(&mut a, &first);
        assert_eq!((ids(&a).len(), read(a.dir()).unwrap()), (2, a.entries.clone()));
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
        for bad in [format!("{good}{{\"id\":\n"), format!("{good}{good}")] {
            std::fs::write(list_path(s.dir()), &bad).unwrap();
            assert!(read(s.dir()).is_err() && Store::open(s.dir().into()).is_err());
            assert_eq!(std::fs::read_to_string(list_path(s.dir())).unwrap(), bad);
            assert!(recording(s.dir(), &a).exists());
        }
    }

    #[test]
    fn a_removal_cut_off_is_finished_or_undone() {
        let (_t, mut s) = temp("cut-off");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        let aside = |id: &str| s.dir().join(format!("{id}.gone"));
        std::fs::rename(recording(s.dir(), &a), aside(&a)).unwrap(); // the list still has it
        std::fs::write(aside("7-7"), "removed").unwrap(); // the list hasn't
        let back = Store::open(s.dir().into()).unwrap();
        assert_eq!(back.entries, s.entries);
        assert!(recording(s.dir(), &a).exists() && !aside(&a).exists() && !aside("7-7").exists());
        // without a list, nothing is thrown away
        std::fs::rename(recording(s.dir(), &a), aside(&a)).unwrap();
        std::fs::remove_file(list_path(s.dir())).unwrap();
        assert_eq!(ids(&Store::open(s.dir().into()).unwrap()), [a.as_str()]);
        assert!(recording(s.dir(), &a).exists());
    }

    #[test]
    fn ids_name_files_so_only_ours() {
        assert!(is_id("1766400000000-12"));
        for id in ["", "..", r"..\x", "a", "1.2", "1/2", &"1".repeat(41)] {
            assert!(!is_id(id), "{id}");
        }
        assert!(Entry::from_line(r#"{"id":"..\\x","state":"done"}"#).is_none());
        assert!(Entry::from_line(r#"{"id":"1-1","state":"?"}"#).is_none());
        assert!(Entry::from_line("junk").is_none());
    }
}
