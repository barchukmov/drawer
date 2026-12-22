//! What was dictated: a list in `dictation\history.jsonl` next to the exe,
//! newest first, and beside it each one's recording, `<id>.wav`. Only the
//! tray writes here; the window reads the list and asks the tray for changes.

use super::wav;
use serde_json::{json, Value};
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
            _ => return None,
        };
        let id = s("id");
        is_id(&id).then(|| Entry { id, time: n("time"), app: s("app"), ms: n("ms"), raw: s("raw"), text: s("text"), state })
    }
}

/// The list as saved; empty if there's none yet.
pub fn read(dir: &Path) -> std::io::Result<Vec<Entry>> {
    match std::fs::read_to_string(list_path(dir)) {
        Ok(t) => Ok(t.lines().filter_map(Entry::from_line).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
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
        let entries = read(&dir).map_err(|e| format!("Could not read the dictations: {e}"))?;
        let mut s = Store { dir, entries, ids: 0 };
        let mut changed = s.adopt();
        for e in s.entries.iter_mut().filter(|e| e.state == State::Working) {
            e.state = State::Failed(INTERRUPTED.into());
            changed = true;
        }
        if changed {
            s.save()?;
        }
        Ok(s)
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
        self.ids += 1;
        format!("{}-{}", now().as_millis(), self.ids)
    }

    fn save(&self) -> Result<(), String> {
        let failed = |e| format!("Could not save the dictations: {e}");
        let text: String = self.entries.iter().map(|e| e.to_line() + "\n").collect();
        // Renamed into place, so the window never reads half a list.
        let tmp = self.dir.join("history.tmp");
        std::fs::write(&tmp, text).map_err(failed)?;
        let mut tries = 0;
        loop {
            match std::fs::rename(&tmp, list_path(&self.dir)) {
                Ok(()) => return Ok(()),
                Err(e) if tries == 10 => return Err(failed(e)),
                // The window may be reading it just now.
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
            tries += 1;
        }
    }

    /// A new one comes first; then the oldest past `keep` go.
    pub fn add(&mut self, id: String, app: String, ms: u64, keep: usize) -> Result<(), String> {
        self.entries.insert(0, Entry { id, time: now().as_secs(), app, ms, state: State::Working, ..Default::default() });
        let mut n = 0;
        self.drop_where(|_| {
            n += 1;
            n > keep.max(1)
        })
    }

    /// Changes an entry, if it's still there.
    pub fn update(&mut self, id: &str, f: impl FnOnce(&mut Entry)) -> Result<(), String> {
        let Some(e) = self.entries.iter_mut().find(|e| e.id == id) else { return Ok(()) };
        f(e);
        self.save()
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        if self.get(id).is_some_and(|e| e.state == State::Working) {
            return Err("it's being transcribed".into());
        }
        self.drop_where(|e| e.id == id)?;
        // Playing, say. Gone from the list alone, it would come back.
        if self.get(id).is_some() { Err("its recording is in use".into()) } else { Ok(()) }
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.drop_where(|_| true)?;
        if self.entries.iter().all(|e| e.state == State::Working) { Ok(()) } else { Err("a recording is in use".into()) }
    }

    /// An entry goes with its recording; it stays while that can't be
    /// deleted, or is being transcribed.
    fn drop_where(&mut self, mut gone: impl FnMut(&Entry) -> bool) -> Result<(), String> {
        let dir = self.dir.clone();
        self.entries.retain(|e| {
            if !gone(e) || e.state == State::Working {
                return true;
            }
            match std::fs::remove_file(recording(&dir, &e.id)) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    crate::log!("could not delete recording {}: {err}", e.id);
                    true
                }
                _ => false,
            }
        });
        self.save()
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
        s.add(id.clone(), "Zed".into(), 1500, keep).unwrap();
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
        assert_eq!(std::fs::read_dir(s.dir()).unwrap().count(), 1); // the list alone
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
