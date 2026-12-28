//! Moves the saved items out of drawer.ini into a list of their own (`store`),
//! and has all that points at one know it by its id.
//!
//! It happens once, as the tray starts, before any window or thread that writes.
//! Four files change, and it may be cut off anywhere:
//!
//! 1. Every other writer is out: other Drawers have ended, each file's lock is
//!    ours, and `base::gate` refuses edits until the journal says it's done.
//! 2. All of it is read and worked out before anything is written. What's
//!    damaged, or could mean two things, stops it here.
//! 3. The files are copied to a dated folder (`backup`), and read back.
//! 4. The journal gets that folder and an id for each item. From now on that's
//!    what counts, whatever happens: the same copy and the same ids.
//! 5. From the copy, the new files are made again and take the old ones' places:
//!    the items first and drawer.ini last. So it either still has the items, or
//!    they're in their list.
//! 6. All is read back and compared, and the journal says it's done.
//!
//! Someone may go back to an older build with that copy, and have saved items in
//! drawer.ini again. The next start then moves those as well: they go after the
//! ones in the list, which stay as they are. One that's the same as one there
//! is that one, and what points at it does so again.
//!
//! A file is only replaced if it's still what was copied, or already what it
//! should be. If it's neither, someone else wrote it, and the user is asked.
//!
//! Nothing here logs a name, a text or a path.

mod backup;
#[cfg(test)]
mod tests;

use self::backup::{Backup, Kind};
use super::legacy::{self, LegacyError};
use super::store::{self, SavedId, SavedItem};
use super::Now;
use crate::base::gate::{self, BIAS, HISTORY, INDEX, INI, SAVED};
use crate::base::notices::{self, Button, Problem};
use crate::base::storage::{self, Held, StorageError};
use crate::collections::{Policy as _, Record as _, Refusal};
use crate::core::saved_migration::{self as refs, Files, Missing};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const VERSION: u32 = 1;
/// For an edit that's being made, by another process.
const PATIENCE: Duration = Duration::from_secs(5);

/// What went wrong: `kind` is for the log, `text` for the user.
pub struct Why {
    kind: &'static str,
    text: String,
    /// The file to look at, as in `gate`.
    file: Option<&'static str>,
}

impl Why {
    fn new(kind: &'static str, text: impl Into<String>) -> Why {
        Why { kind, text: text.into(), file: None }
    }

    fn at(self, file: &'static str) -> Why {
        Why { file: Some(file), ..self }
    }
}

impl fmt::Debug for Why {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.kind)
    }
}

/// How it stands with the move as the tray starts.
pub enum Outcome {
    /// This build doesn't move them.
    Off,
    /// It was done before, or there was nothing to move.
    Done,
    Moved(Moved),
    /// The backup is back, which was cut off the last time.
    Restored(Replaced),
    /// Another Drawer is moving them, so this one needn't start.
    Elsewhere,
    /// It isn't done, and the files can't be written until it is. With `open`
    /// they can: it was done before, and there's no telling whether an older
    /// build has saved items in drawer.ini since.
    Blocked { why: Why, backup: Option<PathBuf>, look: Option<PathBuf>, open: bool },
}

pub struct Moved {
    items: usize,
    /// What pointed at items that were gone already.
    missing: usize,
    backup: PathBuf,
    /// There were others in the list already.
    again: bool,
}

/// The folder with what there was when a backup was put back over it.
pub struct Replaced(PathBuf);

/// Without the path: this may end up in the log.
impl fmt::Debug for Replaced {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Replaced")
    }
}

impl Replaced {
    /// What a restored backup means, for the user.
    pub fn notice(&self) -> Problem {
        let name = self.0.file_name().unwrap_or_default().to_string_lossy();
        let text = format!(
            "Backup restored\nYour files are as they were before the saved items were moved. What you had since is kept in {}\\{name}. Drawer tries again when it's restarted.",
            backup::FOLDER
        );
        Problem::new(text, Button::ShowFile(self.0.clone()))
    }
}

impl Outcome {
    /// What the user should hear.
    pub fn notice(&self) -> Option<(Problem, notices::Kind)> {
        Some(match self {
            Outcome::Off | Outcome::Done | Outcome::Elsewhere => return None,
            Outcome::Moved(m) => {
                let what = if m.again {
                    "Saved items from an older Drawer were added\nNew ones are at the end of your list."
                } else {
                    "Saved items have moved\nThey have a file of their own now."
                };
                let text = format!("{what} The files as they were, with your keys in them, are in drawer-backup.");
                (Problem::new(text, Button::ShowFile(m.backup.clone())), notices::Kind::News)
            }
            Outcome::Restored(replaced) => (replaced.notice(), notices::Kind::News),
            Outcome::Blocked { why, backup, look, open } => {
                let text = if *open {
                    format!("Couldn't look for saved items of an older Drawer\n{} Restart Drawer to try again.", why.text)
                } else {
                    format!("Saved items couldn't be moved\n{} Until they are, settings and search preferences can't be changed.", why.text)
                };
                let button = if backup.is_some() { Some(Button::RestoreSaved) } else { look.clone().map(Button::ShowFile) };
                (Problem { text, button }, notices::Kind::Error)
            }
        })
    }
}

/// For the log.
impl fmt::Debug for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Outcome::Off => f.write_str("left where they are"),
            Outcome::Done => f.write_str("moved already"),
            Outcome::Moved(m) => write!(f, "moved {}; {} references were to missing ones", m.items, m.missing),
            Outcome::Restored(_) => f.write_str("the backup is back"),
            Outcome::Elsewhere => f.write_str("another Drawer is moving them"),
            Outcome::Blocked { why, backup, .. } => write!(f, "not moved ({why:?}), with {} backup", if backup.is_some() { "a" } else { "no" }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Moving,
    /// As `gate::DONE`.
    Done,
    Restoring,
    /// As `gate::RESTORED`.
    Restored,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    state: State,
    /// The folder in `drawer-backup`; None if there was nothing to move.
    backup: Option<String>,
    /// Each item's name and id, in their order. Not needed once it's done.
    items: Vec<(String, String)>,
    /// The files that are in place, as in `gate`.
    published: Vec<String>,
    /// With `Restored`: there's a list all the same, from a move before, and
    /// what's in drawer.ini goes to it.
    #[serde(default)]
    again: bool,
    /// The folder in `drawer-backup` with what a restored backup replaced.
    #[serde(default)]
    replaced: Option<String>,
}

/// The files that aren't the items' own; None if there's none.
#[derive(Clone, PartialEq)]
pub struct Set {
    pub ini: Option<Vec<u8>>,
    pub bias: Option<Vec<u8>>,
    pub history: Option<Vec<u8>>,
}

impl Set {
    /// No drawer.ini is one with nothing in it, to who changes it.
    fn files(&self) -> Files<&[u8]> {
        Files { ini: self.ini.as_deref().unwrap_or_default(), bias: self.bias.as_deref(), history: self.history.as_deref() }
    }
}

/// All the new files, before any is written.
pub struct Stage {
    /// All in the list, also those that were there before.
    pub items: Vec<SavedItem>,
    pub files: Set,
    /// Of those that move.
    ids: Vec<(String, String)>,
    index: String,
    /// The ids there were, if there was a list.
    others: Option<HashSet<String>>,
    missing: Missing,
}

/// The files, for ourselves.
struct Locks {
    ini: Held,
    bias: Held,
    history: Held,
    index: Held,
}

impl Locks {
    fn read(&self) -> Result<Set, Why> {
        let read = |held: &Held, file| held.read().map_err(|e| unread(e, file));
        Ok(Set { ini: read(&self.ini, INI)?, bias: read(&self.bias, BIAS)?, history: read(&self.history, HISTORY)? })
    }

    fn index(&self) -> Result<Option<Vec<u8>>, Why> {
        self.index.read().map_err(|e| unread(e, INDEX))
    }
}

fn unread(e: StorageError, file: &'static str) -> Why {
    Why::new("file not read", format!("{}.", e.about(file).trim_end_matches('.'))).at(file)
}

fn unsaved(e: StorageError, file: &'static str) -> Why {
    match &e {
        StorageError::Write { error, .. } if error.kind() == ErrorKind::TimedOut => {
            Why::new("file in use", format!("Another program is using {file}. Close it and restart Drawer."))
        }
        _ => Why::new("file not saved", format!("{}.", e.about(file).trim_end_matches('.'))),
    }
}

fn changed() -> Why {
    Why::new("files changed meanwhile", "Something else changed the files while they were being moved.")
}

const DAMAGED: &str = "journal damaged";

fn damaged() -> Why {
    Why::new(DAMAGED, "Drawer's notes on the move (drawer-migration.json) are damaged.")
}

fn mistake() -> Why {
    Why::new("the new files would be damaged", "The new files couldn't be read back.")
}

fn references(e: refs::Error) -> Why {
    use refs::{Error, File};
    let name = |f| match f {
        File::Ini => INI,
        File::Bias => BIAS,
        File::History => HISTORY,
    };
    match e {
        Error::Damaged(f, line) => Why::new("file damaged", format!("Line {line} of {} is damaged.", name(f))).at(name(f)),
        Error::UnknownId(f, line) => Why::new("unknown item", format!("Line {line} of {} is for a saved item that Drawer doesn't know.", name(f))).at(name(f)),
        Error::Changed(_) => changed(),
        Error::InvalidAssignment(_) | Error::WrongMap | Error::WrongMissingCount => mistake(),
    }
}

/// The move itself, in the folder of the exe or a test's.
struct Mover {
    root: PathBuf,
    patience: Duration,
}

fn here() -> Result<Mover, Why> {
    let root = gate::here().map_err(|e| Why::new("folder unknown", format!("Drawer's folder can't be found: {e}.")))?;
    Ok(Mover { root, patience: PATIENCE })
}

/// In the tray, before anything reads the settings. `alone` waits for other
/// Drawers from a folder to end, and tells whether they have. Takes no time
/// unless there's something to do.
pub fn at_startup(alone: impl FnOnce(&Path) -> bool) -> Outcome {
    let outcome = match here() {
        Ok(mover) => mover.run(gate::ENABLED, || alone(&mover.root)),
        Err(why) => Outcome::Blocked { why, backup: None, look: None, open: false },
    };
    if !matches!(outcome, Outcome::Off | Outcome::Done) {
        crate::log!("saved items: {outcome:?}");
    }
    outcome
}

/// For the button that offers it: puts the files back as they were before the
/// move, whether it's done or not. What's there now is kept in another folder.
/// Takes a while, so not on a UI thread.
pub fn restore() -> Result<Replaced, String> {
    let result = here().and_then(|mover| mover.restore());
    match &result {
        Ok(_) => crate::log!("saved items: the backup is back"),
        Err(why) => crate::log!("saved items: could not restore the backup ({why:?})"),
    }
    result.map_err(|why| format!("Could not restore the backup\n{}", why.text))
}

/// The items as they are now, wherever that is, to show or copy them. After the
/// move, that's their list, and it's an error if there's none. While they can't
/// be moved, it's what the move would come to, or all that can be read of them.
/// Reads files, and until they're moved perhaps many.
pub fn now() -> Result<Now, String> {
    here().and_then(|mover| mover.now()).map_err(|why| why.text)
}

impl Mover {
    fn now(&self) -> Result<Now, Why> {
        match self.journal().map(|j| j.map(|j| j.state)) {
            Ok(Some(State::Done)) => Ok(Now::listed(list(&self.saved())?.ok_or_else(|| bad_list(store::about(&Refusal::Lost)))?)),
            Ok(Some(State::Moving)) => self.planned().or_else(|_| self.as_they_are()),
            _ => self.as_they_are(),
        }
    }

    /// From [`view`](Self::view), which reads the whole backup: once for each
    /// state of the journal, as it's asked for at every search.
    fn planned(&self) -> Result<Now, Why> {
        static LAST: Mutex<Option<(PathBuf, Vec<u8>, Now)>> = Mutex::new(None);
        let journal = storage::bytes(&self.root.join(gate::JOURNAL)).map_err(|e| unread(e, gate::JOURNAL))?.ok_or_else(changed)?;
        let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, _, now)) = last.as_ref().filter(|(root, j, _)| *root == self.root && *j == journal) {
            return Ok(now.clone());
        }
        let stage = self.view()?.ok_or_else(changed)?;
        let names = stage.ids.into_iter().map(|(name, id)| Some((name, SavedId::parse(&id)?))).collect::<Option<_>>().ok_or_else(damaged)?;
        let now = Now { items: stage.items, names };
        *last = Some((self.root.clone(), journal, now.clone()));
        Ok(now)
    }

    /// Those in the list, if there's one, and those in drawer.ini. They have no
    /// ids yet, so they get their lines: nobody can save those anywhere, as the
    /// files are closed, and every process comes to the same.
    fn as_they_are(&self) -> Result<Now, Why> {
        let ini = storage::bytes(&self.root.join(INI)).map_err(|e| unread(e, INI))?.unwrap_or_default();
        let old = legacy::readable(&String::from_utf8_lossy(&ini), &self.saved());
        let mut items = match list(&self.saved()) {
            Err(why) if old.is_empty() => return Err(why),
            listed => listed.ok().flatten().unwrap_or_default(),
        };
        let mut names = Vec::new();
        let mut others: Vec<SavedItem> = items.clone();
        for t in old {
            let name = t.name.clone();
            // It may be in both, in the middle of a move or after going back.
            let id = match others.iter().position(|o| *o == t.clone().with_id(o.id.clone())) {
                Some(at) => others.remove(at).id,
                None => {
                    let id = SavedId::parse(&format!("0-{}", t.line)).ok_or_else(mistake)?;
                    items.push(t.with_id(id.clone()));
                    id
                }
            };
            names.push((name, id));
        }
        Ok(Now { items, names })
    }

    fn run(&self, enabled: bool, alone: impl FnOnce() -> bool) -> Outcome {
        if let Some(settled) = self.settled(enabled) {
            return settled;
        }
        let _ours = match gate::alone(&self.root) {
            Ok(Some(lock)) => lock,
            Ok(None) => return Outcome::Elsewhere,
            Err(e) => return self.blocked(Why::new("lock not made", format!("Drawer can't write to its own folder: {e}."))),
        };
        // It may just have been done.
        self.settled(enabled).unwrap_or_else(|| self.attempt(enabled, alone).unwrap_or_else(|why| self.blocked(why)))
    }

    /// None: there's something to do, or to tell.
    fn settled(&self, enabled: bool) -> Option<Outcome> {
        match self.journal().ok()?.map(|j| j.state) {
            // It says so also after someone went back to an older build.
            Some(State::Done) if !enabled || !self.legacy().unwrap_or(true) => Some(Outcome::Done),
            None | Some(State::Restored) if !enabled => Some(Outcome::Off),
            _ => None,
        }
    }

    /// Whether drawer.ini has saved items, also damaged ones.
    fn legacy(&self) -> Result<bool, Why> {
        let Some(ini) = storage::bytes(&self.root.join(INI)).map_err(|e| unread(e, INI))? else { return Ok(false) };
        Ok(match legacy::decode(&String::from_utf8_lossy(&ini), &self.saved()) {
            Ok(items) => !items.is_empty(),
            Err(LegacyError::NoSettings) => false,
            Err(_) => true,
        })
    }

    fn attempt(&self, enabled: bool, alone: impl FnOnce() -> bool) -> Result<Outcome, Why> {
        let mut journal = self.journal()?;
        if !enabled && journal.as_ref().is_some_and(|j| j.state == State::Moving) {
            return Err(Why::new("begun by another build", "Another version of Drawer began to move them. Start that one again, or restore the backup."));
        }
        if let Some(j) = journal.as_mut().filter(|j| j.state == State::Done) {
            if !self.legacy()? {
                return Ok(Outcome::Done);
            }
            // Until these are moved too, nobody writes: a save of the settings
            // could drop one it can't read.
            (j.state, j.again) = (State::Restored, true);
            self.save(j)?;
        }
        if !alone() {
            return Err(Why::new("another Drawer runs", "Another copy of Drawer is still running. Close it and restart Drawer."));
        }
        let locks = self.lock()?;
        match journal {
            Some(j) if j.state == State::Restoring => self.put_back(&locks, j).map(Outcome::Restored),
            Some(j) if j.state == State::Moving => self.publish(&locks, j),
            j => match self.plan(&locks, j)? {
                Some(j) => self.publish(&locks, j),
                None => Ok(Outcome::Done),
            },
        }
    }

    fn blocked(&self, why: Why) -> Outcome {
        let journal = self.journal();
        let open = matches!(&journal, Ok(Some(j)) if j.state == State::Done);
        let backup = match journal {
            Ok(Some(j)) if !open && j.state != State::Restored => j.backup,
            Err(why) if why.kind == DAMAGED => backup::latest(&self.root),
            _ => None,
        };
        let backup = backup.and_then(|name| Backup::open(&self.root, &name).ok()).map(|b| b.dir);
        let look = why.file.map(|f| self.root.join(f)).filter(|f| f.exists());
        Outcome::Blocked { why, backup, look, open }
    }

    fn saved(&self) -> PathBuf {
        self.root.join(SAVED)
    }

    /// None: no move was ever begun here.
    fn journal(&self) -> Result<Option<Journal>, Why> {
        let bytes = storage::bytes(&self.root.join(gate::JOURNAL)).map_err(|e| unread(e, gate::JOURNAL))?;
        let Some(bytes) = bytes else { return Ok(None) };
        #[derive(Deserialize)]
        struct Any {
            version: u32,
        }
        match serde_json::from_slice(&bytes) {
            Ok(Any { version }) if version > VERSION => Err(Why::new("journal of a newer build", "A newer version of Drawer moved them. Start that one again.")),
            Ok(Any { version: VERSION }) => serde_json::from_slice(&bytes).map(Some).map_err(|_| damaged()),
            _ => Err(damaged()),
        }
    }

    fn save(&self, journal: &Journal) -> Result<(), Why> {
        let text = serde_json::to_vec_pretty(journal).map_err(|_| mistake())?;
        storage::publish(&self.root.join(gate::JOURNAL), &text).map_err(|e| unsaved(e, gate::JOURNAL))
    }

    /// Always in this order.
    fn lock(&self) -> Result<Locks, Why> {
        std::fs::create_dir_all(self.saved()).map_err(|e| Why::new("folder not made", format!("Could not create the saved items' folder: {e}.")))?;
        let hold = |file| storage::hold(&self.root.join(file), self.patience).map_err(|e| unsaved(e, file));
        Ok(Locks { ini: hold(INI)?, bias: hold(BIAS)?, history: hold(HISTORY)?, index: hold(INDEX)? })
    }

    /// The journal of a new move, with nothing moved yet. None if there's
    /// nothing to move: then the list is there, too, and it's done.
    fn plan(&self, locks: &Locks, before: Option<Journal>) -> Result<Option<Journal>, Why> {
        let live = locks.read()?;
        let old = self.items(&live, &self.saved())?;
        let listed = locks.index()?.is_some();
        let before = before.filter(|j| listed && j.again);
        let again = before.is_some();
        // The backup there was stays the one to go back to.
        let nothing = Journal { version: VERSION, state: State::Done, backup: before.and_then(|j| j.backup), items: Vec::new(), published: Vec::new(), again: false, replaced: None };
        if again && old.is_empty() {
            self.save(&nothing)?;
            return Ok(None);
        }
        if listed && !again {
            // The journal is gone, say. If all is moved, that's fine; if not,
            // there's no telling which of the two are the user's items.
            if !old.is_empty() {
                let text = "There are saved items both in drawer.ini and in a list of their own, clipboard\\saved\\items.jsonl. Move one of the two files away and restart Drawer.";
                return Err(Why::new("two lists", text).at(INDEX));
            }
            are_whole(&list(&self.saved())?.ok_or_else(changed)?, &self.saved())?;
            self.save(&nothing)?;
            return Ok(None);
        }
        let ids = self.assign(&old, list(&self.saved())?.unwrap_or_default());
        // All of it, before anything is written.
        let stage = self.stage(&ids, &live, &self.saved())?;
        if !again && stage.items.is_empty() && stage.files == live {
            locks.index.replace(stage.index.as_bytes()).map_err(|e| unsaved(e, INDEX))?;
            self.save(&nothing)?;
            return Ok(None);
        }
        let backup = backup::make(&self.root, Kind::Before)?;
        let journal = Journal { state: State::Moving, backup: Some(backup), items: ids, ..nothing };
        self.save(&journal)?;
        Ok(Some(journal))
    }

    /// An id for each: a new one, or that of one of `others` that's just the
    /// same.
    fn assign(&self, old: &[legacy::Legacy], mut others: Vec<SavedItem>) -> Vec<(String, String)> {
        let taken: HashSet<String> = others.iter().map(|t| t.id.as_str().into()).collect();
        let new = || std::iter::repeat_with(|| SavedId::new(&self.saved())).find(|id| !taken.contains(id.as_str())).expect("endless");
        old.iter()
            .map(|t| {
                let same = others.iter().position(|o| *o == t.clone().with_id(o.id.clone()));
                let id = same.map_or_else(new, |at| others.remove(at).id);
                (t.name.clone(), id.as_str().to_string())
            })
            .collect()
    }

    /// The items as drawer.ini has them, with their files in `dir`.
    fn items(&self, set: &Set, dir: &Path) -> Result<Vec<legacy::Legacy>, Why> {
        if let Some(ini) = &set.ini {
            let text = std::str::from_utf8(ini).map_err(|_| Why::new("settings not text", "drawer.ini isn't a text file, so it may be damaged.").at(INI))?;
            return legacy::decode(text, dir).map_err(|e| Why::new("saved items damaged", e.about()).at(INI));
        }
        // Then the settings are langswap's, Drawer's old name. It never had
        // saved items, and the next save writes a drawer.ini.
        match legacy::read(&self.root.join("langswap.ini"), dir) {
            Ok(None) | Err(LegacyError::NoSettings) => Ok(Vec::new()),
            Ok(Some(items)) if items.is_empty() => Ok(items),
            Err(LegacyError::Unread(e)) => Err(unread(e, "langswap.ini")),
            _ => Err(Why::new("items in the old settings", "There are saved items in langswap.ini, but there's no drawer.ini. Rename langswap.ini to drawer.ini and restart Drawer.")),
        }
    }

    /// The new files from the old ones, whose items' files are in `dir`, with
    /// the list if there was one.
    fn stage(&self, ids: &[(String, String)], old: &Set, dir: &Path) -> Result<Stage, Why> {
        let items = self.items(old, dir)?;
        if !items.iter().map(|t| &t.name).eq(ids.iter().map(|(name, _)| name)) {
            return Err(mistake());
        }
        let moved = items.into_iter().zip(ids).map(|(t, (_, id))| Some(t.with_id(SavedId::parse(id)?))).collect::<Option<Vec<_>>>().ok_or_else(damaged)?;
        let before = list(dir)?;
        let others: Option<HashSet<String>> = before.as_ref().map(|all| all.iter().map(|t| t.id.as_str().into()).collect());
        let mut items = before.unwrap_or_default();
        let mut new = Vec::new();
        for t in moved {
            match items.iter().find(|o| o.id == t.id) {
                None => new.push(t),
                Some(same) if *same == t => {}
                Some(_) => return Err(mistake()),
            }
        }
        // What's there stays to the byte, with what only a newer build knows.
        let mut index = storage::read(&dir.join(store::Saved::LIST)).map_err(|e| unread(e, INDEX))?.unwrap_or_default();
        if !index.is_empty() && !index.ends_with('\n') {
            index.push('\n');
        }
        index += &store::to_text(new.clone(), dir).ok_or_else(mistake)?;
        items.extend(new);
        let refs::Migration { files, missing } = refs::migrate(ids, others.as_ref(), old.files()).map_err(references)?;
        let files = Set { ini: old.ini.is_some().then_some(files.ini), bias: files.bias, history: files.history };
        Ok(Stage { items, files, ids: ids.to_vec(), index, others, missing })
    }

    /// Puts the new files in place, as far as they aren't, checks them, and is
    /// done.
    fn publish(&self, locks: &Locks, mut journal: Journal) -> Result<Outcome, Why> {
        let backup = Backup::open(&self.root, journal.backup.as_deref().ok_or_else(damaged)?)?;
        let old = backup.set()?;
        let stage = self.stage(&journal.items, &old, &backup.dir.join(SAVED))?;
        self.put(&mut journal, &locks.index, INDEX, &backup.get(INDEX)?, Some(stage.index.as_bytes()))?;
        self.put(&mut journal, &locks.bias, BIAS, &old.bias, stage.files.bias.as_deref())?;
        self.put(&mut journal, &locks.history, HISTORY, &old.history, stage.files.history.as_deref())?;
        // After the next one, the items are only there.
        self.check_items(&backup, &stage)?;
        self.put(&mut journal, &locks.ini, INI, &old.ini, stage.files.ini.as_deref())?;
        let now = locks.read()?;
        if now != stage.files {
            return Err(changed());
        }
        refs::validate(&stage.ids, stage.others.as_ref(), old.files(), now.files(), stage.missing).map_err(references)?;
        // The names aren't needed any more.
        self.save(&Journal { state: State::Done, items: Vec::new(), again: false, ..journal })?;
        let Missing { ini, bias, history } = stage.missing;
        Ok(Outcome::Moved(Moved { items: stage.ids.len(), missing: ini + bias + history, backup: backup.dir, again: stage.others.is_some() }))
    }

    fn put(&self, journal: &mut Journal, held: &Held, file: &'static str, old: &Option<Vec<u8>>, new: Option<&[u8]>) -> Result<(), Why> {
        let now = held.read().map_err(|e| unread(e, file))?;
        if now.as_deref() != new {
            let new = new.filter(|_| now == *old).ok_or_else(changed)?;
            held.replace(new).map_err(|e| unsaved(e, file))?;
        }
        if !journal.published.iter().any(|f| f == file) {
            journal.published.push(file.into());
            self.save(journal)?;
        }
        Ok(())
    }

    /// Whether the items are all in their list, with their files as they were.
    /// A file that's gone since comes back.
    fn check_items(&self, backup: &Backup, stage: &Stage) -> Result<(), Why> {
        for path in backup.attachments() {
            let (kept, live) = (backup.get(path)?, self.root.join(path));
            match storage::bytes(&live)? {
                None => bring(&live, kept.as_deref().unwrap_or_default())?,
                now if now == kept => {}
                _ => return Err(changed()),
            }
        }
        // As JSON: an item also has where its files are, and here that's not
        // the same folder.
        let mut now = list(&self.saved())?.ok_or_else(changed)?;
        if !now.iter().map(|t| t.to_json()).eq(stage.items.iter().map(|t| t.to_json())) {
            return Err(changed());
        }
        // One that was in the list before may have lost a file long ago.
        now.retain(|t| stage.ids.iter().any(|(_, id)| id == t.id.as_str()));
        are_whole(&now, &self.saved())
    }

    /// What the files will be when the move is done, for who only shows the items
    /// or runs a shortcut meanwhile: some may be the new ones already, and some
    /// not. None if they aren't in between, and so are good to read.
    fn view(&self) -> Result<Option<Stage>, Why> {
        let Some(journal) = self.journal()?.filter(|j| j.state == State::Moving) else { return Ok(None) };
        let backup = Backup::open(&self.root, journal.backup.as_deref().ok_or_else(damaged)?)?;
        self.stage(&journal.items, &backup.set()?, &backup.dir.join(SAVED)).map(Some)
    }

    fn restore(&self) -> Result<Replaced, Why> {
        let _ours = match gate::alone(&self.root) {
            Ok(Some(lock)) => lock,
            _ => return Err(Why::new("someone is at it", "Drawer is moving them right now. Try again in a moment.")),
        };
        let journal = match self.journal() {
            Ok(Some(j)) if j.state != State::Restored => j,
            Ok(_) => return Err(Why::new("nothing to restore", "Nothing was moved.")),
            // Which backup it was is lost with it.
            Err(why) if why.kind == DAMAGED => Journal { version: VERSION, state: State::Moving, backup: backup::latest(&self.root), items: Vec::new(), published: Vec::new(), again: false, replaced: None },
            Err(why) => return Err(why),
        };
        let name = journal.backup.as_deref().ok_or_else(|| Why::new("no backup", "There is no backup."))?;
        Backup::open(&self.root, name)?;
        let locks = self.lock()?;
        if journal.state == State::Restoring {
            return self.put_back(&locks, journal);
        }
        // What's there now may be the user's later changes.
        let replaced = Some(backup::make(&self.root, Kind::Replaced)?);
        let journal = Journal { state: State::Restoring, items: Vec::new(), published: Vec::new(), replaced, ..journal };
        self.save(&journal)?;
        self.put_back(&locks, journal)
    }

    /// All as it was. The list goes last: until drawer.ini has the items again,
    /// they're only there. If there was one, it's as it was then. Files that
    /// weren't there stay: they're of items that came later.
    fn put_back(&self, locks: &Locks, journal: Journal) -> Result<Replaced, Why> {
        let backup = Backup::open(&self.root, journal.backup.as_deref().ok_or_else(damaged)?)?;
        let (old, index) = (backup.set()?, backup.get(INDEX)?);
        for path in backup.attachments() {
            let (kept, live) = (backup.get(path)?, self.root.join(path));
            if storage::bytes(&live)? != kept {
                bring(&live, kept.as_deref().unwrap_or_default())?;
            }
        }
        for (held, file, old) in [(&locks.ini, INI, &old.ini), (&locks.bias, BIAS, &old.bias), (&locks.history, HISTORY, &old.history), (&locks.index, INDEX, &index)] {
            if held.read().map_err(|e| unread(e, file))? != *old {
                let put = old.as_ref().map_or_else(|| held.remove(), |old| held.replace(old));
                put.map_err(|e| unsaved(e, file))?;
            }
        }
        if locks.read()? != old || locks.index()? != index {
            return Err(changed());
        }
        let replaced = self.root.join(backup::FOLDER).join(journal.replaced.as_deref().unwrap_or_default());
        self.save(&Journal { state: State::Restored, again: index.is_some(), ..journal })?;
        Ok(Replaced(replaced))
    }
}

fn bad_list(text: String) -> Why {
    Why::new("the new list can't be read", text).at(INDEX)
}

/// The items' own list in `dir`; None if there's none.
fn list(dir: &Path) -> Result<Option<Vec<SavedItem>>, Why> {
    store::read(dir).map_err(|why| bad_list(store::about(&why)))
}

/// Whether these have their files, in `dir`.
fn are_whole(items: &[SavedItem], dir: &Path) -> Result<(), Why> {
    if items.iter().any(|t| t.copy.as_ref().is_some_and(|c| c.check(dir).is_err())) {
        return Err(bad_list("A saved item's file in clipboard\\saved is missing or damaged.".into()));
    }
    Ok(())
}

/// Writes a file of an item, whole or not at all. Its folder may be gone too.
fn bring(to: &Path, bytes: &[u8]) -> Result<(), Why> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|error| StorageError::Write { path: dir.into(), error })?;
    }
    Ok(storage::publish(to, bytes)?)
}
