//! Drawer's own text files: read, and changed, in one way.
//!
//! Only a missing file is "nothing there". One that can't be read is never
//! written over. An explicit reset can move it aside as a backup. Several
//! processes may change a file, so an edit has it to itself from the read
//! to the replace, and others see either the old text or all of the new.
//!
//! Some files can't be written for a while, as they're being moved: `gate`.

use super::gate;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Whatever it is, the file is as it was.
#[derive(Debug)]
pub enum StorageError {
    Read { path: PathBuf, error: io::Error },
    Write { path: PathBuf, error: io::Error },
    /// The edit itself said no, and why.
    Refused(String),
}

impl StorageError {
    /// For the user, who knows the file as `what`, not by its path.
    pub fn about(&self, what: &str) -> String {
        match self {
            StorageError::Read { error, .. } => format!("Could not read {what}: {error}"),
            StorageError::Write { error, .. } => format!("Could not save {what}: {error}"),
            StorageError::Refused(why) => why.clone(),
        }
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let path = match self {
            StorageError::Read { path, .. } | StorageError::Write { path, .. } => path.display().to_string(),
            StorageError::Refused(_) => String::new(),
        };
        f.write_str(&self.about(&path))
    }
}

impl std::error::Error for StorageError {}

impl From<StorageError> for io::Error {
    fn from(e: StorageError) -> io::Error {
        match e {
            StorageError::Read { error, .. } | StorageError::Write { error, .. } => error,
            StorageError::Refused(why) => io::Error::other(why),
        }
    }
}

/// The file's text; None if there's no file. Doesn't wait for an edit: it
/// gets the text from before it or after it.
pub fn read(path: &Path) -> Result<Option<String>, StorageError> {
    text(path).map_err(|error| StorageError::Read { path: path.into(), error })
}

/// Replaces the file's text with what `change` makes of it. `change` gets it
/// fresh, None if there's no file, while no other edit can come between. If
/// it fails, or anything else does, the file stays as it is.
///
/// `change` can't edit the same file again: it would wait for itself.
pub fn edit(path: &Path, change: impl FnOnce(Option<&str>) -> Result<String, String>) -> Result<(), StorageError> {
    let failed = |error| StorageError::Write { path: path.into(), error };
    let _lock = enter(path)?;
    let old = patiently(|| text(path)).map_err(|error| StorageError::Read { path: path.into(), error })?;
    let new = change(old.as_deref()).map_err(StorageError::Refused)?;
    replace(path, new.as_bytes()).map_err(failed)
}

/// Waits until nobody edits the file, and keeps others from it until the result
/// is dropped: what every edit does, and who writes files that belong to it.
pub fn enter(path: &Path) -> Result<File, StorageError> {
    enter_if(path, gate::check)
}

fn enter_if(path: &Path, check: impl FnOnce(&Path) -> Result<(), String>) -> Result<File, StorageError> {
    let lock = lock(path).map_err(|error| StorageError::Write { path: path.into(), error })?;
    // Who moves the files has all their locks, so this can't change now.
    check(path).map_err(StorageError::Refused)?;
    Ok(lock)
}

// Not the file itself, as that's another one after each edit.
fn lock_file(path: &Path) -> io::Result<File> {
    File::options().write(true).create(true).truncate(false).open(beside(path, "lock"))
}

fn lock(path: &Path) -> io::Result<File> {
    let lock = lock_file(path)?;
    lock.lock()?;
    Ok(lock)
}

/// A file that nobody else edits for as long as this is there, not older builds
/// either. For who moves the files that `gate` keeps shut, and for nobody else.
pub struct Held {
    path: PathBuf,
    _lock: File,
}

/// Waits for who is editing it, but no longer than `patience`.
pub fn hold(path: &Path, patience: Duration) -> Result<Held, StorageError> {
    let failed = |error| StorageError::Write { path: path.into(), error };
    let lock = lock_file(path).map_err(failed)?;
    let end = std::time::Instant::now() + patience;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Held { path: path.into(), _lock: lock }),
            Err(fs::TryLockError::Error(e)) => return Err(failed(e)),
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() >= end => return Err(failed(ErrorKind::TimedOut.into())),
            Err(fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

impl Held {
    /// None if there's no file.
    pub fn read(&self) -> Result<Option<Vec<u8>>, StorageError> {
        bytes(&self.path)
    }

    pub fn replace(&self, bytes: &[u8]) -> Result<(), StorageError> {
        publish(&self.path, bytes)
    }

    /// It may be gone already.
    pub fn remove(&self) -> Result<(), StorageError> {
        let gone = match patiently(|| fs::remove_file(&self.path)) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => cut::at(Step::Renamed),
        };
        gone.map_err(|error| StorageError::Write { path: self.path.clone(), error })
    }
}

/// Any file, as it is; None if there's none.
pub fn bytes(path: &Path) -> Result<Option<Vec<u8>>, StorageError> {
    match patiently(|| fs::read(path)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StorageError::Read { path: path.into(), error }),
    }
}

/// Replaces a file that only one ever writes, so without a lock of its own.
pub fn publish(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    replace(path, bytes).map_err(|error| StorageError::Write { path: path.into(), error })
}

/// A new file, on disk entirely. Never over one that's there.
pub fn create(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    let made = File::create_new(path).and_then(|mut file| {
        let written = write(&mut file, bytes).and_then(|()| cut::at(Step::Synced));
        drop(file);
        if written.is_err() {
            let _ = fs::remove_file(path); // not half of one
        }
        written
    });
    made.map_err(|error| StorageError::Write { path: path.into(), error })
}

/// A new folder. An error of kind `AlreadyExists` if there's one.
pub fn create_folder(path: &Path) -> io::Result<()> {
    fs::create_dir(path).and_then(|()| cut::at(Step::Created))
}

/// For an explicit reset only. Check again under the edit lock. If the
/// file can't be read or parsed, moving it aside gives us both a backup
/// and the same fresh start as on first run, in a single rename.
///
/// Also before the saved items move, which a damaged file may be keeping them
/// from; not while they do.
pub fn reset(path: &Path, damaged: impl FnOnce(&str) -> bool) -> Result<Option<PathBuf>, StorageError> {
    let failed = |error| StorageError::Write { path: path.into(), error };
    let _lock = enter_if(path, gate::check_reset)?;
    match patiently(|| text(path)) {
        Ok(None) => Ok(None),
        Ok(Some(t)) if !damaged(&t) => replace(path, b"").map(|()| None).map_err(failed),
        _ => {
            if !fs::symlink_metadata(path).map_err(failed)?.is_file() {
                return Err(StorageError::Refused(format!("{} is not a regular file.", path.display())));
            }
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
            let mut name = path.as_os_str().to_owned();
            name.push(format!(".damaged-{stamp}"));
            let backup = PathBuf::from(name);
            // Reserve the name so a previous backup can never be replaced.
            drop(File::create_new(&backup).map_err(failed)?);
            if let Err(e) = patiently(|| fs::rename(path, &backup)) {
                let _ = fs::remove_file(&backup);
                return Err(failed(e));
            }
            Ok(Some(backup))
        }
    }
}

fn text(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The file's lock or legacy temporary file. Builds before this one, which
/// may be running, know them by these names: `drawer.ini.lock`, but
/// `drawer-history.lock` for `drawer-history.tsv`.
fn beside(path: &Path, what: &str) -> PathBuf {
    if path.extension().is_some_and(|e| e == "ini") {
        path.with_extension(format!("ini.{what}"))
    } else {
        path.with_extension(what)
    }
}

/// Legacy settings, ranks and recent searches share our lock. Bias and
/// usage used no temp. Clipboard and dictation both used history.tmp
/// without locking, so never let those writers open our pending file.
fn temporary(path: &Path) -> io::Result<(PathBuf, File)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if path.extension().is_some_and(|e| e == "jsonl") {
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let tmp = path.with_extension(format!("tmp.{}-{n}", std::process::id()));
            match File::create_new(&tmp) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue, // PID reused after a crash
                result => return result.map(|file| (tmp, file)),
            }
        }
    }
    let tmp = beside(path, "tmp");
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    File::create_new(&tmp).map(|file| (tmp, file))
}

/// Only what was entirely written, just now, takes the file's place.
fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (tmp, mut file) = temporary(path)?;
    let written = write(&mut file, bytes);
    drop(file);
    let done = written
        .and_then(|()| cut::at(Step::Synced))
        .and_then(|()| patiently(|| fs::rename(&tmp, path)))
        .and_then(|()| cut::at(Step::Renamed));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

fn write(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    cut::at(Step::Created)?;
    cut::half_written(file, bytes)?;
    file.write_all(bytes)?;
    cut::sync(file)
}

/// Where a save can be cut off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    /// The temporary file is there, empty.
    Created,
    /// Half of the new text is in it. Only tests stop there.
    #[cfg_attr(not(test), allow(dead_code))]
    HalfWritten,
    /// All of it is, but the file is still the old one.
    Synced,
    /// The file is the new one, but nobody has been told.
    Renamed,
}

#[cfg(not(test))]
mod cut {
    use super::*;
    pub fn at(_: Step) -> io::Result<()> {
        Ok(())
    }
    pub fn half_written(_: &mut File, _: &[u8]) -> io::Result<()> {
        Ok(())
    }
    pub fn sync(file: &File) -> io::Result<()> {
        file.sync_all()
    }
}

/// For tests, here and of what's built on this: cuts off this thread's next
/// save at a step.
#[cfg(test)]
pub(crate) mod cut {
    use super::*;
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum How {
        /// The system says no.
        Error,
        /// As if the process ended there: nothing after it runs, so nothing is
        /// cleaned up, and only the lock is let go. It's a panic, to catch.
        Kill,
        /// The process does end there. For a test in another one.
        Exit,
    }

    thread_local! {
        static NEXT: Cell<Option<(Step, How)>> = const { Cell::new(None) };
        static AFTER: Cell<Option<(usize, How)>> = const { Cell::new(None) };
        static UNSYNCED: Cell<bool> = const { Cell::new(false) };
    }

    /// This thread doesn't wait for the disk any more. No test sees the
    /// difference, but one that saves thousands of times takes minutes.
    pub fn dont_sync() {
        UNSYNCED.set(true);
    }

    pub fn sync(file: &File) -> io::Result<()> {
        if UNSYNCED.get() { Ok(()) } else { file.sync_all() }
    }

    pub fn next(step: Step, how: How) {
        NEXT.set(Some((step, how)));
    }

    /// Cuts off this thread's saves after so many steps, of any kind and of any
    /// file: counting up from 0 stops at each of them once.
    pub fn after(steps: usize, how: How) {
        AFTER.set(Some((steps, how)));
    }

    /// Whether that didn't come, as there were fewer steps. Then it won't.
    pub fn not_reached() -> bool {
        AFTER.take().is_some()
    }

    pub fn at(step: Step) -> io::Result<()> {
        let how = match (NEXT.get(), AFTER.get()) {
            (Some((s, how)), _) if s == step => {
                NEXT.set(None);
                how
            }
            (_, Some((0, how))) => {
                AFTER.set(None);
                how
            }
            (_, after) => {
                AFTER.set(after.map(|(n, how)| (n - 1, how)));
                return Ok(());
            }
        };
        match how {
            How::Error => Err(io::Error::other("cut off")),
            How::Kill => std::panic::resume_unwind(Box::new("cut off")), // without a message
            How::Exit => std::process::exit(9),
        }
    }

    pub fn half_written(file: &mut File, bytes: &[u8]) -> io::Result<()> {
        if matches!(NEXT.get(), Some((Step::HalfWritten, _))) || matches!(AFTER.get(), Some((0, _))) {
            file.write_all(&bytes[..bytes.len() / 2])?;
        }
        at(Step::HalfWritten)
    }
}

/// Another program, or a window reading the file, may have it open for a
/// moment, and Windows says no meanwhile.
fn patiently<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..10 {
        match f() {
            // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => std::thread::sleep(Duration::from_millis(10)),
            result => return result,
        }
    }
    f()
}

#[cfg(test)]
mod tests {
    use std::os::windows::process::CommandExt as _;
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    /// A directory of its own, removed at the end.
    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("drawer-storage-{name}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Temp(dir)
        }
        fn file(&self) -> PathBuf {
            self.0.join("list.tsv")
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const SHARE_READ: u32 = 1;

    /// Others can read it, but not replace it.
    fn hold(path: &Path) -> File {
        File::options().read(true).share_mode(SHARE_READ).open(path).unwrap()
    }

    fn put(path: &Path, text: &str) -> Result<(), StorageError> {
        edit(path, |_| Ok(text.into()))
    }

    /// One more line, on what's there.
    fn append(path: &Path, line: &str) {
        edit(path, |old| Ok(format!("{}{line}\n", old.unwrap_or_default()))).unwrap();
    }

    #[test]
    fn only_a_missing_file_is_nothing() {
        let t = Temp::new("missing");
        assert_eq!(read(&t.file()).unwrap(), None);
        edit(&t.file(), |old| {
            assert_eq!(old, None);
            Ok("a\n".into())
        }).unwrap();
        assert_eq!(read(&t.file()).unwrap().as_deref(), Some("a\n"));
        // an empty one isn't missing
        put(&t.file(), "").unwrap();
        assert_eq!(read(&t.file()).unwrap().as_deref(), Some(""));
        // no temporary file stays
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 2);
    }

    #[test]
    fn what_cannot_be_read_is_not_written() {
        let t = Temp::new("unreadable");
        let never = |_: Option<&str>| -> Result<String, String> { panic!("edited what it couldn't read") };
        fs::create_dir(t.file()).unwrap();
        assert!(matches!(read(&t.file()), Err(StorageError::Read { .. })));
        assert!(matches!(edit(&t.file(), never), Err(StorageError::Read { .. })));
        assert!(t.file().is_dir());
        // not text
        let other = t.0.join("other.tsv");
        fs::write(&other, [b'a', 0xff]).unwrap();
        assert!(read(&other).is_err());
        assert!(matches!(edit(&other, never), Err(StorageError::Read { .. })));
        assert_eq!(fs::read(&other).unwrap(), [b'a', 0xff]);
        // another program has it to itself
        fs::write(&other, "kept").unwrap();
        let held = File::options().read(true).share_mode(0).open(&other).unwrap();
        assert!(read(&other).is_err());
        assert!(matches!(edit(&other, never), Err(StorageError::Read { .. })));
        drop(held);
        assert_eq!(fs::read(&other).unwrap(), b"kept");
    }

    #[test]
    fn a_refused_edit_writes_nothing() {
        let t = Temp::new("refused");
        let no = |_: Option<&str>| Err("Not that.".to_string());
        assert_eq!(edit(&t.file(), no).unwrap_err().to_string(), "Not that.");
        assert!(!t.file().exists());
        put(&t.file(), "kept").unwrap();
        assert_eq!(edit(&t.file(), no).unwrap_err().about("the list"), "Not that.");
        assert_eq!(fs::read(t.file()).unwrap(), b"kept");
    }

    #[test]
    fn a_failed_write_leaves_the_file() {
        let t = Temp::new("failed");
        let before = "one\r\ntwo\n\n";
        fs::write(t.file(), before).unwrap();
        let tmp = beside(&t.file(), "tmp");
        // The new text can't be written...
        fs::create_dir(&tmp).unwrap();
        assert!(matches!(put(&t.file(), "new"), Err(StorageError::Write { .. })));
        assert_eq!(fs::read(t.file()).unwrap(), before.as_bytes());
        fs::remove_dir(&tmp).unwrap();
        // ...or can't take the file's place.
        let held = hold(&t.file());
        let e = put(&t.file(), "new").unwrap_err();
        assert!(e.to_string().contains("list.tsv") && e.about("the list").starts_with("Could not save the list: "), "{e}");
        drop(held);
        assert_eq!(fs::read(t.file()).unwrap(), before.as_bytes());
        assert!(!tmp.exists());
        put(&t.file(), "new").unwrap();
        assert_eq!(fs::read(t.file()).unwrap(), b"new");
    }

    #[test]
    fn histories_never_share_a_temp_with_old_or_crashed_writers() {
        let t = Temp::new("history");
        let path = t.0.join("history.jsonl");
        let legacy = t.0.join("history.tmp");
        fs::write(&legacy, "old writer").unwrap();
        let (stale, file) = temporary(&path).unwrap();
        drop(file);
        fs::write(&stale, "interrupted").unwrap();
        let _held = hold(&legacy);
        put(&path, "ours").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"ours");
        assert_eq!(fs::read(legacy).unwrap(), b"old writer");
        assert_eq!(fs::read(stale).unwrap(), b"interrupted");
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 4); // history, lock and the two leftovers
    }

    #[test]
    fn what_a_crash_left_is_never_published() {
        let t = Temp::new("stale");
        let tmp = beside(&t.file(), "tmp");
        put(&t.file(), "good").unwrap();
        fs::write(&tmp, "stale, and longer than the new text").unwrap();
        // Not by an edit that fails, before or after it's written over...
        assert!(edit(&t.file(), |_| Err("no".into())).is_err());
        let held = hold(&tmp);
        assert!(put(&t.file(), "new").is_err());
        assert_eq!(fs::read(t.file()).unwrap(), b"good");
        drop(held);
        // ...nor by one that doesn't.
        put(&t.file(), "new").unwrap();
        assert_eq!(fs::read(t.file()).unwrap(), b"new");
        assert!(!tmp.exists());
    }

    /// Let go at the third try, not after some time: a busy PC would make
    /// that too late.
    #[test]
    fn waits_for_a_file_that_is_briefly_in_use() {
        let t = Temp::new("busy");
        let (new, tries) = (t.0.join("new"), std::cell::Cell::new(0));
        fs::write(t.file(), "old").unwrap();
        fs::write(&new, "new").unwrap();
        let in_use = |share: u32| {
            tries.set(0);
            Some(File::options().read(true).share_mode(share).open(t.file()).unwrap())
        };
        let third = |held: &mut Option<File>| {
            tries.set(tries.get() + 1);
            if tries.get() == 3 {
                *held = None;
            }
        };
        let mut held = in_use(0);
        let old = patiently(|| {
            third(&mut held);
            text(&t.file())
        });
        assert_eq!((old.unwrap().as_deref(), tries.get()), (Some("old"), 3));
        let mut held = in_use(SHARE_READ);
        patiently(|| {
            third(&mut held);
            fs::rename(&new, t.file())
        }).unwrap();
        assert_eq!((fs::read(t.file()).unwrap(), tries.get()), (b"new".to_vec(), 3));
        // An edit waits so for both, and not for ever.
        for share in [0, SHARE_READ] {
            let _held = in_use(share);
            let start = std::time::Instant::now();
            assert!(put(&t.file(), "no").is_err());
            assert!(start.elapsed() >= Duration::from_millis(100));
        }
        assert_eq!(fs::read(t.file()).unwrap(), b"new");
    }

    /// Shared lock names and the temporary names used by earlier versions.
    #[test]
    fn lock_files_keep_their_names() {
        for (file, lock, tmp) in [
            ("drawer.ini", "drawer.ini.lock", "drawer.ini.tmp"),
            ("drawer-history.tsv", "drawer-history.lock", "drawer-history.tmp"),
            ("drawer-searches.txt", "drawer-searches.lock", "drawer-searches.tmp"),
            ("drawer-bias.tsv", "drawer-bias.lock", "drawer-bias.tmp"),
            ("drawer-usage.ini", "drawer-usage.ini.lock", "drawer-usage.ini.tmp"),
            ("history.jsonl", "history.lock", "history.tmp"),
        ] {
            let path = Path::new(r"C:\a.b").join(file);
            assert_eq!((beside(&path, "lock"), beside(&path, "tmp")), (path.with_file_name(lock), path.with_file_name(tmp)));
        }
    }

    #[test]
    fn waits_for_whoever_has_the_lock() {
        let t = Temp::new("lock");
        put(&t.file(), "old\n").unwrap();
        // As the settings and the search ranks did it themselves.
        let theirs = File::options().write(true).create(true).truncate(false).open(t.0.join("list.lock")).unwrap();
        theirs.lock().unwrap();
        std::thread::scope(|s| {
            let ours = s.spawn(|| append(&t.file(), "ours"));
            std::thread::sleep(Duration::from_millis(100));
            assert!(!ours.is_finished());
            fs::write(t.file(), "theirs\n").unwrap();
            drop(theirs);
        });
        assert_eq!(fs::read(t.file()).unwrap(), b"theirs\nours\n");
    }

    #[test]
    fn no_edit_is_lost_among_threads() {
        let t = Temp::new("threads");
        std::thread::scope(|s| {
            for i in 0..8 {
                let file = t.file();
                s.spawn(move || (0..10).for_each(|n| append(&file, &format!("{i}-{n}"))));
            }
        });
        let text = read(&t.file()).unwrap().unwrap();
        let lines: std::collections::HashSet<_> = text.lines().collect();
        assert_eq!((lines.len(), text.lines().count()), (80, 80));
    }

    /// What `no_edit_is_lost_among_processes` runs in others; nothing by itself.
    const CHILD: &str = "DRAWER_STORAGE_CHILD";

    #[test]
    fn edits_as_another_process() {
        let Some(path) = std::env::var_os(CHILD) else { return };
        (0..15).for_each(|n| append(Path::new(&path), &format!("{}-{n}", std::process::id())));
    }

    #[test]
    fn no_edit_is_lost_among_processes() {
        let t = Temp::new("processes");
        let test = concat!(module_path!(), "::edits_as_another_process").split_once("::").unwrap().1;
        let mut others: Vec<_> = (0..3)
            .map(|_| {
                let mut c = std::process::Command::new(std::env::current_exe().unwrap());
                c.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
                c.args(["--exact", test]).env(CHILD, t.file()).stdout(std::process::Stdio::null()).spawn().unwrap()
            })
            .collect();
        (0..15).for_each(|n| append(&t.file(), &format!("here-{n}")));
        assert!(others.iter_mut().all(|c| c.wait().unwrap().success()));
        let text = read(&t.file()).unwrap().unwrap();
        let lines: std::collections::HashSet<_> = text.lines().collect();
        assert_eq!((lines.len(), text.lines().count()), (60, 60));
    }
}
