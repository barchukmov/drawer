//! Three collections that are nothing but an entry type and rules, as a
//! feature's would be, and what must hold whatever is cut off, damaged or taken
//! away.

use super::*;
use crate::base::messages::{Request, MAX_WAITING};
use crate::base::storage::{cut, Step};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub id: String,
    pub text: String,
    pub kept: bool,
    pub busy: bool,
}

impl Note {
    pub fn new(id: &str, text: &str) -> Note {
        Note { id: id.into(), text: text.into(), kept: false, busy: false }
    }
}

impl Record for Note {
    fn id(&self) -> &str {
        &self.id
    }
    fn to_json(&self) -> Value {
        json!({"id": self.id, "text": self.text, "kept": self.kept, "busy": self.busy})
    }
    fn from_json(v: &Value, _: &Path) -> Option<Note> {
        Some(Note { id: v["id"].as_str()?.into(), text: v["text"].as_str()?.into(), kept: v["kept"].as_bool()?, busy: v["busy"].as_bool()? })
    }
}

/// As the clipboard's.
struct Notes;

impl Policy for Notes {
    type Record = Note;
    const NAMES: Names = Names { one: "note", all: "the notes" };
    const FILES: &'static [&'static str] = &["txt", "view.png"];
    fn stays(&self, n: &Note) -> bool {
        n.kept
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
enum Do {
    Show,
    Remove,
    Clear,
}

impl Handles for Notes {
    type Verb = Do;
    fn about(what: Do) -> About {
        if what == Do::Clear { About::All } else { About::Entry }
    }
    fn run(c: &mut Collection<Self>, what: Do, id: &str) -> Change<()> {
        match what {
            Do::Show if c.get(id).is_some() => Change::none(()),
            Do::Show => Change::refused(Refusal::Missing),
            Do::Remove => c.remove(id),
            Do::Clear => c.clear().map(|_| ()),
        }
    }
}

/// As dictation's.
struct Tapes;

impl Policy for Tapes {
    type Record = Note;
    const NAMES: Names = Names { one: "tape", all: "the tapes" };
    const FILES: &'static [&'static str] = &["wav"];
    const REMOVAL: Removal = Removal::SetAside;
    const RECOVERS: bool = true;
    fn busy(&self, n: &Note) -> bool {
        n.busy
    }
    fn recover(&self, tx: &mut Tx<Self>) -> Result<(), Refusal> {
        for (id, _) in tx.strays()? {
            tx.insert_last(Note::new(&id, "found"))?;
        }
        let cut_off: Vec<_> = tx.entries().iter().filter(|n| n.busy).map(|n| n.id.clone()).collect();
        cut_off.iter().try_for_each(|id| tx.update(id, |n| n.busy = false))
    }
}

/// The same with more than one file, all of which must go.
struct Reels;

impl Policy for Reels {
    type Record = Note;
    const NAMES: Names = Names { one: "reel", all: "the reels" };
    const FILES: &'static [&'static str] = &["wav", "txt"];
    const REMOVAL: Removal = Removal::SetAside;
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp(name: &str) -> Temp {
    let dir = std::env::temp_dir().join(format!("drawer-test-collections-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    Temp(dir)
}

fn open<P: Policy>(t: &Temp, policy: P) -> Collection<P> {
    Collection::open(t.0.clone(), policy).unwrap()
}

fn list(dir: &Path) -> PathBuf {
    dir.join("history.jsonl")
}

/// What's in the folder, but for the locks.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).filter(|n| !n.ends_with(".lock")).collect();
    names.sort();
    names
}

/// Others can read it, but not replace, rename or delete it.
fn hold(path: &Path) -> File {
    use std::os::windows::fs::OpenOptionsExt;
    File::options().read(true).share_mode(1).open(path).unwrap()
}

fn texts<P: Policy<Record = Note>>(c: &Collection<P>) -> Vec<&str> {
    c.entries().iter().map(|n| n.text.as_str()).collect()
}

/// An entry with all the files it can have.
fn add_full<P: Policy<Record = Note>>(c: &mut Collection<P>, text: &str, keep: Option<usize>) -> Change<String> {
    c.edit(|tx| {
        let id = tx.new_id();
        for what in P::FILES {
            tx.write_file(&id, what, text.as_bytes())?;
        }
        tx.insert_first(Note::new(&id, text))?;
        tx.trim(keep);
        Ok(id)
    })
}

fn added<P: Policy<Record = Note>>(c: &mut Collection<P>, text: &str) -> String {
    let Change { outcome: Outcome::Committed(id), refresh: true } = add_full(c, text, None) else { panic!("not saved") };
    id
}

/// The list, memory and files agree, and each listed entry has its files whole.
fn whole<P: Policy<Record = Note>>(c: &Collection<P>, texts_now: &[&str]) {
    assert_eq!(texts(c), texts_now);
    assert_eq!(read::<P>(c.dir()).unwrap().unwrap(), c.entries());
    for n in c.entries() {
        for what in P::FILES {
            assert_eq!(fs::read_to_string(files::path(c.dir(), &n.id, what)).unwrap(), n.text, "{what}");
        }
    }
}

const STEPS: [Step; 4] = [Step::Created, Step::HalfWritten, Step::Synced, Step::Renamed];

/// As if the process ended at `step` of what `f` saves.
fn killed(step: Step, f: impl FnOnce()) {
    cut::next(step, cut::How::Kill);
    assert!(catch_unwind(AssertUnwindSafe(f)).is_err(), "wasn't cut off at {step:?}");
}

#[test]
fn saved_and_read_back() {
    let t = temp("saved");
    let mut c = open(&t, Notes);
    assert!(read::<Notes>(&t.0).unwrap().is_none() && !list(&t.0).exists()); // opening writes nothing
    let (a, _b) = (added(&mut c, "a"), added(&mut c, "b"));
    assert!(matches!(c.update(&a, |n| n.kept = true).outcome, Outcome::Committed(())));
    whole(&c, &["b", "a"]);
    c.edit(|tx| tx.to_front(&a)).outcome.whole().unwrap();
    whole(&c, &["a", "b"]);
    assert_eq!(open(&t, Notes).entries(), c.entries());
    // Nothing to save, nothing to show.
    let before = fs::metadata(list(&t.0)).unwrap().modified().unwrap();
    let same = c.update(&a, |_| ());
    assert!(matches!(same, Change { outcome: Outcome::Unchanged(()), refresh: false }));
    assert_eq!(fs::metadata(list(&t.0)).unwrap().modified().unwrap(), before);
}

#[test]
fn what_is_added_is_whole_or_not_there_wherever_it_is_cut_off() {
    for step in STEPS {
        let t = temp(&format!("add-{step:?}"));
        let mut c = open(&t, Notes);
        added(&mut c, "a");
        killed(step, || drop(add_full(&mut c, "b", Some(1))));
        drop(c);
        // The old list, or the new one: never something in between.
        let mut c = open(&t, Notes);
        whole(&c, if step == Step::Renamed { &["b"] } else { &["a"] });
        added(&mut c, "c"); // and what was left doesn't get in the way
        whole(&c, if step == Step::Renamed { &["c", "b"] } else { &["c", "a"] });
    }
}

#[test]
fn a_removal_cut_off_is_finished_or_undone() {
    fn check<P: Policy<Record = Note>>(name: &str, policy: fn() -> P) {
        for step in STEPS {
            let t = temp(&format!("{name}-{step:?}"));
            let mut c = open(&t, policy());
            let (a, _) = (added(&mut c, "a"), added(&mut c, "b"));
            killed(step, || drop(c.remove(&a)));
            drop(c);
            for _ in 0..2 {
                let c = open(&t, policy());
                whole(&c, if step == Step::Renamed { &["b"] } else { &["b", "a"] });
                assert!(!names(&t.0).iter().any(|n| n.ends_with(".gone")), "{step:?}");
                if step == Step::Renamed && P::REMOVAL == Removal::SetAside {
                    assert!(!names(&t.0).iter().any(|n| n.starts_with(&a)));
                }
            }
        }
    }
    check("notes", || Notes);
    check("tapes", || Tapes);
    check("reels", || Reels);
}

#[test]
fn a_failed_save_changes_nothing() {
    fn check<P: Policy<Record = Note>>(name: &str, policy: fn() -> P) {
        for step in STEPS {
            let t = temp(&format!("fail-{name}-{step:?}"));
            let mut c = open(&t, policy());
            let a = added(&mut c, "a");
            let (files, entries) = (names(&t.0), c.entries().to_vec());
            if step == Step::Renamed {
                // It says no, but the list is the new one: that decides, so the
                // files are the new entry's.
                cut::next(step, cut::How::Error);
                let change = add_full(&mut c, "b", Some(1));
                assert!(matches!(change, Change { outcome: Outcome::Committed(_), refresh: true }));
                whole(&c, &["b"]);
                assert_eq!(names(&t.0).len(), 1 + P::FILES.len());
                continue;
            }
            let mut failed = |f: &dyn Fn(&mut Collection<P>) -> Change<()>| {
                cut::next(step, cut::How::Error);
                let change = f(&mut c);
                assert!(matches!(change, Change { outcome: Outcome::Refused(Refusal::List(_)), refresh: false }), "{change:?}");
                whole(&c, &["a"]);
                assert_eq!((names(&t.0), c.entries()), (files.clone(), &entries[..]), "{step:?}");
            };
            failed(&|c| add_full(c, "b", Some(1)).map(|_| ())); // it would push `a` out
            failed(&|c| c.update(&a, |n| n.text = "x".into()));
            failed(&|c| c.remove(&a));
            failed(&|c| c.clear().map(|_| ()));
        }
        // The system's own no.
        let t = temp(&format!("held-{name}"));
        let mut c = open(&t, policy());
        let a = added(&mut c, "a");
        let before = names(&t.0);
        let held = hold(&list(&t.0));
        assert!(!c.remove(&a).outcome.saved() && !add_full(&mut c, "b", Some(1)).outcome.saved());
        assert_eq!(names(&t.0), before);
        whole(&c, &["a"]);
        drop(held);
        assert!(c.remove(&a).outcome.saved());
        assert_eq!(names(&t.0), ["history.jsonl"]);
    }
    check("notes", || Notes);
    check("tapes", || Tapes);
    check("reels", || Reels);
}

/// The first list ever: there's none to say whose the files are.
#[test]
fn a_first_save_that_fails_leaves_no_files() {
    let t = temp("first");
    let mut c = open(&t, Notes);
    cut::next(Step::Synced, cut::How::Error);
    assert!(!add_full(&mut c, "a", None).outcome.saved());
    assert_eq!(names(&t.0), [""; 0]);
    added(&mut c, "a");
    whole(&c, &["a"]);
}

#[test]
fn a_refused_change_leaves_all_as_it_was() {
    let t = temp("refused");
    let mut c = open(&t, Tapes);
    let (a, b) = (added(&mut c, "a"), added(&mut c, "b"));
    let before = names(&t.0);
    let change = c.edit(|tx| {
        tx.remove(&a)?;
        assert!(!tx.file(&a, "wav").exists());
        tx.update(&b, |n| n.text = "x".into())?;
        let id = tx.new_id();
        tx.write_file(&id, "wav", b"new")?;
        Err::<(), _>("Not that.".into())
    });
    let Change { outcome: Outcome::Refused(why), refresh: false } = change else { panic!() };
    assert_eq!(why.about(&Tapes::NAMES), "Not that.");
    assert_eq!(names(&t.0), before);
    whole(&c, &["b", "a"]);
    assert!(matches!(c.remove("1-1").outcome, Outcome::Refused(Refusal::Missing)));
    // An id stays what it is, and names one entry.
    assert!(!c.update(&a, |n| n.id = "1-1".into()).outcome.saved());
    assert!(!c.add(Note::new(&a, "twice"), None).outcome.saved() && !c.add(Note::new(r"..\x", ""), None).outcome.saved());
    whole(&c, &["b", "a"]);
}

/// Files are the entry's by its id: no others are written over or deleted.
#[test]
fn never_another_entrys_files() {
    let t = temp("others");
    let mut c = open(&t, Notes);
    let (a, b) = (added(&mut c, "a"), added(&mut c, "b"));
    for f in [format!("{a}.bak"), format!("{a}.txt.bak"), format!("{a}-1.txt"), "7-7.txt".into(), "mine.txt".into()] {
        fs::write(t.0.join(f), "not ours").unwrap();
    }
    let before = names(&t.0);
    let change = c.edit(|tx| {
        // Committed, even if it's taken out just now.
        assert!(tx.write_file(&b, "txt", b"over").is_err());
        tx.remove(&b)?;
        assert!(tx.write_file(&b, "txt", b"over").is_err());
        // There without an entry.
        assert!(tx.write_file("7-7", "txt", b"over").is_err());
        assert!(tx.write_file("8-8", "exe", b"").is_err() && tx.write_file(r"..\8", "txt", b"").is_err());
        Err::<(), _>("no".into())
    });
    assert!(!change.outcome.saved());
    whole(&c, &["b", "a"]);
    assert_eq!((names(&t.0), fs::read(t.0.join("7-7.txt")).unwrap()), (before.clone(), b"not ours".to_vec()));
    c.remove(&a).outcome.whole().unwrap();
    let gone = [format!("{a}.txt"), format!("{a}.view.png")];
    assert_eq!(names(&t.0), before.into_iter().filter(|n| !gone.contains(n)).collect::<Vec<_>>());
    // Taken out and put back in one change, it has them still.
    c.edit(|tx| tx.remove(&b).and_then(|n| tx.insert_first(n))).outcome.whole().unwrap();
    whole(&c, &["b"]);
    // One written for an entry that wasn't added after all.
    let n = names(&t.0).len();
    c.edit(|tx| tx.write_file("9-9", "txt", b"").and_then(|_| tx.update(&b, |n| n.kept = true))).outcome.whole().unwrap();
    assert_eq!(names(&t.0).len(), n);
}

/// At the moment the list is replaced, the files are all still there.
#[test]
fn files_go_after_the_list_is_saved() {
    let t = temp("order");
    let mut c = open(&t, Notes);
    let a = added(&mut c, "a");
    killed(Step::Renamed, || drop(c.remove(&a)));
    assert!(read::<Notes>(&t.0).unwrap().unwrap().is_empty());
    assert!(t.0.join(format!("{a}.txt")).exists() && t.0.join(format!("{a}.view.png")).exists());
    drop(c);
    let t = temp("order-aside");
    let mut c = open(&t, Tapes);
    let a = added(&mut c, "a");
    killed(Step::Renamed, || drop(c.remove(&a)));
    assert_eq!(fs::read(t.0.join(format!("{a}.gone"))).unwrap(), b"a");
}

#[test]
fn a_file_in_use_keeps_its_entry_or_goes_later() {
    // Set aside first: the entry stays.
    let t = temp("in-use");
    let mut c = open(&t, Reels);
    let (a, b) = (added(&mut c, "a"), added(&mut c, "b"));
    let playing = hold(&t.0.join(format!("{a}.txt"))); // its second file
    assert!(matches!(c.remove(&a), Change { outcome: Outcome::Refused(Refusal::InUse), refresh: false }));
    whole(&c, &["b", "a"]);
    // The rest of a clear is done and shown, and the user hears of it.
    let change = c.clear();
    assert!(matches!(change, Change { outcome: Outcome::Partial(Cleared { gone: 1, kept: 0, busy: 0, in_use: 1 }, Refusal::SomeInUse(1)), refresh: true }));
    whole(&c, &["a"]);
    assert!(!names(&t.0).iter().any(|n| n.starts_with(&b)));
    // None of it is done: that's no change.
    assert!(matches!(c.clear(), Change { outcome: Outcome::Refused(Refusal::SomeInUse(1)), refresh: false }));
    // Trimming can wait, and isn't the user's problem.
    let change = add_full(&mut c, "c", Some(1));
    assert!(matches!(change.outcome, Outcome::Committed(_)));
    whole(&c, &["c", "a"]);
    drop(playing);
    assert_eq!(c.edit(|tx| Ok(tx.trim(Some(1)))).outcome.whole().unwrap(), 1);
    whole(&c, &["c"]);

    // After the save: the entry goes, and the file once it can.
    let t = temp("in-use-after");
    let mut c = open(&t, Notes);
    let a = added(&mut c, "a");
    let open_in = hold(&t.0.join(format!("{a}.txt")));
    assert!(matches!(c.remove(&a).outcome, Outcome::Committed(())));
    assert_eq!(names(&t.0), [format!("{a}.txt"), "history.jsonl".into()]);
    drop(open_in);
    added(&mut c, "b");
    assert!(!t.0.join(format!("{a}.txt")).exists());
    whole(&c, &["b"]);
}

/// Dictation's way out of a crash, with only what the engine gives it.
#[test]
fn what_was_set_aside_comes_back_without_a_list_to_say() {
    let t = temp("no-list");
    let mut c = open(&t, Tapes);
    let (a, _) = (added(&mut c, "a"), added(&mut c, "b"));
    drop(c);
    let (wav, gone) = (t.0.join(format!("{a}.wav")), t.0.join(format!("{a}.gone")));
    fs::rename(&wav, &gone).unwrap();
    fs::remove_file(list(&t.0)).unwrap();
    // It can't come back, so no list is begun: with that, it would be deleted.
    let scanned = hold(&gone);
    for _ in 0..2 {
        assert!(matches!(Collection::open(t.0.clone(), Tapes), Err(Refusal::File(_))));
        assert!(gone.exists() && !list(&t.0).exists());
    }
    drop(scanned);
    let c = open(&t, Tapes);
    assert_eq!((texts(&c), wav.exists(), gone.exists()), (vec!["found", "found"], true, false));
    drop(c);
    // With a list, it can wait: the others needn't.
    fs::rename(&wav, &gone).unwrap();
    let scanned = hold(&gone);
    let c = open(&t, Tapes);
    assert!(c.entries().len() == 2 && gone.exists());
    drop((c, scanned));
    drop(open(&t, Tapes));
    assert!(wav.exists() && !gone.exists());
    // One written again meanwhile isn't replaced, nor in the way of a removal.
    fs::write(&gone, "older").unwrap();
    let mut c = open(&t, Tapes);
    assert_eq!((fs::read(&wav).unwrap(), fs::read(&gone).unwrap()), (b"a".to_vec(), b"older".to_vec()));
    c.remove(&a).outcome.whole().unwrap();
    assert!(!wav.exists() && !gone.exists());
}

#[test]
fn a_damaged_list_is_left_alone() {
    let t = temp("damaged");
    let mut c = open(&t, Notes);
    let a = added(&mut c, "a");
    added(&mut c, "b");
    let before = c.entries().to_vec();
    let files = names(&t.0);
    let good = fs::read(list(&t.0)).unwrap();
    let twice = [good.as_slice(), &good].concat();
    let half = &good[..good.len() - 10]; // of the second row
    for (bad, line) in [(half, Some(2)), (&twice, Some(3)), (&[0; 9], Some(1)), (b"\n", Some(1)), (&[0xff], None)] {
        fs::write(list(&t.0), bad).unwrap();
        let check = |why: &Refusal| match line {
            Some(n) => matches!(why, Refusal::Damaged(l) if *l == n),
            None => matches!(why, Refusal::List(_)), // not text
        };
        for change in [c.remove(&a), c.clear().map(|_| ()), c.update(&a, |_| panic!()), c.add(Note::new("1-1", ""), Some(1))] {
            assert!(change.refresh && change.outcome.problem().is_some_and(check), "{change:?}");
        }
        assert!(check(&c.reload().unwrap_err()) && check(&read::<Notes>(&t.0).unwrap_err()));
        assert!(Collection::open(t.0.clone(), Notes).is_err_and(|why| check(&why)));
        assert_eq!((fs::read(list(&t.0)).unwrap(), names(&t.0), c.entries()), (bad.to_vec(), files.clone(), &before[..]));
    }
    fs::write(list(&t.0), good).unwrap();
    c.remove(&a).outcome.whole().unwrap();
    whole(&c, &["b"]);
}

#[test]
fn a_list_gone_meanwhile_is_not_begun_again() {
    let t = temp("gone");
    let mut opened_before = open(&t, Notes);
    let mut c = open(&t, Notes);
    let a = added(&mut c, "a");
    assert!(opened_before.remove("1-1").refresh); // now it saw the list, but saved none
    let mut opened_after = open(&t, Notes);
    let moved = t.0.join("elsewhere");
    fs::rename(list(&t.0), &moved).unwrap();
    let files = names(&t.0);
    for c in [&mut opened_before, &mut c, &mut opened_after] {
        for change in [c.remove(&a), c.clear().map(|_| ()), add_full(c, "new", Some(1)).map(|_| ())] {
            assert!(matches!(change, Change { outcome: Outcome::Refused(Refusal::Lost), refresh: true }));
        }
        assert!(matches!(c.reload(), Err(Refusal::Lost)));
        assert_eq!((texts(c), names(&t.0)), (vec!["a"], files.clone()));
    }
    // Back, it's used as it is; not back by the next start, a new one begins,
    // and what the old one had is left.
    fs::rename(&moved, list(&t.0)).unwrap();
    added(&mut c, "b");
    whole(&c, &["b", "a"]);
    fs::remove_file(list(&t.0)).unwrap();
    let mut c = open(&t, Notes);
    added(&mut c, "c");
    whole(&c, &["c"]);
    assert!(t.0.join(format!("{a}.txt")).exists());
}

/// Seen, though it could never be read.
#[test]
fn a_list_that_could_not_be_read_was_there() {
    let t = temp("seen");
    let mut c = open(&t, Notes);
    for bad in [&[0xff][..], b"{"] {
        fs::write(list(&t.0), bad).unwrap();
        assert!(!c.add(Note::new("1-1", ""), None).outcome.saved());
        fs::remove_file(list(&t.0)).unwrap();
        assert!(matches!(c.add(Note::new("1-1", ""), None).outcome, Outcome::Refused(Refusal::Lost)));
        c = open(&t, Notes);
    }
}

#[test]
fn two_on_one_folder() {
    let t = temp("two");
    let (mut a, mut b) = (open(&t, Tapes), open(&t, Tapes));
    let first = added(&mut a, "1");
    let second = added(&mut b, "2");
    assert!(a.reload().unwrap() && !b.reload().unwrap());
    whole(&a, &["2", "1"]);
    // Found out by a change that's refused, too: the window shows an older list.
    b.remove(&first).outcome.whole().unwrap();
    assert!(matches!(a.remove(&first), Change { outcome: Outcome::Refused(Refusal::Missing), refresh: true }));
    assert!(matches!(a.remove(&first), Change { outcome: Outcome::Refused(Refusal::Missing), refresh: false }));
    added(&mut a, "3");
    assert!(b.reload().unwrap());
    whole(&b, &["3", "2"]);
    // One's failure doesn't take the other's files.
    cut::next(Step::Synced, cut::How::Error);
    assert!(!a.clear().outcome.saved());
    whole(&b, &["3", "2"]);

    // What the first is in the middle of isn't cut off...
    let busy = a.new_id();
    fs::write(t.0.join(format!("{busy}.wav")), "4").unwrap();
    b.update(&second, |n| n.busy = true).outcome.whole().unwrap();
    let c = open(&t, Tapes);
    assert_eq!((texts(&c), c.get(&second).unwrap().busy), (vec!["3", "2"], true));
    drop((a, b, c));
    // ...until nobody has it open.
    let c = open(&t, Tapes);
    assert_eq!((texts(&c), c.get(&second).unwrap().busy), (vec!["3", "2", "found"], false));
}

#[test]
fn no_change_is_lost_among_threads() {
    let t = temp("threads");
    std::thread::scope(|s| {
        for i in 0..4 {
            let t = &t;
            s.spawn(move || add_and_remove(&t.0, i));
        }
    });
    nothing_lost(&t, 4);
}

/// Adds ten and takes every second one out again.
fn add_and_remove(dir: &Path, i: u32) {
    let mut c = Collection::open(dir.into(), Reels).unwrap();
    for n in 0..10 {
        let id = added(&mut c, &format!("{i}-{n}"));
        if n % 2 == 1 {
            c.remove(&id).outcome.whole().unwrap();
        }
    }
}

fn nothing_lost(t: &Temp, writers: u32) {
    let c = open(t, Reels);
    let mut left = texts(&c);
    whole(&c, &left);
    left.sort();
    let all: Vec<String> = (0..writers).flat_map(|i| (0..5).map(move |n| format!("{i}-{}", n * 2))).collect();
    assert_eq!(left, all);
    assert_eq!(names(&t.0).len(), 1 + left.len() * 2);
}

const CHILD: &str = "DRAWER_COLLECTIONS_CHILD";

/// Runs in the processes of the tests below; nothing by itself.
#[test]
fn as_another_process() {
    let Ok(what) = std::env::var(CHILD) else { return };
    let (what, dir) = what.split_once('|').unwrap();
    match what.parse() {
        Ok(i) => add_and_remove(Path::new(dir), i),
        Err(_) => {
            // Ends for real, in the middle of a change and with the lock.
            let mut c = Collection::open(dir.into(), Tapes).unwrap();
            let id = c.entries()[0].id.clone();
            drop(c.edit(|tx| -> Result<(), Refusal> {
                tx.remove(&id)?;
                std::process::exit(7)
            }));
        }
    }
}

fn process(what: &str, t: &Temp) -> std::process::Child {
    use std::os::windows::process::CommandExt as _;
    let test = concat!(module_path!(), "::as_another_process").split_once("::").unwrap().1;
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env(CHILD, format!("{what}|{}", t.0.display()))
        .stdout(std::process::Stdio::null())
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .spawn()
        .unwrap()
}

#[test]
fn no_change_is_lost_among_processes() {
    let t = temp("processes");
    let mut others: Vec<_> = (1..3).map(|i| process(&i.to_string(), &t)).collect();
    add_and_remove(&t.0, 0);
    assert!(others.iter_mut().all(|c| c.wait().unwrap().success()));
    nothing_lost(&t, 3);
}

#[test]
fn a_process_that_ends_in_a_change_loses_nothing() {
    let t = temp("killed");
    added(&mut open(&t, Tapes), "a");
    assert_eq!(process("exit", &t).wait().unwrap().code(), Some(7));
    assert_eq!(names(&t.0).iter().filter(|n| n.ends_with(".gone")).count(), 1);
    let c = open(&t, Tapes); // and the lock isn't in the way
    whole(&c, &["a"]);
}

#[test]
fn only_a_known_limit_trims() {
    let t = temp("trim");
    let mut c = open(&t, Notes);
    let ids: Vec<String> = (0..5).map(|n| added(&mut c, &n.to_string())).collect();
    c.update(&ids[0], |n| n.kept = true).outcome.whole().unwrap();
    add_full(&mut c, "5", None).outcome.whole().unwrap();
    assert_eq!(c.entries().len(), 6);
    // The kept one stays and doesn't count.
    add_full(&mut c, "6", Some(3)).outcome.whole().unwrap();
    whole(&c, &["6", "5", "4", "0"]);
    add_full(&mut c, "7", Some(0)).outcome.whole().unwrap(); // the new one always stays
    whole(&c, &["7", "0"]);
    assert_eq!(names(&t.0).len(), 1 + 2 * 2);
    // Clearing leaves it, removing doesn't.
    assert_eq!(c.clear().outcome.whole().unwrap(), Cleared { gone: 1, kept: 1, ..Default::default() });
    whole(&c, &["0"]);
    c.remove(&ids[0]).outcome.whole().unwrap();
    whole(&c, &[]);

    let t = temp("trim-busy");
    let mut c = open(&t, Tapes);
    let a = added(&mut c, "a");
    c.update(&a, |n| n.busy = true).outcome.whole().unwrap();
    assert!(matches!(c.remove(&a).outcome, Outcome::Refused(Refusal::Busy)));
    add_full(&mut c, "b", Some(1)).outcome.whole().unwrap();
    assert_eq!(c.clear().outcome.whole().unwrap(), Cleared { gone: 1, busy: 1, ..Default::default() });
    whole(&c, &["a"]);
}

/// And how often it says that something changed.
fn worker(t: &Temp) -> (Worker<Notes>, Arc<Mutex<u32>>) {
    let news = Arc::new(Mutex::new(0));
    let count = news.clone();
    let (w, opened) = Worker::start(t.0.clone(), Notes, move || *count.lock().unwrap() += 1).unwrap();
    assert!(matches!(opened.wait(), Outcome::Unchanged(())));
    (w, news)
}

/// Since the last time. Whatever was asked for before is done, and said.
fn count(w: &Worker<Notes>, news: &Mutex<u32>) -> u32 {
    w.read(|_| Ok(())).wait().whole().unwrap();
    std::mem::take(&mut *news.lock().unwrap())
}

#[test]
fn a_notice_for_what_changed_whoever_waits() {
    let t = temp("notices");
    let (w, news) = worker(&t);
    let id = w.change(|c| add_full(c, "a", None)).wait().whole().unwrap();
    assert_eq!(count(&w, &news), 1);
    drop(w.change(|c| add_full(c, "b", None))); // nobody waits
    assert_eq!(count(&w, &news), 1);
    let missing = w.change(|c| c.remove("1-1")).wait();
    assert!(matches!(missing, Outcome::Refused(Refusal::Missing)));
    let n = w.read(|c| Ok(c.entries().len())).wait().whole().unwrap();
    assert_eq!((n, count(&w, &news)), (2, 0));
    // Done in part: an error, and a notice.
    let part = w.change(move |c| {
        c.edit(|tx| {
            tx.remove(&id)?;
            tx.fell_short("Only one.");
            Ok(())
        })
    });
    assert!(matches!(part.wait(), Outcome::Partial((), Refusal::Rule(_))));
    assert_eq!(count(&w, &news), 1);
}

#[test]
fn requests_are_checked_then_wait_their_turn() {
    let t = temp("requests");
    let (w, news) = worker(&t);
    let id = w.change(|c| add_full(c, "a", None)).wait().whole().unwrap();
    count(&w, &news);
    let request = |what, id: &str| Request { what, id: id.into() };
    for (what, bad) in [(Do::Remove, ""), (Do::Remove, r"..\x"), (Do::Show, "1 1"), (Do::Clear, id.as_str())] {
        assert!(matches!(w.ask(request(what, bad), |_| panic!()), Err(Refusal::Request)));
    }
    // As messages carry them today.
    let sent = json!({"what": "Remove", "id": id});
    assert_eq!(serde_json::to_value(request(Do::Remove, &id)).unwrap(), sent);
    assert_eq!(serde_json::from_value::<Request<Do>>(sent).unwrap(), request(Do::Remove, &id));
    assert!(serde_json::from_value::<Request<Do>>(json!({"what": "Remove", "id": "", "x": 1})).is_err());

    // Accepted without waiting, though the thread is busy; but only so many.
    let (go, wait) = mpsc::channel::<()>();
    let busy = w.read(move |_| wait.recv().map_err(|_| Refusal::Stopped));
    let (tx, rx) = mpsc::channel();
    let ask = |what, id: &str| {
        let tx = tx.clone();
        w.ask(request(what, id), move |o| tx.send(o.whole().is_ok()).unwrap())
    };
    ask(Do::Show, &id).unwrap();
    ask(Do::Remove, &id).unwrap();
    ask(Do::Show, &id).unwrap(); // gone by then
    for _ in 3..MAX_WAITING {
        ask(Do::Clear, "").unwrap();
    }
    assert!(matches!(ask(Do::Clear, ""), Err(Refusal::Request)));
    let own = w.change(|c| add_full(c, "ours", None)); // not turned away
    go.send(()).unwrap();
    busy.wait().whole().unwrap();
    assert_eq!(rx.iter().take(4).collect::<Vec<_>>(), [true, true, false, true]);
    own.wait().whole().unwrap();
    assert_eq!(count(&w, &news), 2); // the removal and ours
    ask(Do::Clear, "").unwrap();
    assert_eq!(count(&w, &news), 1);
}

/// A window may have read the list as the crash left it, just before.
#[test]
fn what_opening_finished_is_told_once_and_first() {
    let t = temp("recovered");
    let left = |text: &str| {
        let mut c = open(&t, Tapes);
        let id = added(&mut c, text);
        c.update(&id, |n| n.busy = true).outcome.whole().unwrap();
    };
    let start = || {
        let (tell, told) = mpsc::channel();
        let dir = t.0.clone();
        // As a window would, it reads the list when it hears of it.
        let changed = move || tell.send(read::<Tapes>(&dir).unwrap().unwrap()).unwrap();
        let (w, opened) = Worker::start(t.0.clone(), Tapes, changed).unwrap();
        (w, opened.wait().whole(), told)
    };
    left("a");
    let (w, opened, told) = start();
    opened.unwrap();
    w.change(|c| add_full(c, "b", None)).wait().whole().unwrap();
    drop(w);
    let told: Vec<_> = told.iter().map(|all| all.iter().map(|n| (n.text.clone(), n.busy)).collect::<Vec<_>>()).collect();
    assert_eq!(told, [vec![("a".to_string(), false)], vec![("b".into(), false), ("a".into(), false)]]);

    // Nothing was cut off, though there's a list; or it isn't ours to say.
    let (w, opened, told) = start();
    opened.unwrap();
    drop(w);
    assert_eq!(told.iter().count(), 0);
    left("c");
    let other = open_beside(&t);
    let (w, opened, told) = start();
    opened.unwrap();
    drop((w, other));
    assert_eq!(told.iter().count(), 0);

    // It couldn't be saved, so there's nothing new to read.
    let held = hold(&list(&t.0));
    let (w, opened, told) = start();
    assert!(matches!(opened, Err(Refusal::Unavailable(_))));
    drop((w, held));
    assert_eq!(told.iter().count(), 0);
}

/// Another process that has the folder open, in the middle of something.
fn open_beside(t: &Temp) -> File {
    let lock = File::options().write(true).create(true).truncate(false).open(t.0.join("in-use.lock")).unwrap();
    lock.lock_shared().unwrap();
    lock
}

/// The one who asked hears first, then the windows, then comes what's next.
#[test]
fn notices_come_in_the_order_of_the_changes() {
    let t = temp("notice-order");
    let events = Arc::new(Mutex::new(Vec::new()));
    let (seen, dir) = (events.clone(), t.0.clone());
    let changed = move || {
        let all = read::<Notes>(&dir).unwrap().unwrap();
        seen.lock().unwrap().push(format!("shows {}", all.iter().map(|n| n.text.as_str()).collect::<String>()));
    };
    let notes = Owned::new();
    notes.open(t.0.clone(), Notes, changed).unwrap().wait().whole().unwrap();
    let w = notes.worker().unwrap();
    let (go, wait) = mpsc::channel::<()>();
    let busy = w.read(move |_| wait.recv().map_err(|_| Refusal::Stopped));
    let (seen, note) = (events.clone(), |id: &str| Note::new(id, &id[..1]));
    let (a, b) = (note("1-1"), note("2-2"));
    drop(w.change(|c| c.add(a, None)));
    for (what, id) in [(Do::Remove, "9-9"), (Do::Remove, "1-1"), (Do::Show, "1-1")] {
        let seen = seen.clone();
        assert!(notes.asked(Request { what, id: id.into() }, move |why| seen.lock().unwrap().push(why)));
    }
    drop(w.change(|c| c.add(b, None)));
    assert!(events.lock().unwrap().is_empty()); // it's only queued
    go.send(()).unwrap();
    busy.wait().whole().unwrap();
    w.read(|_| Ok(())).wait().whole().unwrap();
    assert_eq!(*events.lock().unwrap(), ["shows 1", "That note is gone.", "shows ", "That note is gone.", "shows 2"]);
}

#[test]
fn a_failed_save_is_told_to_who_asked_and_to_no_window() {
    let t = temp("unsaved");
    let news = Arc::new(Mutex::new(0));
    let (more, notes) = (news.clone(), Owned::new());
    let ask = |what, id: &str| {
        let (tx, rx) = mpsc::channel();
        notes.asked(Request { what, id: id.into() }, move |why| tx.send(why).unwrap()).then(|| rx.recv().ok())
    };
    assert_eq!(ask(Do::Clear, ""), None); // it isn't open yet
    assert!(notes.worker().is_err_and(|why| why.about(&Notes::NAMES) == "Drawer can't use the notes now."));
    notes.open(t.0.clone(), Notes, move || *more.lock().unwrap() += 1).unwrap().wait().whole().unwrap();
    assert!(notes.open(t.0.clone(), Notes, || panic!()).is_err());
    let w = notes.worker().unwrap();
    let id = w.change(|c| add_full(c, "a", None)).wait().whole().unwrap();
    assert_eq!(count(w, &news), 1);

    let held = hold(&list(&t.0));
    assert!(ask(Do::Remove, &id).unwrap().unwrap().starts_with("Could not save the notes"));
    assert!(matches!(w.change(|c| add_full(c, "b", None)).wait(), Outcome::Refused(Refusal::List(_))));
    assert_eq!((count(w, &news), read::<Notes>(&t.0).unwrap().unwrap().len()), (0, 1));
    drop(held);
    // One that can't be read isn't an empty one, nor saved as one. What the
    // windows show may be another, so they look, and find the same.
    use std::os::windows::fs::OpenOptionsExt;
    let held = File::options().read(true).share_mode(0).open(list(&t.0)).unwrap();
    assert!(ask(Do::Clear, "").unwrap().unwrap().starts_with("Could not read the notes"));
    assert!(matches!(read::<Notes>(&t.0), Err(Refusal::List(_))));
    assert_eq!(count(w, &news), 1);
    drop(held);
    assert_eq!(read::<Notes>(&t.0).unwrap().unwrap().len(), 1);
    assert_eq!((ask(Do::Remove, &id), count(w, &news)), (Some(None), 1));
}

/// Only where a panic unwinds, as in tests. In a release build it ends the
/// process, and who asked with it, so this says nothing about that.
#[test]
fn who_asked_hears_also_if_the_thread_ends() {
    let t = temp("stopped");
    let (w, news) = worker(&t);
    let (go, wait) = mpsc::channel::<()>();
    let broken = w.change(move |_| -> Change<()> {
        let _ = wait.recv();
        panic!("as a mistake in a feature would")
    });
    let (tx, rx) = mpsc::channel();
    let ask = || {
        let tx = tx.clone();
        w.ask(Request { what: Do::Clear, id: String::new() }, move |o| tx.send(o).unwrap())
    };
    ask().unwrap();
    let waiting = w.change(|c| c.clear());
    go.send(()).unwrap();
    assert!(matches!(broken.wait(), Outcome::Refused(Refusal::Stopped)));
    assert!(matches!(waiting.wait(), Outcome::Refused(Refusal::Stopped)));
    assert!(matches!(rx.recv().unwrap(), Outcome::Refused(Refusal::Stopped)));
    // From then on nothing is accepted, so nobody waits to hear.
    assert!((0..=MAX_WAITING).all(|_| matches!(ask(), Err(Refusal::Stopped))));
    drop(tx);
    assert!(rx.recv().is_err());
    assert_eq!(*news.lock().unwrap(), 0);
}

#[test]
fn a_collection_that_cannot_be_opened_says_so_each_time() {
    let t = temp("unavailable");
    fs::create_dir_all(&t.0).unwrap();
    fs::write(list(&t.0), "{\"text\": \"secret").unwrap();
    let (w, opened) = Worker::start(t.0.clone(), Notes, || panic!()).unwrap();
    let why = opened.wait().whole().unwrap_err().about(&Notes::NAMES);
    assert_eq!(why, "Could not read the notes: line 1 is damaged. The files were left as they are.");
    fs::remove_file(list(&t.0)).unwrap(); // it's not begun again, either
    let refused = w.change(|c| add_full(c, "a", None)).wait().whole().unwrap_err();
    assert_eq!(refused.about(&Notes::NAMES), why);
    // Nor does it pass for an empty one.
    assert!(matches!(w.read(|c| Ok(c.entries().len())).wait(), Outcome::Refused(Refusal::Unavailable(_))));
    assert!(!list(&t.0).exists());
}

#[test]
fn what_waits_is_done_before_the_thread_ends() {
    let t = temp("end");
    let (w, _) = worker(&t);
    let replies: Vec<_> = (0..5).map(|n| w.change(move |c| add_full(c, &n.to_string(), None))).collect();
    drop(w);
    assert!(replies.into_iter().all(|r| r.wait().saved()));
    whole(&open(&t, Notes), &["4", "3", "2", "1", "0"]);
}

/// What's logged is made with `Debug`; the user is told more.
#[test]
fn a_refusal_in_the_log_quotes_nothing() {
    use crate::base::storage::StorageError::{Read, Write};
    let error = || std::io::Error::other("secret");
    for why in [
        "secret".into(),
        Refusal::File(error()),
        Refusal::Unavailable("secret".into()),
        Refusal::List(Read { path: "secret".into(), error: error() }),
        Refusal::List(Write { path: "secret".into(), error: error() }),
    ] {
        assert!(why.about(&Notes::NAMES).contains("secret") && !format!("{why:?}").contains("secret"));
    }
}

/// An entry whose files have a stem of their own, or that has none.
#[derive(Clone, Debug, PartialEq)]
struct Sheet {
    id: String,
    stem: Option<String>,
}

impl Record for Sheet {
    fn id(&self) -> &str {
        &self.id
    }
    fn stem(&self) -> Option<&str> {
        self.stem.as_deref()
    }
    fn to_json(&self) -> Value {
        json!({"id": self.id, "stem": self.stem})
    }
    fn from_json(v: &Value, _: &Path) -> Option<Sheet> {
        let stem = v.get("stem")?;
        Some(Sheet { id: v["id"].as_str()?.into(), stem: if stem.is_null() { None } else { Some(stem.as_str()?.into()) } })
    }
}

/// As the saved items', and with files that are set aside.
struct Sheets<const ASIDE: bool>;

impl<const ASIDE: bool> Policy for Sheets<ASIDE> {
    type Record = Sheet;
    const NAMES: Names = Names { one: "sheet", all: "the sheets" };
    const FILES: &'static [&'static str] = &["txt"];
    const REMOVAL: Removal = if ASIDE { Removal::SetAside } else { Removal::AfterSave };
}

#[test]
fn files_go_when_the_last_entry_with_their_stem_does() {
    fn write<const ASIDE: bool>(tx: &mut Tx<Sheets<ASIDE>>) -> Result<String, Refusal> {
        let stem = tx.new_id();
        tx.write_file(&stem, "txt", stem.as_bytes())?;
        Ok(stem)
    }
    /// Another file for an entry.
    fn swap<const ASIDE: bool>(c: &mut Collection<Sheets<ASIDE>>, id: &str) -> Result<String, Refusal> {
        let change = c.edit(|tx| {
            let stem = write(tx)?;
            tx.update(id, |s| s.stem = Some(stem.clone()))?;
            Ok(stem)
        });
        change.outcome.whole()
    }
    fn check<const ASIDE: bool>() {
        let t = temp(&format!("stems-{ASIDE}"));
        let mut c = open(&t, Sheets::<ASIDE>);
        let there = |stem: &str| fs::read_to_string(t.0.join(format!("{stem}.txt"))).is_ok_and(|text| text == stem);
        let both = c.edit(|tx| {
            let stem = write(tx)?;
            for id in ["1-1", "2-2"] {
                tx.insert_last(Sheet { id: id.into(), stem: Some(stem.clone()) })?;
            }
            Ok(stem)
        });
        let first = both.outcome.whole().unwrap();
        // The other one still has it.
        let second = swap(&mut c, "1-1").unwrap();
        assert!(there(&first) && there(&second));
        // Refused, and cut off: both have what they had.
        cut::next(Step::Synced, cut::How::Error);
        assert!(swap(&mut c, "1-1").is_err());
        assert_eq!((there(&first), there(&second), names(&t.0).len()), (true, true, 3));
        killed(Step::Synced, || drop(swap(&mut c, "1-1")));
        drop(c);
        let mut c = open(&t, Sheets::<ASIDE>);
        assert!(there(&first) && there(&second));
        c.update("1-1", |s| s.stem = None).outcome.whole().unwrap();
        assert_eq!((there(&first), there(&second)), (true, false));
        c.remove("2-2").outcome.whole().unwrap();
        assert!(!there(&first));
        // One without files has none that could go, whatever its id is.
        fs::write(t.0.join("1-1.txt"), "not its").unwrap();
        c.remove("1-1").outcome.whole().unwrap();
        assert!(t.0.join("1-1.txt").exists());
        // A stem names files too.
        assert!(!c.add(Sheet { id: "3-3".into(), stem: Some(r"..\x".into()) }, None).outcome.saved());
    }
    check::<false>();
    check::<true>();
}
