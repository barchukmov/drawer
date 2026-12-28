//! The files the saved items' move changes together: `drawer.ini`, what search
//! knows of them (`drawer-bias.tsv`, `drawer-history.tsv`) and their own list.
//! Until all of them are moved, nobody else may write one: `storage` asks here
//! before each edit, with the file's own lock held.
//!
//! How far the move is, is in its journal, beside the exe. Whoever moves them
//! (`saved_texts::migration`) has the lock beside it for as long as that takes,
//! and the lock of each file, which older builds know too.

use super::storage;
use serde::Deserialize;
use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Whether Drawer moves the saved items to a list of their own. It's on since
/// nothing else reads or writes them in drawer.ini. With it on, the files can't
/// be written before the move is done.
pub const ENABLED: bool = true;

pub const JOURNAL: &str = "drawer-migration.json";
const LOCK: &str = "drawer-migration.lock";

pub const INI: &str = "drawer.ini";
pub const BIAS: &str = "drawer-bias.tsv";
pub const HISTORY: &str = "drawer-history.tsv";
/// The saved items' folder, and the list in it.
pub const SAVED: &str = "clipboard/saved";
pub const INDEX: &str = "clipboard/saved/items.jsonl";

/// How far it is, in the journal. Anything else there is unfinished.
pub const DONE: &str = "done";
/// Nothing is moved, and the next start begins: the backup was put back, or an
/// older build has saved items in drawer.ini again.
pub const RESTORED: &str = "restored";

const CLOSED: &str = "Drawer hasn't finished moving your saved items, so nothing was changed. Restart Drawer to try again.";

fn required() -> bool {
    #[cfg(test)]
    return tests::REQUIRED.get();
    #[cfg(not(test))]
    ENABLED
}

/// The folder with the journal, if `path` is one of the files.
fn root(path: &Path) -> Option<&Path> {
    [INI, BIAS, HISTORY, INDEX].iter().find_map(|name| {
        let (mut at, mut same) = (path, true);
        for part in name.rsplit('/') {
            same &= at.file_name().is_some_and(|n| n.eq_ignore_ascii_case(part));
            at = at.parent()?;
        }
        same.then_some(at)
    })
}

/// Whether the file may be written now, or what to tell the user. Only with the
/// file's lock held is that still so when it's written.
pub(super) fn check(path: &Path) -> Result<(), String> {
    allowed(path, required())
}

/// What to tell the user whose change to the saved items was refused, if it's as
/// they aren't moved yet.
pub fn closed() -> Option<String> {
    check(&here().ok()?.join(INDEX)).err()
}

/// The same as [`check`] for a reset the user asked for. That's fine also before a move, as
/// it's what mends a damaged file that keeps it from beginning.
pub(super) fn check_reset(path: &Path) -> Result<(), String> {
    allowed(path, false)
}

/// `required`: not before it's done, either.
fn allowed(path: &Path, required: bool) -> Result<(), String> {
    let Some(root) = root(path) else { return Ok(()) };
    #[derive(Deserialize)]
    struct Journal {
        state: String,
    }
    let open = match storage::bytes(&root.join(JOURNAL)) {
        Ok(None) => !required,
        Ok(Some(text)) => match serde_json::from_slice::<Journal>(&text) {
            Ok(j) if j.state == DONE => true,
            Ok(j) if j.state == RESTORED => !required,
            _ => false,
        },
        Err(_) => false,
    };
    if open { Ok(()) } else { Err(CLOSED.into()) }
}

/// For who moves the files, or puts them back: until it's dropped, nobody else
/// does, and no other build is started. None if someone else is at it, also
/// after a moment: [`still`] and [`busy`] have it for an instant.
pub fn alone(root: &Path) -> io::Result<Option<File>> {
    let lock = open(root, true)?;
    let end = Instant::now() + Duration::from_millis(500);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) if Instant::now() >= end => return Ok(None),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Until it's dropped, nobody begins to move the files. None if someone is
/// moving them now, or that can't be told.
pub fn still(root: &Path) -> Option<File> {
    let lock = open(root, true).ok()?;
    lock.try_lock_shared().ok().map(|()| lock)
}

/// Whether someone is moving the files right now.
pub fn busy(root: &Path) -> bool {
    open(root, false).is_ok_and(|lock| matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)))
}

fn open(root: &Path, create: bool) -> io::Result<File> {
    File::options().read(true).write(true).create(create).truncate(false).open(root.join(LOCK))
}

/// Where the files are: beside the exe.
pub fn here() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    exe.parent().map(PathBuf::from).ok_or_else(|| ErrorKind::NotFound.into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;

    thread_local!(pub static REQUIRED: Cell<bool> = const { Cell::new(false) });

    #[test]
    fn only_these_files_and_only_until_it_is_done() {
        let t = std::env::temp_dir().join(format!("drawer-gate-{}", std::process::id()));
        fs::create_dir(&t).unwrap();
        let ours = [INI, BIAS, HISTORY, INDEX].map(|f| t.join(f));
        for f in &ours {
            assert_eq!(root(f), Some(&*t));
        }
        let others = ["drawer-usage.ini", "drawer-searches.txt", "clipboard/history.jsonl", "dictation/history.jsonl", "items.jsonl", "saved/items.jsonl"];
        assert!(others.iter().all(|f| root(&t.join(f)).is_none()));
        let open = || {
            let open = check(&ours[0]).is_ok();
            assert!(ours.iter().all(|f| check(f).is_ok() == open) && others.iter().all(|f| check(&t.join(f)).is_ok()));
            open
        };
        assert!(open());
        REQUIRED.set(true);
        assert!(!open()); // not begun
        assert!(ours.iter().all(|f| check_reset(f).is_ok()));
        REQUIRED.set(false);
        for (journal, off, on) in [
            (r#"{"state":"done","more":1}"#, true, true),
            (r#"{"state":"restored"}"#, true, false),
            (r#"{"state":"moving"}"#, false, false),
            (r#"{"state":"restoring"}"#, false, false),
            (r#"{"state":"later"}"#, false, false),
            (r#"{"state":"do"#, false, false),
            ("{}", false, false),
            ("", false, false),
        ] {
            fs::write(t.join(JOURNAL), journal).unwrap();
            assert_eq!(open(), off, "{journal}");
            REQUIRED.set(true);
            assert_eq!(open(), on, "{journal}");
            // A reset only has to wait for a move that has begun.
            assert!(ours.iter().all(|f| check_reset(f).is_ok() == off), "{journal}");
            REQUIRED.set(false);
        }
        fs::remove_file(t.join(JOURNAL)).unwrap();
        fs::create_dir(t.join(JOURNAL)).unwrap(); // there, but not to be read
        assert!(!open());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn one_at_a_time() {
        let t = std::env::temp_dir().join(format!("drawer-gate-lock-{}", std::process::id()));
        fs::create_dir(&t).unwrap();
        assert!(!busy(&t) && fs::read_dir(&t).unwrap().count() == 0); // asking makes no file
        let one = alone(&t).unwrap().unwrap();
        assert!(busy(&t) && still(&t).is_none() && alone(&t).unwrap().is_none());
        drop(one);
        let calm = (still(&t).unwrap(), still(&t).unwrap());
        assert!(!busy(&t) && alone(&t).unwrap().is_none());
        drop(calm);
        assert!(alone(&t).unwrap().is_some());
        fs::remove_dir_all(&t).unwrap();
    }
}
