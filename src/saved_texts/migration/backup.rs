//! Copies of the files the move changes, each set in a folder of its own that's
//! never written to again. A folder counts as a backup once its manifest is
//! there, which comes last and says what's in the others.
//!
//! Inside, the files are where they are beside the exe, so that the user can
//! put them back by hand as well.

use super::{Set, Why};
use crate::base::gate::{BIAS, HISTORY, INDEX, INI, SAVED};
use crate::base::storage::{self, StorageError};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

/// All of them are in here, beside the exe.
pub const FOLDER: &str = "drawer-backup";
const MANIFEST: &str = "manifest.json";
const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// As it was before the move.
    Before,
    /// What there was when a backup was put back over it.
    Replaced,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    kind: Kind,
    /// In milliseconds.
    made: u64,
    files: Vec<Copy>,
    /// These weren't there.
    absent: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Copy {
    path: String,
    size: u64,
    crc: u32,
}

impl Copy {
    fn of(path: &str, bytes: &[u8]) -> Copy {
        let mut crc = flate2::Crc::new();
        crc.update(bytes);
        Copy { path: path.into(), size: bytes.len() as u64, crc: crc.sum() }
    }
}

/// One that was read back, and is whole.
pub struct Backup {
    pub dir: PathBuf,
    manifest: Manifest,
}

fn failed(e: impl Into<io::Error>) -> Why {
    Why::new("backup not made", format!("Could not make a backup first: {}.", e.into()))
}

fn missing() -> Why {
    Why::new("backup missing or damaged", "The backup in the drawer-backup folder is missing or damaged. Put it back as it was and restart Drawer.")
}

/// Whether it stays in the folder it's looked for in.
fn is_inside(path: &str) -> bool {
    !path.is_empty() && Path::new(path).components().all(|c| matches!(c, Component::Normal(_)))
}

/// The files in the saved items' folder, as paths from `root`, without those
/// that are only there for an edit.
fn saved(root: &Path) -> io::Result<Vec<String>> {
    let mut all = walk(&root.join(SAVED))?;
    all.retain(|f| f != "items.lock" && !f.starts_with("items.tmp"));
    Ok(all.into_iter().map(|f| format!("{SAVED}/{f}")).collect())
}

/// All that's in `dir` and below, as paths from there; none without such a
/// folder. A link is an error: what's behind it isn't in there.
fn walk(dir: &Path) -> io::Result<Vec<String>> {
    fn into(dir: &Path, before: &str, all: &mut Vec<String>) -> io::Result<()> {
        for f in fs::read_dir(dir)? {
            let f = f?;
            let name = f.file_name().into_string().map_err(|_| io::Error::other("a file has a name that isn't text"))?;
            let (name, kind) = (format!("{before}{name}"), f.file_type()?);
            if kind.is_dir() {
                into(&f.path(), &format!("{name}/"), all)?;
            } else if kind.is_file() {
                all.push(name);
            } else {
                return Err(io::Error::other("there's a link among the saved items' files"));
            }
        }
        Ok(())
    }
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    let mut all = Vec::new();
    into(dir, "", &mut all)?;
    all.sort();
    Ok(all)
}

/// Copies what's in `root` now, whose files nobody else may be writing. Returns
/// the backup's name.
pub fn make(root: &Path, kind: Kind) -> Result<String, Why> {
    let all = root.join(FOLDER);
    fs::create_dir_all(&all).map_err(failed)?;
    let base = format!("{}{}", stamp(), if kind == Kind::Before { "" } else { " before restoring" });
    let mut n = 1;
    let name = loop {
        let name = if n == 1 { base.clone() } else { format!("{base} ({n})") };
        match storage::create_folder(&all.join(&name)) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(failed(e)),
            Ok(()) => break name,
        }
    };
    let dir = all.join(&name);
    fill(root, &dir, kind).inspect_err(|_| {
        // Nobody knows of it, and it has the user's keys.
        let _ = fs::remove_dir_all(&dir);
    })?;
    Ok(name)
}

fn fill(root: &Path, dir: &Path, kind: Kind) -> Result<(), Why> {
    let mut manifest = Manifest { version: VERSION, kind, made: now(), files: Vec::new(), absent: Vec::new() };
    let mut paths = saved(root).map_err(failed)?;
    let always = [INI, BIAS, HISTORY, INDEX].map(String::from);
    paths.retain(|p| !always.contains(p));
    for path in always.into_iter().chain(paths) {
        match storage::bytes(&root.join(&path)).map_err(failed)? {
            None => manifest.absent.push(path),
            Some(bytes) => {
                let to = dir.join(&path);
                to.parent().map_or(Ok(()), fs::create_dir_all).map_err(failed)?;
                storage::create(&to, &bytes).map_err(failed)?;
                manifest.files.push(Copy::of(&path, &bytes));
            }
        }
    }
    check(dir, &manifest)?;
    let text = serde_json::to_vec_pretty(&manifest).map_err(failed)?;
    storage::publish(&dir.join(MANIFEST), &text).map_err(failed)
}

fn check(dir: &Path, manifest: &Manifest) -> Result<(), Why> {
    for f in &manifest.files {
        let bytes = if is_inside(&f.path) { storage::bytes(&dir.join(&f.path)).ok().flatten() } else { None };
        let now = bytes.map(|b| Copy::of(&f.path, &b));
        if now.is_none_or(|now| (now.size, now.crc) != (f.size, f.crc)) {
            return Err(missing());
        }
    }
    Ok(())
}

impl Backup {
    /// Reads all of it, so it's whole.
    pub fn open(root: &Path, name: &str) -> Result<Backup, Why> {
        if !is_inside(name) {
            return Err(missing());
        }
        let backup = Backup { dir: root.join(FOLDER).join(name), manifest: manifest(root, name).ok_or_else(missing)? };
        check(&backup.dir, &backup.manifest)?;
        Ok(backup)
    }

    /// The file there; None if there was none.
    pub fn get(&self, path: &str) -> Result<Option<Vec<u8>>, Why> {
        if self.manifest.absent.iter().any(|p| p == path) {
            return Ok(None);
        }
        match storage::bytes(&self.dir.join(path)) {
            Ok(Some(bytes)) => Ok(Some(bytes)),
            _ => Err(missing()),
        }
    }

    pub fn set(&self) -> Result<Set, Why> {
        Ok(Set { ini: self.get(INI)?, bias: self.get(BIAS)?, history: self.get(HISTORY)? })
    }

    /// The items' files, and any other that was in their folder.
    pub fn attachments(&self) -> impl Iterator<Item = &str> {
        self.manifest.files.iter().map(|f| f.path.as_str()).filter(|p| ![INI, BIAS, HISTORY, INDEX].contains(p))
    }
}

fn manifest(root: &Path, name: &str) -> Option<Manifest> {
    let bytes = storage::bytes(&root.join(FOLDER).join(name).join(MANIFEST)).ok()??;
    serde_json::from_slice(&bytes).ok().filter(|m: &Manifest| m.version == VERSION)
}

/// The last one from before a move, if there's no telling which it was. One is
/// only made as a move begins, so that's the one.
pub fn latest(root: &Path) -> Option<String> {
    let all = fs::read_dir(root.join(FOLDER)).ok()?;
    let names = all.filter_map(|f| f.ok()?.file_name().into_string().ok());
    let made = names.filter_map(|n| manifest(root, &n).filter(|m| m.kind == Kind::Before).map(|m| (m.made, n)));
    made.max().map(|(_, name)| name)
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn stamp() -> String {
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    format!("{:04}-{:02}-{:02} {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

impl From<StorageError> for Why {
    fn from(e: StorageError) -> Why {
        let kind = if matches!(e, StorageError::Read { .. }) { "file not read" } else { "file not saved" };
        Why::new(kind, format!("{}.", e.about("a file of your saved items").trim_end_matches('.')))
    }
}
