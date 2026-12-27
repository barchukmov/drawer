//! The files of entries: `<id>.<what>` beside the list, each `what` one of the
//! collection's. A name that isn't such is never touched.

use super::record::is_id;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) type Kinds = &'static [&'static str];

pub(super) fn path(dir: &Path, id: &str, what: &str) -> PathBuf {
    dir.join(format!("{id}.{what}"))
}

/// Where a file waits until the list without its entry is saved. A single one
/// is `<id>.gone`, as dictation always called it.
fn aside(dir: &Path, kinds: Kinds, id: &str, what: &str) -> PathBuf {
    if kinds.len() == 1 { path(dir, id, "gone") } else { path(dir, id, &format!("{what}.gone")) }
}

pub(super) struct Found {
    pub id: String,
    pub what: &'static str,
    pub path: PathBuf,
    pub aside: bool,
}

/// The files in the folder that are, or were, an entry's.
pub(super) fn all(dir: &Path, kinds: Kinds) -> io::Result<Vec<Found>> {
    let mut found = Vec::new();
    for f in fs::read_dir(dir)? {
        let f = f?;
        let name = f.file_name();
        let Some((id, rest)) = name.to_str().and_then(|n| n.split_once('.')).filter(|(id, _)| is_id(id)) else { continue };
        let (what, aside) = match rest.strip_suffix("gone") {
            Some("") => (kinds.first(), true),
            Some(what) => (kinds.iter().find(|k| what.strip_suffix('.') == Some(k)), true),
            None => (kinds.iter().find(|k| **k == rest), false),
        };
        if let Some(what) = what {
            found.push(Found { id: id.into(), what, path: f.path(), aside });
        }
    }
    Ok(found)
}

/// Whether an entry with this id would find files there already. If that can't
/// be told, [`create`] still writes over none.
pub(super) fn any(dir: &Path, kinds: Kinds, id: &str) -> bool {
    let there = |p: PathBuf| p.try_exists().unwrap_or(false);
    kinds.iter().any(|what| there(path(dir, id, what)) || there(aside(dir, kinds, id, what)))
}

/// A new file, entirely on disk: the list that names it may be saved next.
/// Never over one that's there. Half of one doesn't stay.
pub(super) fn create(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() {
        let _ = fs::remove_file(path);
    }
    written
}

/// Takes the entry's files out of the way, those that are there: all of them,
/// or none if one is in use. The next [`settle`] says what becomes of them.
pub(super) fn set_aside(dir: &Path, kinds: Kinds, id: &str) -> io::Result<()> {
    let mut moved = Vec::new();
    for what in kinds {
        let (from, to) = (path(dir, id, what), aside(dir, kinds, id, what));
        match patiently(|| rename_new(&from, &to)) {
            Ok(()) => moved.push((from, to)),
            // Not there, or an older one waits there: this one is deleted
            // where it is, then.
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::AlreadyExists) => {}
            Err(e) => {
                for (from, to) in moved {
                    let _ = patiently(|| rename_new(&to, &from)); // or `settle` does it
                }
                return Err(e);
            }
        }
    }
    Ok(())
}

/// What was set aside comes back if the list has its entry, or if there's no
/// list to say (`listed`); else it goes. Only with the list locked and just
/// read. Returns how many couldn't, for the next time.
///
/// Without a list it can't wait: the one written next wouldn't have the entry,
/// and so would have the file deleted.
pub(super) fn settle(dir: &Path, kinds: Kinds, listed: bool, has: impl Fn(&str) -> bool) -> io::Result<usize> {
    let mut left = 0;
    let mut wait = |e| {
        left += 1;
        if listed { Ok(()) } else { Err(e) }
    };
    match all(dir, kinds) {
        Err(e) => wait(e)?,
        Ok(found) => {
            for f in found.into_iter().filter(|f| f.aside) {
                let done = if listed && !has(&f.id) {
                    delete(&f.path)
                } else {
                    let to = path(dir, &f.id, f.what);
                    // One that's there again is the entry's; the other stays, too.
                    to.try_exists().and_then(|there| if there { Ok(()) } else { patiently(|| rename_new(&f.path, &to)) })
                };
                done.or_else(&mut wait)?;
            }
        }
    }
    Ok(left)
}

/// It may be gone already.
pub(super) fn delete(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `fs::rename` would replace a file that's there.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    if to.try_exists()? {
        return Err(ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

/// A window that's playing it stops first, which takes a moment, and a virus
/// scanner may be reading it: longer than `storage` waits for a list.
fn patiently(mut f: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 0..10 {
        match f() {
            Err(e) if !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::AlreadyExists) => std::thread::sleep(Duration::from_millis(20)),
            r => return r,
        }
    }
    f()
}
