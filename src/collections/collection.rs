//! The list in memory, and changing it: a transaction on what's on disk.

use super::change::{Change, Cleared, Names, Outcome, Refusal};
use super::files;
use super::record::{is_id, some_id, Record};
use super::rows::Rows;
use crate::base::storage::{self, StorageError};
use std::collections::HashSet;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

/// How an entry's files go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Removal {
    /// Once the list without it is saved. The entry goes also if one is open in
    /// another program; that one is tried again with the next change.
    AfterSave,
    /// They're renamed first, and deleted once the list without it is saved. An
    /// entry with a file in use stays.
    SetAside,
}

/// A collection's own rules. The rest are in the module's description.
pub trait Policy: Sized + Send + 'static {
    type Record: Record;

    const NAMES: Names;
    /// The list's file, a `.jsonl`: `storage` gives those a temporary file
    /// that no other writer opens.
    const LIST: &'static str = "history.jsonl";
    /// Every file an entry can have is `<id>.` and one of these.
    const FILES: &'static [&'static str] = &[];
    const REMOVAL: Removal = Removal::AfterSave;
    /// Whether a missing list is an empty one until one was seen. If not, it's
    /// always one that's gone: someone else makes the first.
    const BEGINS: bool = true;
    /// Whether `recover` has something to do.
    const RECOVERS: bool = false;

    /// Why something wasn't done, for the user.
    fn says(why: &Refusal) -> String {
        why.about(&Self::NAMES)
    }

    /// Whether the user wants it kept: it's not trimmed, nor cleared.
    fn stays(&self, _: &Self::Record) -> bool {
        false
    }

    /// Whether it's being worked on, and can't go now.
    fn busy(&self, _: &Self::Record) -> bool {
        false
    }

    /// The ids of those that are too many. `keep` is what the user asked for,
    /// never a default for what couldn't be read. Whatever it says, the ones
    /// that `stays` or are `busy` don't go.
    fn trim(&self, entries: &[Self::Record], keep: usize) -> Vec<String> {
        entries.iter().filter(|e| !self.stays(e)).skip(keep.max(1)).map(|e| e.id().into()).collect()
    }

    /// Finishes or takes back what a crash cut off. When it's opened, and only
    /// while no other process has it open.
    fn recover(&self, _: &mut Tx<Self>) -> Result<(), Refusal> {
        Ok(())
    }
}

/// A list with these entries, as its file has it. None if it couldn't be read
/// back.
pub fn to_text<P: Policy>(entries: Vec<P::Record>, dir: &Path) -> Option<String> {
    let mut rows = Rows::default();
    rows.records = entries;
    rows.write(dir)
}

/// The list as saved, for who only shows it; None if there's none.
pub fn read<P: Policy>(dir: &Path) -> Result<Option<Vec<P::Record>>, Refusal> {
    match storage::read(&dir.join(P::LIST)).map_err(Refusal::List)? {
        None => Ok(None),
        Some(text) => Rows::parse(&text, dir).map(|rows| Some(rows.records)).map_err(Refusal::Damaged),
    }
}

/// A file, and its stem: it goes unless the list on disk has an entry with it.
type Owed = (String, PathBuf);

pub struct Collection<P: Policy> {
    dir: PathBuf,
    policy: P,
    /// As it was on disk when last read or saved.
    rows: Rows<P::Record>,
    /// There was a list: if it isn't there now, someone took it away.
    seen: bool,
    /// What couldn't be deleted yet.
    owed: Vec<Owed>,
    /// Locked, shared, for as long as this is open.
    _in_use: Option<File>,
}

/// The list as a change makes it. Nothing is saved until all of it worked.
pub struct Tx<'a, P: Policy> {
    dir: &'a Path,
    policy: &'a P,
    rows: Rows<P::Record>,
    /// The stems it had on disk; None if there's no list.
    listed: Option<HashSet<String>>,
    staged: &'a mut Staged,
    changed: bool,
    short: Option<Refusal>,
}

/// Files a change wrote or takes away.
#[derive(Default)]
struct Staged {
    owed: Vec<Owed>,
    aside: bool,
}

impl<P: Policy> Collection<P> {
    /// Fails if there's a list that can't be read, rather than start an empty
    /// one over it. Writes only what `recover` changes.
    pub fn open(dir: PathBuf, policy: P) -> Result<Self, Refusal> {
        Self::recover(dir, policy, &mut false)
    }

    /// The same. `changed`: the list on disk is another one now, also if it
    /// can't be opened after all.
    pub(super) fn recover(dir: PathBuf, policy: P, changed: &mut bool) -> Result<Self, Refusal> {
        assert!(P::LIST.ends_with(".jsonl") && !P::FILES.iter().any(|f| f.ends_with("gone")));
        std::fs::create_dir_all(&dir).map_err(Refusal::File)?;
        let in_use = if P::RECOVERS { Some(in_use(&dir).map_err(Refusal::File)?) } else { None };
        let alone = match in_use.as_ref().map(File::try_lock) {
            Some(Ok(())) => true,
            // Another process may be in the middle of something. That isn't cut
            // off, and looks just the same.
            None | Some(Err(TryLockError::WouldBlock)) => false,
            Some(Err(TryLockError::Error(e))) => return Err(Refusal::File(e)),
        };
        let mut c = Collection { dir, policy, rows: Rows::default(), seen: false, owed: Vec::new(), _in_use: in_use };
        let recovered = c.edit(|tx| if alone { tx.policy.recover(tx) } else { Ok(()) }).outcome;
        *changed = recovered.saved();
        recovered.whole()?;
        if let Some(lock) = &c._in_use {
            if alone {
                lock.unlock().map_err(Refusal::File)?;
            }
            lock.lock_shared().map_err(Refusal::File)?;
        }
        Ok(c)
    }

    /// As of the last change, or [`reload`](Self::reload).
    pub fn entries(&self) -> &[P::Record] {
        &self.rows.records
    }

    pub fn get(&self, id: &str) -> Option<&P::Record> {
        self.rows.get(id)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn policy(&self) -> &P {
        &self.policy
    }

    /// For an entry whose files take a while to write: they're there first, and
    /// then it's added. In a change, [`Tx::new_id`].
    pub fn new_id(&self) -> String {
        new_id::<P>(&self.dir, &self.rows)
    }

    /// Another process may have changed it. Tells if one did.
    pub fn reload(&mut self) -> Result<bool, Refusal> {
        let text = storage::read(&self.list()).map_err(|e| self.unread(e))?;
        let now = self.parse(text.as_deref())?;
        let other = now.records != self.rows.records;
        self.rows = now;
        Ok(other)
    }

    /// `change` gets the list as it is on disk now, to itself. What it makes of
    /// it is saved, entirely or not at all; if it fails, nothing is, and the
    /// files are as they were.
    ///
    /// It can't change the same collection again inside: it would wait for
    /// itself.
    pub fn edit<T>(&mut self, change: impl FnOnce(&mut Tx<P>) -> Result<T, Refusal>) -> Change<T> {
        let mut refresh = false;
        let mut staged = Staged::default();
        let mut refused = None;
        let mut done = None;
        let mut wanted = None;
        let saved = storage::edit(&self.list(), |old| {
            let run = || {
                // Whatever is wrong with the list, a window shows another one.
                let fresh = self.parse(old).inspect_err(|_| refresh = true)?;
                refresh = fresh.records != self.rows.records;
                self.rows = fresh.clone();
                self.settle(old.is_some())?;
                let listed = old.map(|_| self.rows.records.iter().filter_map(|r| r.stem().map(String::from)).collect());
                let mut tx = Tx { dir: &self.dir, policy: &self.policy, rows: fresh, listed, staged: &mut staged, changed: false, short: None };
                let value = change(&mut tx)?;
                let Tx { rows, changed, short, .. } = tx;
                let text = if changed { Some(rows.write(&self.dir).ok_or(Refusal::Unreadable)?) } else { None };
                done = Some((value, rows, short));
                Ok(text.filter(|t| t != old.unwrap_or_default()))
            };
            match run() {
                Ok(Some(text)) => {
                    wanted = Some(text.clone());
                    Ok(text)
                }
                Ok(None) => Err(String::new()), // refused, so nothing is written
                Err(why) => {
                    refused = Some(why);
                    Err(String::new())
                }
            }
        });
        let mut written = saved.is_ok();
        match saved {
            Ok(()) => wanted = None,
            Err(StorageError::Refused(why)) if why.is_empty() => {} // `refused` says why
            Err(StorageError::Refused(why)) => refused = Some(why.into()), // nobody may write it now
            Err(e) => {
                refresh |= matches!(e, StorageError::Read { .. });
                refused = Some(self.unread(e));
            }
        }
        let done = done.map(|(value, rows, short)| {
            if written {
                self.seen = true;
                self.rows = rows;
            }
            (value, short)
        });
        // What the list on disk has, stays; also if saving it failed, or seemed
        // to. Another process may have changed it since, so it's read again.
        self.owed.append(&mut staged.owed);
        if written {
            let rows = &self.rows;
            self.owed.retain(|(stem, _)| !rows.holds(stem));
        }
        if staged.aside || wanted.is_some() || !self.owed.is_empty() {
            match self.finish(wanted.as_deref()) {
                Ok(ours) => written |= ours,
                // The next change does it.
                Err(why) => {
                    refresh |= wanted.is_some();
                    crate::log!("{}: could not finish with files: {why:?}", P::NAMES.all);
                }
            }
        }
        let outcome = match (refused, done) {
            (None, Some((value, None))) if !written => Outcome::Unchanged(value),
            (None, Some((_, Some(why)))) if !written => Outcome::Refused(why),
            (_, Some((value, short))) if written => match short {
                None => Outcome::Committed(value),
                Some(why) => Outcome::Partial(value, why),
            },
            (why, _) => Outcome::Refused(why.unwrap_or(Refusal::Stopped)),
        };
        Change { outcome, refresh: refresh || written }
    }

    /// After a change with files, or one that couldn't be saved. Tells if the
    /// list is what it `wanted` after all.
    fn finish(&mut self, wanted: Option<&str>) -> Result<bool, Refusal> {
        let mut result = Ok(false);
        let read = storage::edit(&self.list(), |now| {
            result = self.parse(now).and_then(|rows| {
                self.rows = rows;
                let mut owed = std::mem::take(&mut self.owed);
                owed.retain(|(stem, file)| !self.rows.holds(stem) && files::delete(file).is_err());
                self.owed = owed;
                if !self.owed.is_empty() {
                    crate::log!("{}: {} files are in use, to be deleted later", P::NAMES.all, self.owed.len());
                }
                self.settle(now.is_some())?;
                Ok(wanted.is_some() && now == wanted)
            });
            Err(String::new()) // it only looks
        });
        match read {
            Err(StorageError::Refused(_)) | Ok(()) => result,
            Err(e) => Err(self.unread(e)),
        }
    }

    fn list(&self) -> PathBuf {
        self.dir.join(P::LIST)
    }

    fn parse(&mut self, text: Option<&str>) -> Result<Rows<P::Record>, Refusal> {
        match text {
            Some(text) => {
                self.seen = true;
                Rows::parse(text, &self.dir).map_err(Refusal::Damaged)
            }
            None if self.seen || !P::BEGINS => Err(Refusal::Lost),
            None => Ok(Rows::default()),
        }
    }

    /// A list that can't be read is there.
    fn unread(&mut self, e: StorageError) -> Refusal {
        self.seen |= matches!(e, StorageError::Read { .. });
        Refusal::List(e)
    }

    /// The files set aside; only with the list locked and just read.
    fn settle(&self, listed: bool) -> Result<(), Refusal> {
        if P::REMOVAL == Removal::SetAside {
            let left = files::settle(&self.dir, P::FILES, listed, |stem| self.rows.holds(stem)).map_err(Refusal::File)?;
            if left > 0 {
                crate::log!("{}: {left} files set aside are in use", P::NAMES.all);
            }
        }
        Ok(())
    }

    // What every collection does.

    /// A new one comes first; then those past `keep` go. None: it isn't known
    /// how many the user wants, so all stay.
    pub fn add(&mut self, new: P::Record, keep: Option<usize>) -> Change<()> {
        self.edit(|tx| {
            tx.insert_first(new)?;
            tx.trim(keep);
            Ok(())
        })
    }

    pub fn update(&mut self, id: &str, f: impl FnOnce(&mut P::Record)) -> Change<()> {
        self.edit(|tx| tx.update(id, f))
    }

    pub fn remove(&mut self, id: &str) -> Change<()> {
        self.edit(|tx| tx.remove(id).map(|_| ()))
    }

    /// Everything but the kept, and what's being worked on.
    pub fn clear(&mut self) -> Change<Cleared> {
        self.edit(|tx| Ok(tx.clear()))
    }
}

impl<P: Policy> Tx<'_, P> {
    pub fn entries(&self) -> &[P::Record] {
        &self.rows.records
    }

    pub fn get(&self, id: &str) -> Option<&P::Record> {
        self.rows.get(id)
    }

    pub fn dir(&self) -> &Path {
        self.dir
    }

    /// Whether there's a list on disk. Without one, files that no entry has
    /// don't mean that their entries were removed.
    pub fn has_list(&self) -> bool {
        self.listed.is_some()
    }

    fn at(&self, id: &str) -> Result<usize, Refusal> {
        self.rows.records.iter().position(|r| r.id() == id).ok_or(Refusal::Missing)
    }

    fn check_new(&self, r: &P::Record) -> Result<(), Refusal> {
        if is_id(r.id()) && self.get(r.id()).is_none() { Ok(()) } else { Err(Refusal::Unreadable) }
    }

    pub fn insert_first(&mut self, r: P::Record) -> Result<(), Refusal> {
        self.check_new(&r)?;
        self.rows.records.insert(0, r);
        self.changed = true;
        Ok(())
    }

    /// As the oldest.
    pub fn insert_last(&mut self, r: P::Record) -> Result<(), Refusal> {
        self.check_new(&r)?;
        self.rows.records.push(r);
        self.changed = true;
        Ok(())
    }

    pub fn to_front(&mut self, id: &str) -> Result<(), Refusal> {
        let at = self.at(id)?;
        self.rows.records[..=at].rotate_right(1);
        self.changed = true;
        Ok(())
    }

    /// Equal ones stay in their order.
    pub fn sort_by_key<K: Ord>(&mut self, key: impl FnMut(&P::Record) -> K) {
        self.rows.records.sort_by_key(key);
        self.changed = true;
    }

    /// It gets another stem: the files with the one before go once that's saved.
    pub fn update<T>(&mut self, id: &str, f: impl FnOnce(&mut P::Record) -> T) -> Result<T, Refusal> {
        let at = self.at(id)?;
        let mut new = self.rows.records[at].clone();
        let value = f(&mut new);
        if new.id() != id {
            return Err(Refusal::Unreadable); // what points at it would be lost
        }
        if new.stem() != self.rows.records[at].stem() {
            self.let_go(at)?;
        }
        self.rows.records[at] = new;
        self.changed = true;
        Ok(value)
    }

    /// Drops what the list on disk has in `field` of an entry, unless the entry
    /// writes one itself. Fields it doesn't know stay otherwise: this is for
    /// what a change makes untrue.
    pub fn forget(&mut self, id: &str, field: &str) {
        self.changed |= self.rows.forget(id, field);
    }

    /// Takes it out, a kept one too, and its files once that's saved.
    pub fn remove(&mut self, id: &str) -> Result<P::Record, Refusal> {
        let at = self.at(id)?;
        if self.policy.busy(&self.rows.records[at]) {
            return Err(Refusal::Busy);
        }
        self.let_go(at)?;
        self.changed = true;
        Ok(self.rows.records.remove(at))
    }

    /// The files of the entry there go once the list is saved, if no other
    /// entry has them too.
    fn let_go(&mut self, at: usize) -> Result<(), Refusal> {
        let Some(stem) = self.rows.records[at].stem() else { return Ok(()) };
        if self.rows.records.iter().enumerate().any(|(i, r)| i != at && r.stem() == Some(stem)) {
            return Ok(());
        }
        if P::REMOVAL == Removal::SetAside {
            self.staged.aside = true;
            files::set_aside(self.dir, P::FILES, stem).map_err(|_| Refusal::InUse)?;
        }
        self.staged.owed.extend(P::FILES.iter().map(|what| (stem.to_string(), files::path(self.dir, stem, what))));
        Ok(())
    }

    /// Those past `keep` go ([`Policy::trim`]); one in use waits for the next
    /// time. None: it isn't known how many the user wants, so all stay.
    /// Returns how many went.
    pub fn trim(&mut self, keep: Option<usize>) -> usize {
        let Some(keep) = keep else { return 0 };
        let ids = self.policy.trim(self.entries(), keep);
        ids.iter().filter(|id| self.get(id).is_some_and(|e| !self.policy.stays(e)) && self.remove(id).is_ok()).count()
    }

    /// Everything but the kept, and what's being worked on. If some are in use,
    /// the change is a partial one.
    pub fn clear(&mut self) -> Cleared {
        let mut done = Cleared::default();
        let mut ids: Vec<String> = Vec::new();
        for e in self.entries() {
            if self.policy.stays(e) {
                done.kept += 1;
            } else if self.policy.busy(e) {
                done.busy += 1;
            } else {
                ids.push(e.id().into());
            }
        }
        done.gone = ids.iter().filter(|id| self.remove(id).is_ok()).count();
        done.in_use = ids.len() - done.gone;
        if done.in_use > 0 {
            self.fell_short(Refusal::SomeInUse(done.in_use));
        }
        done
    }

    /// The rest is still to be saved, but the user should hear of this.
    pub fn fell_short(&mut self, why: impl Into<Refusal>) {
        self.short = Some(why.into());
    }

    /// For an entry, or for its files.
    pub fn new_id(&self) -> String {
        new_id::<P>(self.dir, &self.rows)
    }

    /// Where a file of an entry is, or would be. For reading: `write_file`
    /// makes them.
    pub fn file(&self, stem: &str, what: &str) -> PathBuf {
        files::path(self.dir, stem, what)
    }

    /// A file for an entry that's still to be added. It's on disk before the
    /// list is, and goes again if the entry isn't saved. Entries that are in
    /// the list on disk have their files until another list is saved, so
    /// those can't be written.
    pub fn write_file(&mut self, stem: &str, what: &str, bytes: &[u8]) -> Result<PathBuf, Refusal> {
        if !is_id(stem) || !P::FILES.contains(&what) || self.listed.as_ref().is_some_and(|l| l.contains(stem)) {
            return Err(Refusal::Request);
        }
        let path = self.file(stem, what);
        files::create(&path, bytes).map_err(Refusal::File)?;
        self.staged.owed.push((stem.into(), path.clone()));
        Ok(path)
    }

    /// The files that no entry has, as stem and what: of an entry that was never
    /// saved, or of a list that's gone. For `recover`; they aren't deleted.
    pub fn strays(&self) -> Result<Vec<(String, &'static str)>, Refusal> {
        let all = files::all(self.dir, P::FILES).map_err(Refusal::File)?;
        Ok(all.into_iter().filter(|f| !f.aside && !self.rows.holds(&f.id)).map(|f| (f.id, f.what)).collect())
    }
}

/// For an entry kept in a folder without a list, its files as in one with it.
pub fn loose_id<P: Policy>(dir: &Path) -> String {
    new_id::<P>(dir, &Rows::default())
}

fn new_id<P: Policy>(dir: &Path, rows: &Rows<P::Record>) -> String {
    loop {
        let id = some_id();
        if rows.get(&id).is_none() && !rows.holds(&id) && !files::any(dir, P::FILES, &id) {
            return id;
        }
    }
}

fn in_use(dir: &Path) -> std::io::Result<File> {
    File::options().write(true).create(true).truncate(false).open(dir.join("in-use.lock"))
}
