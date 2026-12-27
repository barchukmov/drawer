#![allow(dead_code)]
#[path = "../src/base/mod.rs"]
mod base;
// Only what the store needs of it: the rest of core stands on more.
#[path = "../src/core"]
mod core {
    pub mod content;
}
#[path = "../src/spotlight/history.rs"]
mod history;
#[path = "../src/log.rs"]
mod log;
#[path = "../src/clipboard/picture.rs"]
mod picture;
#[path = "../src/clipboard/store.rs"]
mod store;

use std::{fs, path::PathBuf};
use store::{Copied, Store};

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
    let mut s = Store::open(dir.clone()).unwrap();
    s.add(
        Copied::Text {
            text: "x".repeat(20000),
            html: None,
            rtf: None,
        },
        "fixture".into(),
        5,
    )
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
    fs::write(store::list_path(&dir.0), "{").unwrap();
    let _ = Store::open(dir.0.clone());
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
        .open(store::list_path(&dir.0))
        .unwrap();
    assert!(s.clear().is_err());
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
        .open(store::list_path(&dir.0))
        .unwrap();
    let result = s.clear();
    assert_ne!(
        fs::read_to_string(store::list_path(&dir.0)).unwrap(),
        "stale"
    );
    assert!(result.is_err());
    assert_eq!(store::read(&dir.0).unwrap().len(), 1);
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
