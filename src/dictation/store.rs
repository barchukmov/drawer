//! What was dictated: a collection in `dictation\history.jsonl` next to the exe,
//! and beside it each one's recording, `<id>.wav`. `crate::collections` reads and
//! saves it; here is what an entry is, and what's dictation's own: what a crash
//! cut off is found again, and a removed recording waits as `<id>.gone` until
//! the list without it is saved. Only the tray writes here; the window reads the
//! list and asks the tray for changes. Two trays may still overlap for a moment,
//! one ending as the other starts, so only one that's alone looks for what was
//! cut off.

use super::wav;
use crate::collections::{self, is_id, Change, Collection, Names, Policy, Record, Refusal, Removal, Tx};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
    /// The user wants it kept: the limit and Clear leave it, and it doesn't
    /// count for the limit.
    pub kept: bool,
}

pub const INTERRUPTED: &str = "Drawer was closed before this finished";

impl Entry {
    /// Of a recording made just now. The id is from [`Collection::new_id`].
    pub fn new(id: String, app: String, ms: u64, state: State) -> Entry {
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        Entry { id, time, app, ms, state, ..Default::default() }
    }

    /// Of a recording that no entry has: Drawer was stopped between writing it
    /// and the list, or the list is gone. It can still be transcribed.
    fn found(id: String, recording: &Path, kept: bool) -> Entry {
        let time = id.split('-').next().and_then(|ms| ms.parse::<u64>().ok()).unwrap_or(0) / 1000;
        let ms = recording.metadata().map_or(0, |m| m.len().saturating_sub(44) * 1000 / (wav::RATE as u64 * 2));
        Entry { id, time, ms, state: State::Failed(INTERRUPTED.into()), kept, ..Default::default() }
    }

    fn untouched_since_found(&self) -> bool {
        self.state == State::Failed(INTERRUPTED.into()) && self.raw.is_empty() && self.text.is_empty()
    }
}

impl Record for Entry {
    fn id(&self) -> &str {
        &self.id
    }

    fn to_json(&self) -> Value {
        let (state, why) = match &self.state {
            State::Working => ("working", ""),
            State::Done => ("done", ""),
            State::Failed(e) => ("failed", e.as_str()),
            State::Cancelled => ("cancelled", ""),
        };
        let mut row = json!({"id": self.id, "time": self.time, "app": self.app, "ms": self.ms, "raw": self.raw, "text": self.text, "state": state, "error": why});
        // Rows have always been without it, and stay so byte for byte.
        if self.kept {
            row["kept"] = true.into();
        }
        row
    }

    /// Every build so far wrote all of these but `kept`, so one that's missing
    /// or isn't what it should be is damage.
    fn from_json(v: &Value, _: &Path) -> Option<Entry> {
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
        // A wrong one could be a recording the user wants, and would be trimmed.
        let kept = v.get("kept").map_or(Some(false), Value::as_bool)?;
        Some(Entry { id: s("id")?, time: n("time")?, app: s("app")?, ms: n("ms")?, raw: s("raw")?, text: s("text")?, state, kept })
    }
}

/// The dictations' rules.
pub struct Dictations;

pub type Store = Collection<Dictations>;

impl Policy for Dictations {
    type Record = Entry;

    const NAMES: Names = Names { one: "dictation", all: "the dictations" };
    const FILES: &'static [&'static str] = &["wav"];
    const REMOVAL: Removal = Removal::SetAside;
    const RECOVERS: bool = true;

    fn says(why: &Refusal) -> String {
        match why {
            // Unlike another collection's, its files make a new list.
            Refusal::Lost => "The list of dictations is gone (history.jsonl in Drawer's dictation folder), so nothing more is kept. Put it back, or restart Drawer to make a new one from the recordings.".into(),
            why => why.about(&Self::NAMES),
        }
    }

    fn stays(&self, e: &Entry) -> bool {
        e.kept
    }

    fn busy(&self, e: &Entry) -> bool {
        e.state == State::Working
    }

    /// What Drawer was in the middle of when it stopped: recordings come back
    /// into the list, and nothing is being transcribed any more. Only the list
    /// says which ones the user wants kept: without one it may be any of them,
    /// so all are, and none is trimmed.
    fn recover(&self, tx: &mut Tx<Self>) -> Result<(), Refusal> {
        remove_halves(tx.dir()).map_err(Refusal::File)?;
        let strays = tx.strays()?;
        let kept = !tx.has_list();
        for (id, what) in &strays {
            let found = Entry::found(id.clone(), &tx.file(id, what), kept);
            tx.insert_last(found)?;
        }
        if !strays.is_empty() {
            tx.sort_by_key(|e| Reverse(e.time));
        }
        let cut_off: Vec<String> = tx.entries().iter().filter(|e| self.busy(e)).map(|e| e.id.clone()).collect();
        cut_off.iter().try_for_each(|id| tx.update(id, |e| e.state = State::Failed(INTERRUPTED.into())))
    }
}

/// Recordings that weren't written to the end (`wav::write`). Only names we
/// make.
fn remove_halves(dir: &Path) -> io::Result<()> {
    for f in std::fs::read_dir(dir)? {
        let path = f?.path();
        if path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".tmp")).is_some_and(is_id) {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

impl Store {
    /// A new one, whose recording is there already, comes first; then the
    /// oldest past `keep` go. Without a `keep` all stay: how many the user
    /// wants isn't known.
    pub fn recorded(&mut self, new: Entry, keep: Option<usize>) -> Change<()> {
        self.edit(|tx| {
            // Another Drawer may have started, found the recording without an
            // entry and taken it for one that was cut off.
            match tx.get(&new.id).map(Entry::untouched_since_found) {
                None => tx.insert_first(new)?,
                Some(true) => tx.update(&new.id.clone(), |e| *e = Entry { kept: e.kept, ..new })?,
                Some(false) => {}
            }
            tx.trim(keep);
            Ok(())
        })
    }

    /// Whether the user wants it kept. Not any more, it goes with the next one
    /// that's recorded, if it's past the limit then.
    pub fn keep(&mut self, id: &str, kept: bool) -> Change<()> {
        self.update(id, |e| e.kept = kept)
    }

    /// To be transcribed again: what it has stays until that's done.
    pub fn again(&mut self, id: &str) -> Change<()> {
        self.edit(|tx| match tx.get(id) {
            Some(e) if e.state == State::Working => Err("It's being transcribed already.".into()),
            _ => tx.update(id, |e| e.state = State::Working),
        })
    }
}

pub fn dir() -> PathBuf {
    std::env::current_exe().map(|p| p.with_file_name("dictation")).unwrap_or_else(|_| "dictation".into())
}

pub fn recording(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.wav"))
}

/// The list as saved, to show it; empty if there's none yet.
pub fn read(dir: &Path) -> Result<Vec<Entry>, String> {
    collections::read::<Dictations>(dir).map(Option::unwrap_or_default).map_err(|why| Dictations::says(&why))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::storage::cut::{self, How};
    use crate::base::storage::Step;
    use crate::collections::{Cleared, Outcome};
    use std::fs::{self, File};

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn folder(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("drawer-test-dict-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn open(dir: &Path) -> Result<Store, Refusal> {
        Store::open(dir.into(), Dictations)
    }

    fn temp(name: &str) -> (Temp, Store) {
        let t = folder(name);
        let s = open(&t.0).unwrap();
        (t, s)
    }

    /// Starts Drawer again, once it ended.
    fn again(s: Store) -> Store {
        let dir = s.dir().to_path_buf();
        drop(s);
        open(&dir).unwrap()
    }

    fn list(dir: &Path) -> PathBuf {
        dir.join(Dictations::LIST)
    }

    fn record(s: &Store, id: &str, samples: usize) {
        wav::write(&recording(s.dir(), id), &vec![0; samples]).unwrap();
    }

    fn aside(s: &Store, id: &str) -> PathBuf {
        s.dir().join(format!("{id}.gone"))
    }

    /// What's in the folder, but for the locks.
    fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let all = fs::read_dir(dir).unwrap().map(|f| f.unwrap()).map(|f| (f.file_name().into_string().unwrap(), f.path()));
        let mut files: Vec<_> = all.filter(|(name, _)| !name.ends_with(".lock")).map(|(name, path)| (name, fs::read(path).unwrap())).collect();
        files.sort();
        files
    }

    /// Others can read it, but not rename or delete it.
    fn hold(path: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        File::options().read(true).share_mode(1).open(path).unwrap()
    }

    fn new(id: &str, state: State) -> Entry {
        Entry::new(id.into(), "Zed".into(), 1500, state)
    }

    fn add(s: &mut Store, keep: usize) -> String {
        let id = s.new_id();
        record(s, &id, 3);
        s.recorded(new(&id, State::Working), Some(keep)).outcome.whole().unwrap();
        id
    }

    fn ids(s: &Store) -> Vec<&str> {
        s.entries().iter().map(|e| e.id.as_str()).collect()
    }

    fn set(s: &mut Store, id: &str, f: impl FnOnce(&mut Entry)) -> Result<(), Refusal> {
        s.update(id, f).outcome.whole()
    }

    fn done(s: &mut Store, id: &str) {
        set(s, id, |e| e.state = State::Done).unwrap();
    }

    fn remove(s: &mut Store, id: &str) -> Result<(), Refusal> {
        s.remove(id).outcome.whole()
    }

    fn clear(s: &mut Store) -> Result<(), Refusal> {
        s.clear().outcome.whole().map(|_| ())
    }

    fn interrupted() -> State {
        State::Failed(INTERRUPTED.into())
    }

    // Rows as Drawer wrote them before this was a collection.
    const DONE: &str = r##"{"id":"1766400000004-9","time":1766400004,"app":"Zed","ms":1500,"raw":"um \"hi\"\nשלום","text":"Hi.\tשלום","state":"done","error":""}"##;
    const WORKING: &str = r##"{"id":"1766400000003-2","time":1766400003,"app":"Google Chrome","ms":61000,"raw":"old raw","text":"","state":"working","error":""}"##;
    const FAILED: &str = r##"{"id":"1766400000002-1","time":1766400002,"app":"","ms":450,"raw":"raw words","text":"","state":"failed","error":"Not cleaned up: no \"model\""}"##;
    const CANCELLED: &str = r##"{"id":"1766400000001-1","time":1766400001,"app":"Zed","ms":2000,"raw":"","text":"","state":"cancelled","error":""}"##;

    #[test]
    fn an_older_history_is_read_and_written_byte_for_byte() {
        let t = folder("older");
        let rows = [DONE, WORKING, FAILED, CANCELLED].map(|r| format!("{r}\n")).concat();
        fs::write(list(&t.0), &rows).unwrap();
        for (id, samples) in [("1766400000004-9", 3), ("1766400000003-2", 5), ("1766400000002-1", 7)] {
            fs::write(recording(&t.0, id), wav::bytes(&vec![-7; samples])).unwrap();
        }
        // One was being removed, and one is out of the list already.
        fs::write(t.0.join("1766400000001-1.gone"), wav::bytes(&[1, 2])).unwrap();
        fs::write(t.0.join("1766400000000-1.gone"), wav::bytes(&[3])).unwrap();
        fs::write(t.0.join("mine.wav"), "not ours").unwrap();
        let mut whole = files(&t.0);
        whole.retain(|(name, _)| name != "1766400000000-1.gone");
        whole.iter_mut().filter(|(name, _)| name == "1766400000001-1.gone").for_each(|(name, _)| *name = "1766400000001-1.wav".into());
        whole.sort();

        // The older build still runs, so what it works on isn't cut off.
        let older = File::options().write(true).create(true).truncate(false).open(t.0.join("in-use.lock")).unwrap();
        older.lock_shared().unwrap();
        let mut s = open(&t.0).unwrap();
        assert_eq!(files(&t.0), whole);
        assert_eq!(read(&t.0).unwrap(), s.entries());
        let states: Vec<_> = s.entries().iter().map(|e| e.state.clone()).collect();
        assert_eq!(states, [State::Done, State::Working, State::Failed("Not cleaned up: no \"model\"".into()), State::Cancelled]);
        let e = &s.entries()[0];
        assert_eq!((e.time, e.ms, e.raw.as_str(), e.text.as_str(), e.app.as_str()), (1766400004, 1500, "um \"hi\"\nשלום", "Hi.\tשלום", "Zed"));
        // Written again, with one row different and then the same.
        set(&mut s, "1766400000001-1", |e| e.raw = "x".into()).unwrap();
        assert_ne!(files(&t.0), whole);
        set(&mut s, "1766400000001-1", |e| e.raw.clear()).unwrap();
        assert_eq!(files(&t.0), whole);

        // It ended: only what it was working on changes, and only once.
        drop((older, s));
        let ended = rows.replace(r#""working","error":"""#, &format!(r#""failed","error":"{INTERRUPTED}""#));
        assert_ne!(ended, rows);
        whole.iter_mut().filter(|(name, _)| name == Dictations::LIST).for_each(|(_, text)| *text = ended.clone().into_bytes());
        for _ in 0..2 {
            open(&t.0).unwrap();
            assert_eq!(files(&t.0), whole);
        }
    }

    #[test]
    fn saved_and_read_back() {
        let (_t, mut s) = temp("saved");
        let (a, b) = (add(&mut s, 10), add(&mut s, 10));
        set(&mut s, &a, |e| (e.raw, e.text, e.state) = ("um \"hi\"\nשלום".into(), "Hi".into(), State::Done)).unwrap();
        set(&mut s, &b, |e| e.state = State::Failed("no \t model".into())).unwrap();
        assert_eq!(read(s.dir()).unwrap(), s.entries());
        assert_eq!(ids(&s), [b.as_str(), a.as_str()]);
        assert_eq!(open(s.dir()).unwrap().entries(), s.entries());
        assert!(matches!(set(&mut s, "0-0", |_| panic!()), Err(Refusal::Missing))); // gone meanwhile
    }

    #[test]
    fn a_cancelled_one_stays_cancelled() {
        let (_t, mut s) = temp("cancelled");
        let id = s.new_id();
        record(&s, &id, 3);
        s.recorded(new(&id, State::Cancelled), Some(10)).outcome.whole().unwrap();
        assert_eq!(read(s.dir()).unwrap(), s.entries());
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
        fs::write(s.dir().join("5-5.tmp"), "half").unwrap();
        let mine = ["mine.wav", "mine.tmp", "5-5.x.tmp"].map(|f| s.dir().join(f));
        mine.iter().for_each(|f| fs::write(f, "not ours").unwrap());
        let s = again(s);
        assert_eq!(ids(&s), [lost, a.as_str()]);
        assert!(s.entries().iter().all(|e| e.state == interrupted()));
        assert_eq!((s.entries()[0].ms, s.entries()[0].time), (1000, 4102444800));
        assert_eq!(read(s.dir()).unwrap(), s.entries()); // the window sees it too
        assert!(!s.dir().join("5-5.tmp").exists() && mine.iter().all(|f| f.exists()));
    }

    /// Wherever Drawer ends while it saves a new one, the recording is listed
    /// at the next start, once.
    #[test]
    fn a_recording_is_found_wherever_its_save_was_cut_off() {
        for step in [Step::Created, Step::HalfWritten, Step::Synced, Step::Renamed] {
            let (_t, mut s) = temp(&format!("cut-{step:?}"));
            let old = add(&mut s, 10);
            done(&mut s, &old);
            let id = s.new_id();
            record(&s, &id, 16000);
            cut::next(step, How::Kill);
            let add = std::panic::AssertUnwindSafe(|| drop(s.recorded(new(&id, State::Working), Some(10))));
            assert!(std::panic::catch_unwind(add).is_err());
            let mut s = again(s);
            for _ in 0..2 {
                let mut listed = ids(&s);
                listed.sort();
                let mut both = [old.as_str(), &id];
                both.sort();
                assert_eq!(listed, both, "{step:?}");
                assert_eq!((&s.get(&old).unwrap().state, &s.get(&id).unwrap().state), (&State::Done, &interrupted()));
                assert!(recording(s.dir(), &id).exists());
                s = again(s);
            }
        }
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

    fn keep(s: &mut Store, id: &str, kept: bool) {
        s.keep(id, kept).outcome.whole().unwrap();
    }

    #[test]
    fn kept_ones_outlive_the_limit_a_restart_and_a_clear() {
        let (_t, mut s) = temp("kept");
        let first = add(&mut s, 2);
        done(&mut s, &first);
        keep(&mut s, &first, true);
        for _ in 0..2 {
            let mut last = Vec::new();
            for _ in 0..3 {
                let id = add(&mut s, 2);
                done(&mut s, &id);
                last.insert(0, id);
            }
            // It doesn't take the place of one of the two.
            assert_eq!(ids(&s), [&last[0], &last[1], &first]);
            s = again(s);
            assert!(s.get(&first).unwrap().kept && recording(s.dir(), &first).exists());
            assert_eq!(s.entries(), read(s.dir()).unwrap());
        }
        let cleared = |gone, busy| Cleared { gone, kept: 1, busy, in_use: 0 };
        assert!(matches!(s.clear().outcome, Outcome::Committed(c) if c == cleared(2, 0)));
        assert!(matches!(s.clear().outcome, Outcome::Unchanged(c) if c == cleared(0, 0)));
        let working = add(&mut s, 2);
        assert!(matches!(s.clear().outcome, Outcome::Unchanged(c) if c == cleared(0, 1)));
        assert_eq!(ids(&s), [&working, &first]);
        assert!(recording(s.dir(), &first).exists());
        // Transcribed again, it's kept still.
        s.again(&first).outcome.whole().unwrap();
        s = again(s);
        assert!(s.get(&first).unwrap().kept && s.get(&first).unwrap().state == interrupted());

        // Not kept any more, it goes when the next one comes, as any other.
        keep(&mut s, &first, false);
        assert_eq!(ids(&s), [&working, &first]);
        let next = add(&mut s, 1);
        assert_eq!(ids(&s), [&next]);
        assert!(!recording(s.dir(), &first).exists());
    }

    /// Which ones were kept went with the list, and there may be more of them
    /// than the limit.
    #[test]
    fn without_the_list_no_recording_is_trimmed() {
        let (_t, mut s) = temp("kept-list-gone");
        let all: Vec<String> = (0..3).map(|_| add(&mut s, 10)).collect();
        all.iter().for_each(|id| done(&mut s, id));
        keep(&mut s, &all[0], true);
        fs::remove_file(list(s.dir())).unwrap();
        s = again(s);
        assert!(s.entries().len() == 3 && s.entries().iter().all(|e| e.kept));
        let new = add(&mut s, 1);
        done(&mut s, &new);
        // Also at the next start, when there's a list again.
        s = again(s);
        let newer = add(&mut s, 1);
        assert!(all.iter().all(|id| s.get(id).is_some_and(|e| e.kept) && recording(s.dir(), id).exists()));
        assert!(s.get(&new).is_none() && !s.get(&newer).unwrap().kept);
        // Beside a list, one without an entry was only cut off.
        let stray = "5-5";
        record(&s, stray, 3);
        s = again(s);
        assert!(!s.get(stray).unwrap().kept);
        add(&mut s, 1);
        assert!(!recording(s.dir(), stray).exists() && recording(s.dir(), &all[0]).exists());
    }

    #[test]
    fn a_kept_one_can_be_removed_and_one_in_use_is_told_apart() {
        let (_t, mut s) = temp("kept-remove");
        let all: Vec<String> = (0..3).map(|_| add(&mut s, 10)).collect();
        all.iter().for_each(|id| done(&mut s, id));
        keep(&mut s, &all[0], true);
        let playing = hold(&recording(s.dir(), &all[1]));
        let outcome = s.clear().outcome;
        assert!(matches!(outcome, Outcome::Partial(Cleared { gone: 1, kept: 1, busy: 0, in_use: 1 }, Refusal::SomeInUse(1))), "{outcome:?}");
        assert_eq!(ids(&s), [&all[1], &all[0]]);
        drop(playing);
        remove(&mut s, &all[0]).unwrap();
        assert!(!recording(s.dir(), &all[0]).exists());
        assert!(matches!(s.keep(&all[0], true).outcome, Outcome::Refused(Refusal::Missing)));
    }

    /// Only the rows that are kept say so.
    #[test]
    fn keep_is_the_only_change_to_an_older_list() {
        let t = folder("kept-older");
        let rows = [DONE, FAILED, CANCELLED].map(|r| format!("{r}\n")).concat();
        fs::write(list(&t.0), &rows).unwrap();
        let mut s = open(&t.0).unwrap();
        assert!(s.entries().iter().all(|e| !e.kept));
        keep(&mut s, "1766400000002-1", true);
        let kept = rows.replace(FAILED, &FAILED.replace('}', r#","kept":true}"#));
        assert_eq!(fs::read_to_string(list(&t.0)).unwrap(), kept);
        keep(&mut s, "1766400000002-1", true);
        assert_eq!(fs::read_to_string(list(&t.0)).unwrap(), kept);
        keep(&mut s, "1766400000002-1", false);
        assert_eq!(fs::read_to_string(list(&t.0)).unwrap(), rows);
        // Written out, the default is no other row.
        fs::write(list(&t.0), rows.replace(FAILED, &FAILED.replace('}', r#","kept":false}"#))).unwrap();
        keep(&mut s, "1766400000002-1", true);
        assert_eq!(fs::read_to_string(list(&t.0)).unwrap(), kept);
        for bad in ["null", "1", "\"true\""] {
            let damaged = kept.replace(r#""kept":true"#, &format!(r#""kept":{bad}"#));
            fs::write(list(&t.0), &damaged).unwrap();
            assert!(matches!(open(&t.0), Err(Refusal::Damaged(2))) && s.recorded(new("9-9", State::Done), Some(1)).outcome.whole().is_err());
            assert_eq!(fs::read_to_string(list(&t.0)).unwrap(), damaged);
        }
    }

    /// And their recordings neither.
    #[test]
    fn without_a_known_limit_nothing_is_trimmed() {
        let t = folder("no-limit");
        let row = |n: u64| Entry { id: format!("{n}-1"), time: n, ..Default::default() }.to_json().to_string() + "\n";
        fs::write(list(&t.0), (1..=300).rev().map(row).collect::<String>()).unwrap();
        for n in 1..=300 {
            fs::write(recording(&t.0, &format!("{n}-1")), "").unwrap();
        }
        let mut s = open(&t.0).unwrap();
        for (keep, left) in [(None, 301), (Some(1000), 302), (Some(250), 250)] {
            let id = s.new_id();
            record(&s, &id, 3);
            s.recorded(new(&id, State::Done), keep).outcome.whole().unwrap();
            assert_eq!((s.entries().len(), files(&t.0).len()), (left, left + 1), "{keep:?}");
        }
    }

    #[test]
    fn removed_only_when_the_recording_goes() {
        let (t, mut s) = temp("remove");
        let (a, b) = (add(&mut s, 10), add(&mut s, 10));
        assert!(matches!(remove(&mut s, &a), Err(Refusal::Busy)));
        done(&mut s, &a);
        let playing = hold(&recording(s.dir(), &a));
        assert!(matches!(remove(&mut s, &a), Err(Refusal::InUse)));
        assert!(matches!(clear(&mut s), Err(Refusal::SomeInUse(1))));
        assert_eq!(ids(&s), [b.as_str(), a.as_str()]);
        drop(playing);
        remove(&mut s, &a).unwrap();
        clear(&mut s).unwrap();
        assert_eq!(ids(&s), [b.as_str()]); // working still
        done(&mut s, &b);
        clear(&mut s).unwrap();
        assert!(s.entries().is_empty() && read(s.dir()).unwrap().is_empty());
        assert_eq!(files(&t.0), [(Dictations::LIST.to_string(), Vec::new())]);
    }

    #[test]
    fn transcribed_again_only_once_at_a_time() {
        let (_t, mut s) = temp("again");
        let a = add(&mut s, 10);
        assert!(matches!(s.again(&a).outcome, Outcome::Refused(Refusal::Rule(_))));
        set(&mut s, &a, |e| (e.text, e.state) = ("Old.".into(), State::Done)).unwrap();
        s.again(&a).outcome.whole().unwrap();
        assert_eq!((s.entries()[0].text.as_str(), &s.entries()[0].state), ("Old.", &State::Working));
        assert!(matches!(s.again("1-1").outcome, Outcome::Refused(Refusal::Missing)));
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let (_t, mut s) = temp("rollback");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        let before = s.entries().to_vec();
        let _held = hold(&list(s.dir())); // can be read, not replaced
        assert!(remove(&mut s, &a).is_err() && clear(&mut s).is_err());
        assert!(set(&mut s, &a, |e| e.text = "new".into()).is_err());
        let b = s.new_id();
        assert!(s.recorded(new(&b, State::Working), Some(1)).outcome.whole().is_err()); // it would push `a` out
        assert_eq!((s.entries(), read(s.dir()).unwrap()), (&before[..], before.clone()));
        assert!(recording(s.dir(), &a).exists() && !aside(&s, &a).exists());
    }

    #[test]
    fn edits_start_from_what_is_on_disk() {
        let (_t, mut a) = temp("fresh");
        let mut b = open(a.dir()).unwrap();
        let first = add(&mut a, 10);
        let second = "4102444800000-1";
        b.recorded(new(second, State::Done), Some(10)).outcome.whole().unwrap();
        set(&mut a, &first, |e| e.text = "x".into()).unwrap();
        assert_eq!(ids(&a), [second, &first]);
        assert_eq!(read(a.dir()).unwrap(), a.entries());
    }

    #[test]
    fn a_list_gone_while_drawer_runs_is_not_written_from_memory() {
        let (_t, mut a) = temp("gone-meanwhile");
        let first = add(&mut a, 10);
        done(&mut a, &first);
        let mut b = open(a.dir()).unwrap();
        remove(&mut b, &first).unwrap(); // which `a` hasn't heard of
        let kept = add(&mut b, 10);
        done(&mut b, &kept);
        let moved = a.dir().join("elsewhere");
        fs::rename(list(a.dir()), &moved).unwrap();
        let before = a.entries().to_vec();
        let id = a.new_id();
        record(&a, &id, 3);
        let changes = [a.recorded(new(&id, State::Working), Some(1)), a.update(&first, |_| panic!()), a.again(&first), a.remove(&first), a.clear().map(|_| ()), b.clear().map(|_| ())];
        for change in changes {
            assert!(matches!(change, Change { outcome: Outcome::Refused(Refusal::Lost), refresh: true }), "{change:?}");
        }
        assert!(!list(a.dir()).exists() && a.entries() == before);
        assert!(recording(a.dir(), &kept).exists() && recording(a.dir(), &id).exists());
        // Back, it's used as it is...
        fs::rename(&moved, list(a.dir())).unwrap();
        a.recorded(new(&id, State::Done), Some(10)).outcome.whole().unwrap();
        assert_eq!(ids(&a), [id.as_str(), &kept]);
        // ...and if it's not back by the next start, the recordings are listed.
        fs::remove_file(list(a.dir())).unwrap();
        drop(b);
        assert_eq!(again(a).entries().len(), 2);
    }

    #[test]
    fn a_second_store_takes_nothing_from_the_first() {
        let (_t, mut a) = temp("two");
        let working = add(&mut a, 10);
        let id = a.new_id();
        record(&a, &id, 3);
        let half = a.dir().join("6-6.tmp");
        fs::write(&half, "being written").unwrap();
        let mut b = open(a.dir()).unwrap(); // before the first adds it
        assert_eq!((ids(&b), &b.entries()[0].state), (vec![working.as_str()], &State::Working));
        assert!(half.exists());
        a.recorded(new(&id, State::Working), Some(10)).outcome.whole().unwrap();
        done(&mut b, &working);
        done(&mut a, &id);
        assert_eq!(read(a.dir()).unwrap(), a.entries());
        assert_eq!(ids(&a), [id.as_str(), &working]);
        // The first ends: a third isn't alone either, so it doesn't look.
        let cut_off = add(&mut a, 10);
        drop(a);
        assert_eq!(open(b.dir()).unwrap().get(&cut_off).unwrap().state, State::Working);
        assert_eq!(again(b).get(&cut_off).unwrap().state, interrupted());
    }

    /// By a build from before `in-use.lock`, say.
    #[test]
    fn a_recording_adopted_meanwhile_is_not_listed_twice() {
        let (_t, mut a) = temp("adopted");
        let id = a.new_id();
        record(&a, &id, 3);
        assert!(a.edit(|tx| Dictations.recover(tx)).outcome.saved());
        assert_eq!(a.entries()[0].state, interrupted());
        keep(&mut a, &id, true); // the user was quick
        a.recorded(new(&id, State::Working), Some(10)).outcome.whole().unwrap();
        let e = &a.entries()[0];
        assert_eq!((a.entries().len(), e.app.as_str(), e.ms, &e.state, e.kept), (1, "Zed", 1500, &State::Working, true));
        assert_eq!(read(a.dir()).unwrap(), a.entries());
        // One with a text by now keeps it.
        set(&mut a, &id, |e| (e.raw, e.state) = ("hi".into(), State::Done)).unwrap();
        let before = a.entries().to_vec();
        a.recorded(new(&id, State::Working), Some(10)).outcome.whole().unwrap();
        assert_eq!((a.entries(), read(a.dir()).unwrap()), (&before[..], before.clone()));
    }

    #[test]
    fn a_recording_that_cannot_come_back_is_not_given_up() {
        let (_t, mut s) = temp("blocked");
        let (a, b) = (add(&mut s, 10), add(&mut s, 10));
        done(&mut s, &a);
        done(&mut s, &b);
        let (dir, gone) = (s.dir().to_path_buf(), aside(&s, &a));
        fs::rename(recording(&dir, &a), &gone).unwrap();
        let scanned = hold(&gone);
        // The list has it, so it can wait, and the others needn't.
        let s = again(s);
        assert!(s.entries().len() == 2 && gone.exists());
        drop(s);
        // No list: a new one without it would have it deleted next time.
        fs::remove_file(list(&dir)).unwrap();
        for _ in 0..2 {
            assert!(open(&dir).is_err());
            assert!(gone.exists() && !list(&dir).exists());
        }
        drop(scanned);
        let s = open(&dir).unwrap();
        assert!(s.get(&a).is_some() && s.get(&b).is_some());
        assert!(recording(&dir, &a).exists() && !gone.exists());
    }

    #[test]
    fn a_list_damaged_meanwhile_is_left_alone() {
        let (_t, mut s) = temp("damaged-meanwhile");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        let before = s.entries().to_vec();
        for bad in [&b"{\"id\":\n"[..], &[0xff], &[0; 9]] {
            fs::write(list(s.dir()), bad).unwrap();
            assert!(remove(&mut s, &a).is_err() && clear(&mut s).is_err() && set(&mut s, &a, |e| e.text = "x".into()).is_err());
            assert_eq!((fs::read(list(s.dir())).unwrap(), s.entries()), (bad.to_vec(), &before[..]));
            assert!(recording(s.dir(), &a).exists());
        }
    }

    #[test]
    fn a_damaged_list_is_left_alone() {
        let (_t, mut s) = temp("damaged");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        let good = fs::read_to_string(list(s.dir())).unwrap();
        let mut damaged = vec![format!("{good}{{\"id\":\n"), format!("{good}{good}"), good.replace("\"done\"", "\"?\"")];
        // JSON still, but not what we write: of another type, or missing.
        let fields: Value = serde_json::from_str(&good).unwrap();
        assert_eq!(fields.as_object().unwrap().len(), 8);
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
            fs::write(list(s.dir()), &bad).unwrap();
            assert!(read(s.dir()).unwrap_err().starts_with("Could not read the dictations: line "), "{bad}");
            assert!(matches!(open(s.dir()), Err(Refusal::Damaged(_))), "{bad}");
            assert!(set(&mut s, &a, |_| panic!()).is_err() && clear(&mut s).is_err());
            assert_eq!(fs::read_to_string(list(s.dir())).unwrap(), bad);
            assert!(recording(s.dir(), &a).exists());
        }
    }

    #[test]
    fn a_removal_cut_off_is_finished_or_undone() {
        let (_t, mut s) = temp("cut-off");
        let a = add(&mut s, 10);
        done(&mut s, &a);
        fs::rename(recording(s.dir(), &a), aside(&s, &a)).unwrap(); // the list still has it
        fs::write(aside(&s, "7-7"), "removed").unwrap(); // the list hasn't
        let before = s.entries().to_vec();
        let s = again(s);
        assert_eq!(s.entries(), before);
        assert!(recording(s.dir(), &a).exists() && !aside(&s, &a).exists() && !aside(&s, "7-7").exists());
        // without a list, nothing is thrown away
        fs::rename(recording(s.dir(), &a), aside(&s, &a)).unwrap();
        fs::remove_file(list(s.dir())).unwrap();
        let s = again(s);
        assert_eq!(ids(&s), [a.as_str()]);
        assert!(recording(s.dir(), &a).exists());
    }
}
