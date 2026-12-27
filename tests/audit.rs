#![allow(dead_code)]
#[path = "../src/base/mod.rs"]
mod base;
#[path = "../src/collections/mod.rs"]
mod collections;
// Only what the store needs of it: the rest of core stands on more.
#[path = "../src/core"]
mod core {
    pub mod content;
}
// Without the rest of it, which records and transcribes.
#[path = "../src/dictation"]
mod dictation {
    pub mod store;
    pub mod wav;
}
#[path = "../src/clipboard/hash.rs"]
mod hash;
#[path = "../src/spotlight/history.rs"]
mod history;
#[path = "../src/log.rs"]
mod log;
#[path = "../src/clipboard/picture.rs"]
mod picture;
#[path = "../src/clipboard/store.rs"]
mod store;

use std::{fs, path::PathBuf};
use collections::Policy as _;
use dictation::store::{Dictations, Entry, State};
use store::{Copied, Copies, Store};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn fixture(name: &str) -> (Fixture, Store, PathBuf) {
    let dir = std::env::temp_dir().join(format!("drawer-audit-{name}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let guard = Fixture(dir.clone());
    let mut s = Store::open(dir.clone(), Copies).unwrap();
    s.copied(
        Copied::Text {
            text: "x".repeat(20000),
            html: None,
            rtf: None,
        },
        "fixture".into(),
        Some(5),
    )
    .outcome
    .whole()
    .unwrap();
    let payload = store::file(&dir, &store::read(&dir).unwrap()[0].id, "txt");
    assert!(payload.exists());
    (guard, s, payload)
}

#[test]
#[ignore = "audit regression"]
fn damaged_index_preserves_payload() {
    let (dir, s, payload) = fixture("damage");
    drop(s);
    fs::write(dir.0.join(Copies::LIST), "{").unwrap();
    let _ = Store::open(dir.0.clone(), Copies);
    assert!(payload.exists());
}

#[test]
#[ignore = "audit regression"]
fn failed_clear_preserves_payload() {
    let (dir, mut s, payload) = fixture("clear");
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(dir.0.join(Copies::LIST))
        .unwrap();
    assert!(s.clear().outcome.whole().is_err());
    assert_eq!(store::read(&dir.0).unwrap().len(), 1);
    assert!(payload.exists());
}

#[test]
#[ignore = "audit regression"]
fn failed_write_does_not_publish_old_temp() {
    use std::os::windows::fs::OpenOptionsExt;
    let (dir, mut s, _) = fixture("write");
    let tmp = dir.0.join("history.tmp");
    fs::write(&tmp, "stale").unwrap();
    // Hold the destination against replacement, even by a uniquely named temp.
    let _lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(dir.0.join(Copies::LIST))
        .unwrap();
    let result = s.clear().outcome.whole();
    assert_ne!(
        fs::read_to_string(dir.0.join(Copies::LIST)).unwrap(),
        "stale"
    );
    assert!(result.is_err());
    assert_eq!(store::read(&dir.0).unwrap().len(), 1);
}

fn recorded(name: &str) -> (Fixture, dictation::store::Store, PathBuf) {
    let dir = std::env::temp_dir().join(format!("drawer-audit-dictation-{name}-{}", std::process::id()));
    let guard = Fixture(dir.clone());
    let mut s = dictation::store::Store::open(dir.clone(), Dictations).unwrap();
    let id = s.new_id();
    let recording = dictation::store::recording(&dir, &id);
    dictation::wav::write(&recording, &[1; 160]).unwrap();
    s.recorded(Entry::new(id, "fixture".into(), 10, State::Done), Some(5)).outcome.whole().unwrap();
    (guard, s, recording)
}

#[test]
#[ignore = "audit regression"]
fn damaged_dictations_keep_their_recordings() {
    let (dir, s, recording) = recorded("damage");
    drop(s);
    fs::write(dir.0.join(Dictations::LIST), "{").unwrap();
    assert!(dictation::store::Store::open(dir.0.clone(), Dictations).is_err());
    assert!(recording.exists());
    assert_eq!(fs::read_to_string(dir.0.join(Dictations::LIST)).unwrap(), "{");
}

#[test]
#[ignore = "audit regression"]
fn failed_clear_preserves_recording() {
    let (dir, mut s, recording) = recorded("clear");
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(dir.0.join(Dictations::LIST))
        .unwrap();
    assert!(s.clear().outcome.whole().is_err());
    assert_eq!(dictation::store::read(&dir.0).unwrap().len(), 1);
    assert!(recording.exists());
}

#[test]
#[ignore = "audit regression"]
fn external_rank_reset_survives_next_pick() {
    // Only run this test in a disposable directory, since history lives beside the executable.
    let path = std::env::current_exe()
        .unwrap()
        .with_file_name("drawer-history.tsv");
    let _new = fs::File::create_new(&path).unwrap();
    drop(_new);
    history::record("first", "one");
    fs::write(&path, "").unwrap();
    history::record("second", "two");
    let saved = fs::read_to_string(&path).unwrap();
    fs::remove_file(path).unwrap();
    assert!(!saved.contains("first"));
}
