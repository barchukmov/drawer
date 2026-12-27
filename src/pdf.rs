//! Combines PDF files, and separates one into several. Only what a PDF is
//! built of is read (its objects and where they are); what's on a page is
//! copied as it is, never decoded.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufWriter, ErrorKind, Read as _, Write as _};
use std::ops::ControlFlow;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_INVALID_PARAMETER, ERROR_SHARING_VIOLATION, GENERIC_WRITE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    FileBasicInfo, FileDispositionInfo, FileDispositionInfoEx, FileIdInfo, FileRenameInfo, FileStandardInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_HIDDEN, FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_WRITE_ATTRIBUTES,
};
use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

const LARGEST_FILE: u64 = 2 << 30;
/// Of one packed list of objects, only so much is unpacked.
const UNPACKED: u64 = 128 << 20;
/// Unpacked lists kept for the next object from them.
const KEPT: usize = 256 << 20;
/// How deep values may be in one another, so a made-up file can't overflow the stack.
const DEEP: usize = 100;
/// Values in one object, which bounds its memory.
const VALUES: usize = 4_000_000;
const MOST_PAGES: usize = 500_000;
const BOOKMARKS: usize = 100_000;
/// Objects packed together in a new file.
const PACK: usize = 100;
/// Numbers from here on are for objects that had none (see `Doc::extra`).
const OURS: u32 = 1 << 31;

const LOCKED: &str = "It's protected with a password";
const DAMAGED: &str = "It's too damaged to read";
const CANCELED: &str = "Canceled";
const CHANGED: &str = "Another program changed the new file";

/// Others may read, write and remove what's open.
const SHARED: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// How often to try again what another program is in the way of, like an
/// antivirus looking at a new file, and how long to wait before each.
const TRIES: u32 = 20;
const WAIT: Duration = Duration::from_millis(100);

pub enum Split {
    EachPage,
    /// From 1, both ends included.
    Ranges(Vec<(usize, usize)>),
}

/// How many pages. Err for one that can't be read or needs a password.
pub fn pages(file: &Path) -> Result<usize, String> {
    Ok(Doc::open(file)?.pages.len())
}

/// "1-3, 5, 8-" for a file with `count` pages; None if it isn't that, or outside.
pub fn ranges(text: &str, count: usize) -> Option<Vec<(usize, usize)>> {
    let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<usize>().ok())?;
    let range = |part: &str| {
        let (from, to) = match part.split_once(['-', '–']) {
            Some((a, b)) => (number(a.trim())?, if b.trim().is_empty() { count } else { number(b.trim())? }),
            None => (number(part.trim())?, number(part.trim())?),
        };
        (1 <= from && from <= to && to <= count).then_some((from, to))
    };
    text.split(',').map(range).collect()
}

/// Stop through the same cleanup path as a failed write.
fn check(flow: ControlFlow<()>) -> Result<(), String> {
    if flow.is_break() { Err(CANCELED.into()) } else { Ok(()) }
}

/// All pages of each file, in this order, into a new file beside the first.
/// Percents can repeat. Break even at 100 to discard the file. After 100 it's
/// 99 again for as long as another program keeps the file from getting its name.
pub fn combine(files: &[PathBuf], progress: &mut dyn FnMut(u32) -> ControlFlow<()>) -> Result<PathBuf, String> {
    let first = files.first().ok_or("There's nothing to combine")?;
    check(progress(0))?;
    let sizes: Vec<u64> = files.iter().map(|f| f.metadata().map_or(1, |m| m.len().max(1))).collect();
    let total = sizes.iter().sum::<u64>().max(1);
    let mut name = stem(first);
    name.push(" combined");
    let mut done = 0;
    write_new(&folder(first), &name, progress, |file, progress| {
        let mut out = Out::new(file)?;
        for (path, size) in files.iter().zip(&sizes) {
            let mut report = |part: f64| progress((((done as f64 + *size as f64 * part) * 100. / total as f64) as u32).min(99));
            check(report(0.))?;
            let mut one = || {
                let doc = Doc::open(path)?;
                let all: Vec<usize> = (0..doc.pages.len()).collect();
                let title = (files.len() > 1).then(|| stem(path).to_string_lossy().into_owned());
                out.add(&doc, &all, title.as_deref(), &mut report)
            };
            // Which one it is, when there are several.
            one().map_err(|e| match path.file_name() {
                Some(n) if files.len() > 1 && e != CANCELED => format!("{}: {e}", n.to_string_lossy()),
                _ => e,
            })?;
            done += size;
        }
        out.finish()?;
        check(progress(100))
    })
}

/// A file for each, in a new folder beside the source; for a single range just
/// the file, beside the source. Returns the file or folder. The folder appears
/// with everything in it. Break at any percent, including 100, to discard all
/// parts. After 100 it's 99 again, as with `combine`.
pub fn separate(file: &Path, how: &Split, progress: &mut dyn FnMut(u32) -> ControlFlow<()>) -> Result<PathBuf, String> {
    check(progress(0))?;
    let doc = Doc::open(file)?;
    let count = doc.pages.len();
    let each: Vec<(usize, usize)>;
    let parts = match how {
        Split::EachPage => {
            each = (1..=count).map(|n| (n, n)).collect();
            &each
        }
        Split::Ranges(r) => r,
    };
    if parts.is_empty() || parts.iter().any(|&(a, b)| a < 1 || a > b || b > count) {
        return Err("It doesn't have those pages".into());
    }
    let wide = count.to_string().len();
    let part_name = |(a, b): (usize, usize)| {
        let mut name = stem(file);
        // With zeros before it, so they sort by page.
        name.push(if a == b { format!(" {a:0wide$}") } else { format!(" {a}-{b}") });
        name
    };
    let write = |f: File, i: usize, (a, b): (usize, usize), progress: &mut dyn FnMut(u32) -> ControlFlow<()>| {
        let percent = |part: f64| ((i as f64 + part) * 100. / parts.len() as f64) as u32;
        check(progress(percent(0.)))?;
        let picked: Vec<usize> = (a - 1..b).collect();
        let mut out = Out::new(f)?;
        out.add(&doc, &picked, None, &mut |part| progress(percent(part).min(99)))?;
        out.finish()?;
        check(progress(percent(1.)))
    };
    let dir = folder(file);
    if let (Split::Ranges(_), &[only]) = (how, &parts[..]) {
        return write_new(&dir, &part_name(only), progress, |f, progress| write(f, 0, only, progress));
    }
    let mut name = stem(file);
    name.push(" pages");
    // All go into a hidden folder, which gets the name when every one is whole.
    show_left_behind(&dir);
    let mut made = Made::default();
    made.folder(&dir)
        .and_then(|()| parts.iter().enumerate().try_for_each(|(i, &part)| write(made.part(&part_name(part))?, i, part, progress)))
        .and_then(|()| made.publish(&dir, &name, "", &mut || progress(99)))
        .map_err(|e| made.undo(e))
}

fn said(e: std::io::Error) -> String {
    e.to_string()
}

fn stem(file: &Path) -> OsString {
    file.file_stem().unwrap_or_default().to_os_string()
}

fn folder(file: &Path) -> PathBuf {
    file.parent().unwrap_or(Path::new("")).to_path_buf()
}

/// "name", "name 2", … with `end`, until `make` makes one that wasn't there.
fn unused<T>(dir: &Path, name: &OsString, end: &str, mut make: impl FnMut(&Path) -> std::io::Result<T>) -> Result<(PathBuf, T), String> {
    for n in 1..10_000 {
        let mut full = name.clone();
        if n > 1 {
            full.push(format!(" {n}"));
        }
        full.push(end);
        let path = dir.join(full);
        match make(&path) {
            Ok(made) => return Ok((path, made)),
            // Windows says "denied" for a file where a folder has the name.
            Err(e) if e.kind() != ErrorKind::Interrupted && path.symlink_metadata().is_ok() => {}
            Err(e) => return Err(said(e)),
        }
    }
    Err("There are too many files with that name".into())
}

/// Writes a new PDF under a temporary name, and gives it its own when it's whole.
fn write_new(
    dir: &Path,
    name: &OsString,
    progress: &mut dyn FnMut(u32) -> ControlFlow<()>,
    write: impl FnOnce(File, &mut dyn FnMut(u32) -> ControlFlow<()>) -> Result<(), String>,
) -> Result<PathBuf, String> {
    show_left_behind(dir);
    let mut made = Made::default();
    made.file(dir)
        .and_then(|file| write(file, progress))
        .and_then(|()| made.publish(dir, name, ".pdf", &mut || progress(99)))
        .map_err(|e| made.undo(e))
}

fn temporary() -> OsString {
    format!("pdf-{}", std::process::id()).into()
}

/// The process whose `temporary` name this is.
fn made_by(name: &str) -> Option<u32> {
    let name = name.strip_prefix("pdf-")?.strip_suffix(".tmp")?;
    let (id, n) = name.split_once(' ').unwrap_or((name, "1"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if digits(id) && digits(n) { id.parse().ok() } else { None }
}

/// A crash can leave a hidden folder with parts in it. It's made visible, and
/// what to do with it is up to the user.
fn show_left_behind(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Some(process) = entry.file_name().to_str().and_then(made_by) else { continue };
        if entry.metadata().is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0) && !is_running(process) {
            // On a shared drive it can be another PC's. While that one's at it,
            // it can't be opened to be deleted, so it's asked for that too.
            let _ = open(&entry.path(), DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, SHARED).and_then(|f| hide(&f, false));
        }
    }
}

/// True too when it can't be told.
fn is_running(process: u32) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, process);
        if handle.is_null() {
            return std::io::Error::last_os_error().raw_os_error() != Some(ERROR_INVALID_PARAMETER as i32);
        }
        // One that has ended is still there while anything has it open.
        let ended = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
        CloseHandle(handle);
        !ended
    }
}

/// Which file or folder it is, whatever its name: the drive and its number there.
#[derive(Clone, Copy, PartialEq)]
enum Id {
    Long(u64, [u8; 16]),
    /// From drives that don't have the long one. On ReFS, which does, two files
    /// can have the same short one.
    Short(u32, u32, u32),
}

fn id(file: &File) -> std::io::Result<Id> {
    let mut long: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&long) as u32;
    if done(unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileIdInfo, (&raw mut long).cast(), size) }).is_ok() {
        return Ok(Id::Long(long.VolumeSerialNumber, long.FileId.Identifier));
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    done(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    Ok(Id::Short(info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}

/// What a Windows call that returns a BOOL came to.
fn done(result: i32) -> std::io::Result<()> {
    if result == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// What one run has made.
#[derive(Default)]
struct Made {
    /// What gets the final name: the only file, or the folder the parts are in.
    /// It's open from when it's made until it's renamed or removed, and both go
    /// through this handle, so it's never something else that has its name now.
    main: Option<(PathBuf, File)>,
    /// These can't stay open, as the folder can't be renamed then.
    parts: Vec<(PathBuf, Id)>,
}

impl Made {
    /// The only file, under a temporary name.
    fn file(&mut self, dir: &Path) -> Result<File, String> {
        let access = GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES;
        let (path, file) = unused(dir, &temporary(), ".tmp", |p| File::options().write(true).access_mode(access).create_new(true).open(p))?;
        let (_, file) = self.main.insert((path, file));
        file.try_clone().map_err(said)
    }

    /// A hidden folder for the parts.
    fn folder(&mut self, dir: &Path) -> Result<(), String> {
        let (path, ()) = unused(dir, &temporary(), ".tmp", |p| std::fs::create_dir(p))?;
        // Until it's closed nobody else can rename, remove or replace it.
        let access = DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES;
        let folder = patiently(&mut { TRIES }, &mut || ControlFlow::Continue(()), || open(&path, access, FILE_SHARE_READ | FILE_SHARE_WRITE)).map_err(|e| left(said(e), &path))?;
        // Before that it could be. A link, or a folder with something in it, isn't ours.
        let is_new = folder.metadata().is_ok_and(|m| m.is_dir()) && std::fs::read_dir(&path).is_ok_and(|mut all| all.next().is_none());
        if !is_new {
            return Err(CHANGED.into());
        }
        // Not every drive can hide one, and it's no worse then.
        let _ = hide(&folder, true);
        self.main = Some((path, folder));
        Ok(())
    }

    /// A file in the folder.
    fn part(&mut self, name: &OsString) -> Result<File, String> {
        let (dir, _) = self.main.as_ref().ok_or_else(String::new)?;
        let (path, file) = unused(dir, name, ".pdf", |p| File::options().write(true).create_new(true).open(p))?;
        // Without knowing which it is, it can't be told from another later.
        let id = id(&file).map_err(|e| left(said(e), &path))?;
        self.parts.push((path, id));
        Ok(file)
    }

    /// Gives the file or folder the first free name, in one step. Windows itself
    /// refuses a name that's taken, so one that appears meanwhile is safe too.
    /// `go` is asked each time it has to wait.
    fn publish(&self, dir: &Path, name: &OsString, end: &str, go: &mut dyn FnMut() -> ControlFlow<()>) -> Result<PathBuf, String> {
        let (_, ours) = self.main.as_ref().ok_or_else(String::new)?;
        if is_removed(ours) {
            return Err(CHANGED.into());
        }
        // Before the rename: if that fails, nothing hidden has the final name.
        hide(ours, false).map_err(said)?;
        let mut tries = TRIES;
        let (path, ()) = unused(dir, name, end, |to| {
            // A file open in the folder keeps it from being renamed.
            patiently(&mut tries, go, || match rename(ours, to) {
                Err(_) if to.symlink_metadata().is_ok() => Err(ErrorKind::AlreadyExists.into()),
                result => result,
            })
        })?;
        Ok(path)
    }

    /// Removes what's still there of it, and nothing else. Returns why it's
    /// undone, and where to look if something couldn't be removed.
    fn undo(&mut self, why: String) -> String {
        let mut tries = TRIES;
        let go = &mut || ControlFlow::Continue(());
        for (path, id) in self.parts.iter().rev() {
            // If it stays, so does the folder.
            let _ = patiently(&mut tries, go, || remove(path, *id));
        }
        match self.main.take() {
            Some((path, ours)) if patiently(&mut tries, go, || delete(&ours)).is_err() => {
                let _ = hide(&ours, false);
                left(why, &path)
            }
            _ => why,
        }
    }
}

fn left(why: String, path: &Path) -> String {
    format!("{why}\nUnfinished files are left in {}", path.display())
}

/// Again for a while, if another program has it open, unless `go` says to stop.
/// `tries` is for all of a run's files together, so many of them don't add up.
fn patiently<T>(tries: &mut u32, go: &mut dyn FnMut() -> ControlFlow<()>, act: impl Fn() -> std::io::Result<T>) -> std::io::Result<T> {
    loop {
        match act() {
            Err(e) if *tries > 0 && matches!(e.raw_os_error().map(|n| n as u32), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)) => {
                *tries -= 1;
                std::thread::sleep(WAIT);
                check(go()).map_err(|e| std::io::Error::new(ErrorKind::Interrupted, e))?;
            }
            result => return result,
        }
    }
}

/// Opens a file or folder itself, not what it links to. `share` is what others
/// may do with it meanwhile.
fn open(path: &Path, access: u32, share: u32) -> std::io::Result<File> {
    File::options().access_mode(access).share_mode(share).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(path)
}

/// Changes something about an open file or folder. `T` is what goes with `what`.
fn change<T>(file: &File, what: i32, how: &T) -> std::io::Result<()> {
    done(unsafe { SetFileInformationByHandle(file.as_raw_handle(), what, (&raw const *how).cast(), std::mem::size_of::<T>() as u32) })
}

/// Renames what's open, whatever has its old name now. Never replaces anything.
fn rename(file: &File, to: &Path) -> std::io::Result<()> {
    let to = wide(to)?;
    let size = std::mem::size_of::<FILE_RENAME_INFO>() + std::mem::size_of_val(&to[..]);
    // The name goes on after the end of the struct. All zeros is not to replace.
    let mut all = vec![0u64; size.div_ceil(8)];
    let info = all.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    done(unsafe {
        // Without the zero at its end.
        (*info).FileNameLength = (to.len() as u32 - 1) * 2;
        std::ptr::copy_nonoverlapping(to.as_ptr(), (&raw mut (*info).FileName).cast(), to.len());
        SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfo, info.cast(), size as u32)
    })
}

/// Removes the file there if it's still this one. Asked and removed through
/// one handle, so it can't be replaced in between.
fn remove(path: &Path, ours: Id) -> std::io::Result<()> {
    let file = open(path, DELETE | FILE_READ_ATTRIBUTES, SHARED)?;
    if id(&file)? == ours { delete(&file) } else { Ok(()) }
}

/// Removes an open file or empty folder, if nobody has yet.
fn delete(file: &File) -> std::io::Result<()> {
    if is_removed(file) {
        return Ok(());
    }
    // Gone when it's closed here, even while something else has it open.
    let how = FILE_DISPOSITION_INFO_EX { Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS };
    match change(file, FileDispositionInfoEx, &how) {
        // Not every drive knows that one.
        Err(e) if !matches!(e.raw_os_error().map(|n| n as u32), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_DIR_NOT_EMPTY)) => {
            change(file, FileDispositionInfo, &FILE_DISPOSITION_INFO { DeleteFile: 1 })
        }
        result => result,
    }
}

/// Whether an open file has been removed or replaced: only its handles are left.
fn is_removed(file: &File) -> bool {
    let mut info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as u32;
    let asked = done(unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileStandardInfo, (&raw mut info).cast(), size) });
    asked.is_ok() && info.DeletePending != 0
}

/// Hides or shows an open folder.
fn hide(folder: &File, hidden: bool) -> std::io::Result<()> {
    let now = folder.metadata()?.file_attributes();
    let then = if hidden { now | FILE_ATTRIBUTE_HIDDEN } else { now & !FILE_ATTRIBUTE_HIDDEN };
    if now == then {
        return Ok(());
    }
    // Zeros leave its times as they are.
    let how = FILE_BASIC_INFO { FileAttributes: then, ..unsafe { std::mem::zeroed() } };
    change(folder, FileBasicInfo, &how)
}

fn wide(path: &Path) -> std::io::Result<Vec<u16>> {
    let path = std::path::absolute(path)?;
    let mut all: Vec<u16> = path.as_os_str().encode_wide().collect();
    // Only so do long paths work.
    if all.len() > 240 && !path.as_os_str().as_encoded_bytes().starts_with(br"\\?\") {
        let (head, skip) = if path.as_os_str().as_encoded_bytes().starts_with(br"\\") { (r"\\?\UNC\", 2) } else { (r"\\?\", 0) };
        all.splice(..skip, head.encode_utf16());
    }
    all.push(0);
    Ok(all)
}

// What a PDF is built of.

type Dict = BTreeMap<Vec<u8>, Obj>;

#[derive(Clone, Debug, PartialEq)]
enum Obj {
    Null,
    Bool(bool),
    /// As written.
    Num(Vec<u8>),
    /// As written, with its brackets.
    Str(Vec<u8>),
    /// Without the slash, and with its "#20"s decoded.
    Name(Vec<u8>),
    Array(Vec<Obj>),
    Dict(Dict),
    Ref(u32),
}

impl Obj {
    fn int(&self) -> Option<i64> {
        let Obj::Num(n) = self else { return None };
        let s = std::str::from_utf8(n).ok()?;
        s.parse().ok().or_else(|| s.parse::<f64>().ok().map(|f| f as i64))
    }

    fn dict(self) -> Option<Dict> {
        if let Obj::Dict(d) = self { Some(d) } else { None }
    }

    fn array(self) -> Option<Vec<Obj>> {
        if let Obj::Array(a) = self { Some(a) } else { None }
    }

    fn reference(&self) -> Option<u32> {
        if let Obj::Ref(n) = self { Some(*n) } else { None }
    }

    fn is(&self, name: &str) -> bool {
        matches!(self, Obj::Name(n) if n == name.as_bytes())
    }

    fn write(&self, to: &mut Vec<u8>) {
        match self {
            Obj::Null => to.extend(b"null"),
            Obj::Bool(b) => to.extend(if *b { &b"true"[..] } else { b"false" }),
            Obj::Num(raw) | Obj::Str(raw) => to.extend(raw),
            Obj::Name(n) => write_name(n, to),
            Obj::Ref(n) => to.extend(format!("{n} 0 R").bytes()),
            Obj::Array(a) => {
                to.push(b'[');
                for (i, o) in a.iter().enumerate() {
                    if i > 0 {
                        to.push(b' ');
                    }
                    o.write(to);
                }
                to.push(b']');
            }
            Obj::Dict(d) => {
                to.extend(b"<<");
                for (k, o) in d.iter().filter(|(_, o)| **o != Obj::Null) {
                    write_name(k, to);
                    to.push(b' ');
                    o.write(to);
                }
                to.extend(b">>");
            }
        }
    }
}

fn write_name(name: &[u8], to: &mut Vec<u8>) {
    to.push(b'/');
    for &b in name {
        if is_plain(b) && b.is_ascii_graphic() && b != b'#' {
            to.push(b);
        } else {
            to.extend(format!("#{b:02X}").bytes());
        }
    }
}

fn num(n: impl std::fmt::Display) -> Obj {
    Obj::Num(n.to_string().into_bytes())
}

fn name(n: &str) -> Obj {
    Obj::Name(n.into())
}

fn get<'a>(d: &'a Dict, key: &str) -> &'a Obj {
    d.get(key.as_bytes()).unwrap_or(&Obj::Null)
}

fn set(d: &mut Dict, key: &str, value: Obj) {
    d.insert(key.into(), value);
}

fn hex(bytes: &[u8]) -> Obj {
    let mut s = vec![b'<'];
    bytes.iter().for_each(|b| s.extend(format!("{b:02x}").bytes()));
    s.push(b'>');
    Obj::Str(s)
}

/// Text as PDF has it: plain when it can be, else UTF-16.
fn text(s: &str) -> Obj {
    if s.is_ascii() {
        return hex(s.as_bytes());
    }
    hex(&[0xFE, 0xFF].into_iter().chain(s.encode_utf16().flat_map(u16::to_be_bytes)).collect::<Vec<_>>())
}

/// What a string says, from how it's written.
fn unescape(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut b = raw.iter().copied().skip(1).take(raw.len().saturating_sub(2)).peekable();
    if raw.first() == Some(&b'<') {
        let digits: Vec<u8> = b.filter_map(|c| (c as char).to_digit(16)).map(|d| d as u8).collect();
        return digits.chunks(2).filter_map(|c| Some(c.first()? << 4 | c.get(1).unwrap_or(&0))).collect();
    }
    while let Some(c) = b.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        match b.next() {
            Some(b'n') => out.push(b'\n'),
            Some(b'r') => out.push(b'\r'),
            Some(b't') => out.push(b'\t'),
            Some(b'b') => out.push(8),
            Some(b'f') => out.push(12),
            Some(b'\r') => drop(b.next_if_eq(&b'\n')),
            Some(b'\n') | None => {}
            Some(d @ b'0'..=b'7') => {
                let mut n = u32::from(d - b'0');
                for _ in 0..2 {
                    let Some(d) = b.next_if(|d| (b'0'..=b'7').contains(d)) else { break };
                    n = n * 8 + u32::from(d - b'0');
                }
                out.push(n as u8);
            }
            Some(other) => out.push(other),
        }
    }
    out
}

fn is_space(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

/// Neither space nor a sign that ends a word.
fn is_plain(b: u8) -> bool {
    !is_space(b) && !b"()<>[]{}/%".contains(&b)
}

fn find(b: &[u8], what: &[u8], from: usize) -> Option<usize> {
    let first = *what.first()?;
    let mut at = from;
    loop {
        at += b.get(at..)?.iter().position(|&c| c == first)?;
        if b.get(at..)?.starts_with(what) {
            return Some(at);
        }
        at += 1;
    }
}

enum Not {
    /// Something that's no value; it was passed.
    Value,
    /// The end of the object or file; it wasn't.
    More,
}

struct Parser<'a> {
    b: &'a [u8],
    at: usize,
    deep: usize,
    values: usize,
}

impl<'a> Parser<'a> {
    fn new(b: &'a [u8], at: usize) -> Self {
        Parser { b, at, deep: 0, values: 0 }
    }

    fn rest(&self) -> &'a [u8] {
        self.b.get(self.at..).unwrap_or_default()
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }

    /// Past spaces and comments.
    fn space(&mut self) {
        while let Some(c) = self.peek() {
            if c == b'%' {
                self.at += self.rest().iter().take_while(|c| !matches!(c, b'\r' | b'\n')).count();
            } else if is_space(c) {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    fn word(&mut self) -> &'a [u8] {
        let rest = self.rest();
        let word = &rest[..rest.iter().take_while(|&&c| is_plain(c)).count()];
        self.at += word.len();
        word
    }

    /// Past this word, if it's next.
    fn passed(&mut self, word: &str) -> bool {
        self.space();
        let is = self.rest().starts_with(word.as_bytes());
        if is {
            self.at += word.len();
        }
        is
    }

    fn whole(&mut self) -> Option<u64> {
        self.space();
        let word = self.word();
        if word.is_empty() || !word.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(word).ok()?.parse().ok()
    }

    /// The number in "12 0 obj".
    fn head(&mut self) -> Option<u32> {
        let n = self.whole()?;
        self.whole()?;
        // Not as a word: "obj" can have the value right after it.
        (self.passed("obj") && n < OURS.into()).then_some(n as u32)
    }

    fn value(&mut self) -> Result<Obj, Not> {
        self.space();
        self.values += 1;
        if self.values > VALUES || self.deep > DEEP {
            self.at = self.b.len();
            return Err(Not::More);
        }
        let start = self.at;
        match self.peek().ok_or(Not::More)? {
            b'/' => Ok(Obj::Name(self.name())),
            b'(' => {
                let (mut open, mut escaped) = (0u32, false);
                for &c in self.rest() {
                    self.at += 1;
                    match c {
                        _ if escaped => escaped = false,
                        b'\\' => escaped = true,
                        b'(' => open += 1,
                        b')' => open -= 1,
                        _ => {}
                    }
                    if open == 0 {
                        return Ok(Obj::Str(self.b.get(start..self.at).unwrap_or_default().into()));
                    }
                }
                Err(Not::More)
            }
            b'<' if self.rest().starts_with(b"<<") => {
                self.at += 2;
                self.deep += 1;
                let d = self.entries();
                self.deep -= 1;
                Ok(Obj::Dict(d))
            }
            b'<' => {
                let len = self.rest().iter().position(|&c| c == b'>').ok_or(Not::More)? + 1;
                self.at += len;
                let inner = self.b.get(start..self.at).unwrap_or_default();
                let mut s = vec![b'<'];
                s.extend(inner.iter().filter(|c| c.is_ascii_hexdigit()));
                s.push(b'>');
                Ok(Obj::Str(s))
            }
            b'[' => {
                self.at += 1;
                self.deep += 1;
                let mut all = Vec::new();
                loop {
                    self.space();
                    if self.peek() == Some(b']') {
                        self.at += 1;
                        break;
                    }
                    match self.value() {
                        Ok(o) => all.push(o),
                        Err(Not::Value) => {}
                        Err(Not::More) => break,
                    }
                }
                self.deep -= 1;
                Ok(Obj::Array(all))
            }
            c if is_plain(c) => {
                let word = self.word();
                match word {
                    b"true" => Ok(Obj::Bool(true)),
                    b"false" => Ok(Obj::Bool(false)),
                    b"null" => Ok(Obj::Null),
                    b"endobj" | b"endstream" | b"stream" | b"obj" | b"xref" | b"trailer" | b"startxref" => {
                        self.at = start;
                        Err(Not::More)
                    }
                    _ if word.iter().all(|c| c.is_ascii_digit() || b"+-.".contains(c)) => Ok(self.reference(word).unwrap_or_else(|| Obj::Num(word.into()))),
                    _ => Err(Not::Value),
                }
            }
            _ => {
                self.at += 1;
                Err(Not::Value)
            }
        }
    }

    /// "12 0 R", when that's what a number begins.
    fn reference(&mut self, word: &[u8]) -> Option<Obj> {
        let back = self.at;
        let n = std::str::from_utf8(word).ok().filter(|w| !w.starts_with('+'))?.parse::<u32>().ok().filter(|n| *n < OURS)?;
        let is = self.whole().is_some() && {
            self.space();
            self.word() == b"R"
        };
        if !is {
            self.at = back;
        }
        is.then_some(Obj::Ref(n))
    }

    fn name(&mut self) -> Vec<u8> {
        self.at += 1;
        let word = self.word();
        if !word.contains(&b'#') {
            return word.into();
        }
        let (mut out, mut i) = (Vec::new(), 0);
        while let Some(&c) = word.get(i) {
            let digit = |at: usize| word.get(at).and_then(|&d| (d as char).to_digit(16));
            if let (b'#', Some(a), Some(b)) = (c, digit(i + 1), digit(i + 2)) {
                out.push((a * 16 + b) as u8);
                i += 3;
            } else {
                out.push(c);
                i += 1;
            }
        }
        out
    }

    /// Up to ">>", or as far as it goes.
    fn entries(&mut self) -> Dict {
        let mut d = Dict::new();
        loop {
            self.space();
            match self.peek() {
                None => break,
                Some(b'>') if self.rest().starts_with(b">>") => {
                    self.at += 2;
                    break;
                }
                Some(b'/') => {
                    let key = self.name();
                    self.space();
                    if self.rest().starts_with(b">>") {
                        continue; // one without a value
                    }
                    match self.value() {
                        Ok(o) => drop(d.insert(key, o)),
                        Err(Not::Value) => {}
                        Err(Not::More) => break,
                    }
                }
                _ => {
                    if let Err(Not::More) = self.value() {
                        break;
                    }
                }
            }
        }
        d
    }
}

// Reading a file.

#[derive(Clone, Copy, PartialEq)]
enum Spot {
    At(usize),
    /// In the packed list with this number.
    In(u32),
    Free,
}

/// A packed list of objects.
struct Packed {
    b: Vec<u8>,
    starts: HashMap<u32, usize>,
}

/// What pages get from the groups they're in.
const FROM_GROUP: [&str; 4] = ["Resources", "MediaBox", "CropBox", "Rotate"];
type Given = Rc<[Obj; 4]>;

struct Bookmark {
    entry: Dict,
    open: bool,
    inside: Vec<Bookmark>,
}

struct Doc {
    b: Vec<u8>,
    spots: HashMap<u32, Spot>,
    trailer: Dict,
    /// Objects written inside others where one of their own is needed.
    extra: HashMap<u32, Obj>,
    packed: RefCell<HashMap<u32, Option<Rc<Packed>>>>,
    kept: Cell<usize>,
    unpacking: Cell<u32>,
    /// Bytes gone over. A made-up file could have them gone over forever.
    spent: Cell<u64>,
    pages: Vec<(u32, Given)>,
    page_numbers: HashSet<u32>,
    groups: HashSet<u32>,
    named: std::cell::OnceCell<HashMap<Vec<u8>, Obj>>,
    bookmarks: std::cell::OnceCell<Vec<Bookmark>>,
}

impl Doc {
    fn open(path: &Path) -> Result<Doc, String> {
        let file = File::open(path).map_err(said)?;
        let len = file.metadata().map_err(said)?.len();
        if len > LARGEST_FILE {
            return Err("It's too large".into());
        }
        let mut b = Vec::new();
        b.try_reserve_exact(len as usize + 1).map_err(|_| "There's not enough memory for it")?;
        file.take(LARGEST_FILE).read_to_end(&mut b).map_err(said)?;
        Doc::read(b)
    }

    fn read(b: Vec<u8>) -> Result<Doc, String> {
        let start = find(b.get(..b.len().min(8192)).unwrap_or_default(), b"%PDF-", 0).ok_or("It isn't a PDF")?;
        let mut doc = Doc {
            b,
            spots: HashMap::new(),
            trailer: Dict::new(),
            extra: HashMap::new(),
            packed: RefCell::default(),
            kept: Cell::new(0),
            unpacking: Cell::new(0),
            spent: Cell::new(0),
            pages: Vec::new(),
            page_numbers: HashSet::new(),
            groups: HashSet::new(),
            named: Default::default(),
            bookmarks: Default::default(),
        };
        // Places are counted from "%PDF-", or from the file's start though there's more before it.
        let listed = doc.listed(start) || start > 0 && doc.listed(0);
        if !listed {
            doc.rebuild();
        }
        doc.check_lock()?;
        let said = doc.find_pages();
        if listed && doc.pages.len() < said {
            // The list of places may be what's wrong.
            let before = (doc.spots.clone(), doc.trailer.clone(), doc.pages.len());
            doc.rebuild();
            doc.check_lock()?;
            doc.find_pages();
            if doc.pages.len() < before.2 {
                (doc.spots, doc.trailer) = (before.0, before.1);
                doc.forget();
                doc.find_pages();
            }
        }
        if doc.pages.is_empty() {
            doc.loose_pages();
        }
        doc.check_time()?;
        if doc.pages.is_empty() {
            return Err(DAMAGED.into());
        }
        Ok(doc)
    }

    fn check_lock(&self) -> Result<(), String> {
        if *get(&self.trailer, "Encrypt") == Obj::Null { Ok(()) } else { Err(LOCKED.into()) }
    }

    fn check_time(&self) -> Result<(), String> {
        if self.tired() { Err(DAMAGED.into()) } else { Ok(()) }
    }

    fn spend(&self, bytes: usize) {
        self.spent.set(self.spent.get().saturating_add(bytes as u64));
    }

    fn tired(&self) -> bool {
        self.spent.get() > self.b.len() as u64 * 16 + (512 << 20)
    }

    fn forget(&mut self) {
        self.packed.borrow_mut().clear();
        self.kept.set(0);
    }

    /// Reads the file's own list of where its objects are, newest part first.
    /// False if it's not to be trusted.
    fn listed(&mut self, base: usize) -> bool {
        self.spots.clear();
        self.trailer.clear();
        let tail = self.b.len().saturating_sub(65_536);
        let end = self.b.get(tail..).unwrap_or_default();
        let Some(at) = end.windows(9).rposition(|w| w == b"startxref") else { return false };
        let Some(mut next) = Parser::new(&self.b, tail + at + 9).whole() else { return false };
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(next) {
                break; // round in a circle
            }
            let Some(trailer) = usize::try_from(next).ok().and_then(|n| self.section(n.checked_add(base)?, base)) else { return false };
            let before = get(&trailer, "Prev").int();
            for key in ["Root", "Encrypt", "Info"] {
                let value = get(&trailer, key);
                if *value != Obj::Null && *get(&self.trailer, key) == Obj::Null {
                    set(&mut self.trailer, key, value.clone());
                }
            }
            match before.map(u64::try_from) {
                Some(Ok(p)) => next = p,
                Some(Err(_)) => return false,
                None => break,
            }
            if self.tired() {
                return false;
            }
        }
        // Whether they are there. Those that aren't are looked for.
        let mut wrong = Vec::new();
        let mut right = 0;
        for (&n, &spot) in &self.spots {
            let Spot::At(at) = spot else { continue };
            let mut p = Parser::new(&self.b, at);
            if p.head() == Some(n) { right += 1 } else { wrong.push(n) }
            self.spend(p.at.saturating_sub(at));
            if self.tired() {
                return false;
            }
        }
        if wrong.len() > right {
            return false;
        }
        if !wrong.is_empty() {
            let real: HashMap<u32, usize> = self.scan().0.into_iter().collect();
            for n in wrong {
                self.spots.insert(n, real.get(&n).map_or(Spot::Free, |&at| Spot::At(at)));
            }
        }
        true
    }

    /// One part of the list: a table, or a packed one.
    fn section(&mut self, at: usize, base: usize) -> Option<Dict> {
        let b = std::mem::take(&mut self.b);
        let mut p = Parser::new(&b, at);
        let table = p.passed("xref").then(|| table(&mut p, base));
        self.spend(p.at.saturating_sub(at));
        self.b = b;
        let Some(table) = table else { return self.packed_section(at, base) };
        let (used, free, trailer) = table?;
        for (n, at) in used {
            self.spots.entry(n).or_insert(Spot::At(at));
        }
        // Says where those are that older readers were told are free.
        if let Some(at) = get(&trailer, "XRefStm").int().and_then(|n| usize::try_from(n).ok()?.checked_add(base)) {
            self.packed_section(at, base)?;
        }
        for n in free {
            self.spots.entry(n).or_insert(Spot::Free);
        }
        Some(trailer)
    }

    fn packed_section(&mut self, at: usize, base: usize) -> Option<Dict> {
        let n = Parser::new(&self.b, at).head()?;
        let (o, data) = self.object_at(at, n)?;
        let d = o.dict()?;
        if !get(&d, "Type").is("XRef") {
            return None;
        }
        let b = self.unpack(&d, data?)?;
        let Obj::Array(w) = get(&d, "W") else { return None };
        let w: Vec<usize> = w.iter().map(|n| n.int().and_then(|n| usize::try_from(n).ok()).filter(|n| *n <= 8)).collect::<Option<_>>()?;
        let &[a, m, z, ..] = &w[..] else { return None };
        let whole: usize = w.iter().sum();
        if whole == 0 {
            return None;
        }
        let index: Vec<u64> = match get(&d, "Index") {
            Obj::Array(i) => i.iter().map(|n| n.int().and_then(|n| u64::try_from(n).ok())).collect::<Option<_>>()?,
            _ => vec![0, u64::MAX],
        };
        let mut numbers = index.as_chunks::<2>().0.iter().flat_map(|&[from, count]| from..from.saturating_add(count));
        for row in b.chunks_exact(whole) {
            let Some(n) = numbers.next() else { break };
            let Some(n) = u32::try_from(n).ok().filter(|n| *n < OURS) else { break };
            let field = |from: usize, len: usize| row.get(from..from + len).unwrap_or_default().iter().fold(0u64, |v, b| v << 8 | u64::from(*b));
            let place = field(a, m);
            let _ = z; // the place in the packed list, which says the number too
            let spot = match if a == 0 { 1 } else { field(0, a) } {
                1 => usize::try_from(place).ok().and_then(|p| p.checked_add(base)).map(Spot::At),
                2 => u32::try_from(place).ok().map(Spot::In),
                _ => None,
            };
            self.spots.entry(n).or_insert(spot.unwrap_or(Spot::Free));
        }
        Some(d)
    }

    /// Every "12 0 obj" in the file, and its trailers.
    fn scan(&self) -> (Vec<(u32, usize)>, Vec<Dict>) {
        self.spend(self.b.len());
        let (b, mut at) = (&self.b[..], 0);
        let (mut heads, mut trailers) = (Vec::new(), Vec::new());
        let mut last_end = false;
        while let Some(rest) = b.get(at..).filter(|_| !self.tired()) {
            let Some(step) = rest.iter().position(|c| matches!(c, b'o' | b's' | b't')) else { break };
            at += step;
            let rest = b.get(at..).unwrap_or_default();
            if rest.starts_with(b"obj") {
                heads.extend(head_before(b, at));
                at += 3;
            } else if rest.starts_with(b"stream") && b.get(..at).unwrap_or_default().trim_ascii_end().ends_with(b">>") {
                // What's in one can look like anything, even like a PDF.
                let mut end = heads.last().and_then(|&(_, from)| self.stream_end(from, at));
                if end.is_none() && !last_end {
                    end = find(b, b"endstream", at);
                    last_end = end.is_none(); // not to look again and again
                }
                at = end.map_or(at + 6, |e| e + 9);
            } else if rest.starts_with(b"trailer") {
                let mut p = Parser::new(b, at + 7);
                if let Ok(Obj::Dict(d)) = p.value() {
                    trailers.push(d);
                    at = p.at.max(at + 7);
                } else {
                    at += 7;
                }
            } else {
                at += 1;
            }
        }
        (heads, trailers)
    }

    /// Where a stream ends by the length it says itself, if that's so.
    fn stream_end(&self, head: usize, word: usize) -> Option<usize> {
        let mut p = Parser::new(self.b.get(..word)?, head);
        p.head()?;
        let d = p.value().ok();
        self.spend(p.at.saturating_sub(head));
        let d = d?.dict()?;
        let end = usize::try_from(get(&d, "Length").int()?).ok()?.checked_add(word + 6)?;
        let mut p = Parser::new(&self.b, end);
        p.passed("endstream").then(|| p.at - 9)
    }

    /// Finds the objects without the file's list of them. Of several with one
    /// number the last counts.
    fn rebuild(&mut self) {
        self.forget();
        self.spots.clear();
        let (heads, trailers) = self.scan();
        let mut place: HashMap<u32, usize> = heads.iter().copied().collect();
        self.spots = place.iter().map(|(&n, &at)| (n, Spot::At(at))).collect();
        self.trailer.clear();
        let mut trailer = Dict::new();
        let mut keep = |d: &Dict| {
            for key in ["Root", "Encrypt", "Info"] {
                if *get(d, key) != Obj::Null {
                    set(&mut trailer, key, get(d, key).clone());
                }
            }
        };
        trailers.iter().for_each(&mut keep);
        let (mut catalog, mut lists) = (None, Vec::new());
        for &(n, at) in &heads {
            if self.spots.get(&n) != Some(&Spot::At(at)) || self.tired() {
                continue;
            }
            let Some((Obj::Dict(d), _)) = self.object_at(at, n) else { continue };
            match get(&d, "Type") {
                t if t.is("XRef") => keep(&d),
                t if t.is("ObjStm") => lists.push((n, at)),
                t if t.is("Catalog") => catalog = Some(n),
                _ => {}
            }
        }
        // Before unpacking, which is no use with a password.
        self.trailer = trailer;
        if self.check_lock().is_err() {
            return;
        }
        for (list, at) in lists {
            let Some(packed) = self.packed(list) else { continue };
            for &n in packed.starts.keys() {
                if place.get(&n).is_none_or(|p| *p <= at) {
                    place.insert(n, at);
                    self.spots.insert(n, Spot::In(list));
                }
            }
        }
        let is_catalog = |d: &Doc| d.entry(&d.trailer, "Root").dict().is_some_and(|r| *get(&r, "Pages") != Obj::Null);
        if !is_catalog(self) {
            if catalog.is_none() {
                let mut packed: Vec<u32> = self.spots.iter().filter(|s| matches!(s.1, Spot::In(_))).map(|s| *s.0).collect();
                packed.sort_unstable();
                catalog = packed.into_iter().rfind(|&n| matches!(self.load(n), Some((Obj::Dict(d), _)) if get(&d, "Type").is("Catalog")));
            }
            if let Some(n) = catalog {
                set(&mut self.trailer, "Root", Obj::Ref(n));
            }
        }
    }

    fn load(&self, n: u32) -> Option<(Obj, Option<(usize, usize)>)> {
        if let Some(o) = self.extra.get(&n) {
            return Some((o.clone(), None));
        }
        match *self.spots.get(&n)? {
            Spot::At(at) => self.object_at(at, n),
            Spot::In(list) => {
                let packed = self.packed(list)?;
                let &start = packed.starts.get(&n)?;
                if self.tired() {
                    return None;
                }
                let mut p = Parser::new(&packed.b, start);
                let o = p.value().ok();
                self.spend(p.at.saturating_sub(start));
                Some((o?, None))
            }
            Spot::Free => None,
        }
    }

    /// The object there, and where its data is if it has any.
    fn object_at(&self, at: usize, n: u32) -> Option<(Obj, Option<(usize, usize)>)> {
        if self.tired() {
            return None;
        }
        let mut p = Parser::new(&self.b, at);
        let o = (p.head() == Some(n)).then(|| p.value().unwrap_or(Obj::Null));
        self.spend(p.at.saturating_sub(at));
        let o = o?;
        let Obj::Dict(d) = &o else { return Some((o, None)) };
        if !p.passed("stream") {
            return Some((o, None));
        }
        // The data begins on the next line.
        let gap = p.rest().iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
        let after = p.b.get(p.at + gap..).unwrap_or_default();
        p.at += if after.starts_with(b"\r\n") {
            gap + 2
        } else if after.starts_with(b"\n") || after.starts_with(b"\r") {
            gap + 1
        } else {
            0
        };
        let start = p.at;
        let len = self.value_of(get(d, "Length")).int().and_then(|n| usize::try_from(n).ok());
        let said = len.and_then(|n| start.checked_add(n)).filter(|e| *e <= self.b.len());
        let is_end = |end: usize| {
            let rest = self.b.get(end..).unwrap_or_default();
            let gap = rest.iter().take(8).take_while(|c| is_space(**c)).count();
            rest.get(gap..).is_some_and(|r| r.starts_with(b"endstream") || r.starts_with(b"endobj"))
        };
        let end = match said {
            Some(end) if is_end(end) => end,
            // The length is wrong.
            _ => match find(&self.b, b"endstream", start) {
                Some(end) => {
                    self.spend(end - start);
                    let data = self.b.get(start..end).unwrap_or_default();
                    end - if data.ends_with(b"\r\n") { 2 } else { usize::from(data.ends_with(b"\n") || data.ends_with(b"\r")) }
                }
                None => {
                    self.spend(self.b.len() - start.min(self.b.len()));
                    said.unwrap_or(self.b.len())
                }
            },
        };
        Some((o, Some((start, end.max(start)))))
    }

    fn packed(&self, list: u32) -> Option<Rc<Packed>> {
        if let Some(p) = self.packed.borrow().get(&list) {
            return p.clone();
        }
        // Its length can be in another list, and that one's in this.
        if self.unpacking.get() > 4 {
            return None;
        }
        self.unpacking.set(self.unpacking.get() + 1);
        let read = || {
            let &Spot::At(at) = self.spots.get(&list)? else { return None };
            let (o, data) = self.object_at(at, list)?;
            let d = o.dict()?;
            let b = self.unpack(&d, data?)?;
            let first = usize::try_from(self.value_of(get(&d, "First")).int()?).ok()?;
            let mut p = Parser::new(b.get(..first)?, 0);
            let mut starts = HashMap::new();
            while let (Some(n), Some(at)) = (p.whole(), p.whole()) {
                if let (Ok(n), Some(at)) = (u32::try_from(n), usize::try_from(at).ok().and_then(|a| a.checked_add(first))) {
                    starts.entry(n).or_insert(at);
                }
            }
            Some(Rc::new(Packed { b, starts }))
        };
        let packed = read();
        self.unpacking.set(self.unpacking.get() - 1);
        let mut all = self.packed.borrow_mut();
        let size = packed.as_ref().map_or(0, |p| p.b.len());
        if self.kept.get() + size > KEPT {
            all.clear();
            self.kept.set(0);
        }
        self.kept.set(self.kept.get() + size);
        all.insert(list, packed.clone());
        packed
    }

    /// The data of a list of places or objects.
    fn unpack(&self, d: &Dict, (start, end): (usize, usize)) -> Option<Vec<u8>> {
        let raw = self.b.get(start..end)?;
        let one = |key: &str| match self.value_of(get(d, key)) {
            Obj::Array(a) if a.len() > 1 => None,
            Obj::Array(a) => Some(a.first().map_or(Obj::Null, |o| self.value_of(o))),
            o => Some(o),
        };
        let filter = one("Filter")?;
        if filter == Obj::Null {
            self.spend(raw.len());
            return Some(raw.into());
        }
        if !filter.is("FlateDecode") && !filter.is("Fl") {
            return None;
        }
        let mut b = Vec::new();
        // As far as it goes, if it's damaged.
        let _ = flate2::read::ZlibDecoder::new(raw).take(UNPACKED).read_to_end(&mut b);
        self.spend(b.len());
        let Some(Obj::Dict(how)) = one("DecodeParms") else { return Some(b) };
        let number = |key: &str, or: usize| self.value_of(get(&how, key)).int().map_or(Some(or), |n| usize::try_from(n).ok().filter(|n| (1..=1 << 20).contains(n)));
        let kind = number("Predictor", 1)?;
        let (colors, bits) = (number("Colors", 1)?, number("BitsPerComponent", 8)?);
        let row = number("Columns", 1)?.checked_mul(colors.checked_mul(bits)?)?.div_ceil(8);
        if row > 1 << 20 {
            return None;
        }
        unpredict(b, kind, (colors * bits).div_ceil(8), row)
    }

    /// What a value is, if it's a reference.
    fn value_of(&self, o: &Obj) -> Obj {
        let mut o = o.clone();
        for _ in 0..16 {
            let Obj::Ref(n) = o else { return o };
            o = match self.spots.get(&n) {
                // Without its data, as that would look for its length.
                Some(&Spot::At(at)) if !self.extra.contains_key(&n) && !self.tired() => {
                    let mut p = Parser::new(&self.b, at);
                    let value = if p.head() == Some(n) { p.value().unwrap_or(Obj::Null) } else { Obj::Null };
                    self.spend(p.at.saturating_sub(at));
                    value
                }
                _ => self.load(n).map_or(Obj::Null, |l| l.0),
            };
        }
        Obj::Null
    }

    fn entry(&self, d: &Dict, key: &str) -> Obj {
        self.value_of(get(d, key))
    }

    fn root(&self) -> Dict {
        self.entry(&self.trailer, "Root").dict().unwrap_or_default()
    }

    /// A number for an object written inside another.
    fn own(&mut self, o: Obj) -> u32 {
        let n = OURS + self.extra.len() as u32;
        self.extra.insert(n, o);
        n
    }

    /// Lists the pages. Returns how many the file says there are.
    fn find_pages(&mut self) -> usize {
        self.pages.clear();
        self.page_numbers.clear();
        self.groups.clear();
        self.extra.clear();
        let top = match get(&self.root(), "Pages") {
            Obj::Ref(n) => *n,
            Obj::Null => return 1,
            o => {
                let o = o.clone();
                self.own(o)
            }
        };
        let said = self.value_of(&Obj::Ref(top)).dict().and_then(|d| self.entry(&d, "Count").int()).map_or(1, |n| n.clamp(1, MOST_PAGES as i64) as usize);
        let none: Given = Rc::new([Obj::Null, Obj::Null, Obj::Null, Obj::Null]);
        let mut next = vec![(top, none)];
        while let Some((n, given)) = next.pop() {
            if self.pages.len() >= MOST_PAGES || self.tired() {
                break;
            }
            let Some(d) = self.value_of(&Obj::Ref(n)).dict() else { continue };
            let inside = self.entry(&d, "Kids").array();
            let kind = self.entry(&d, "Type");
            let Some(inside) = inside.filter(|_| !kind.is("Page")) else {
                if !kind.is("Pages") {
                    self.page_numbers.insert(n);
                    self.pages.push((n, given));
                }
                continue;
            };
            // Each group once, or they could be in one another.
            if !self.groups.insert(n) {
                continue;
            }
            let mut mine = (*given).clone();
            for (to, key) in mine.iter_mut().zip(FROM_GROUP) {
                match get(&d, key) {
                    Obj::Null => {}
                    // One for all its pages.
                    o @ Obj::Dict(_) => *to = Obj::Ref(self.own(o.clone())),
                    o => *to = o.clone(),
                }
            }
            let mine = Rc::new(mine);
            for o in inside.into_iter().rev() {
                let n = match o {
                    Obj::Ref(n) => n,
                    Obj::Dict(_) => self.own(o),
                    _ => continue,
                };
                next.push((n, mine.clone()));
            }
        }
        said
    }

    /// Any pages there are, when nothing says which.
    fn loose_pages(&mut self) {
        let mut all: Vec<u32> = self.spots.keys().copied().collect();
        all.sort_unstable();
        let none: Given = Rc::new([Obj::Null, Obj::Null, Obj::Null, Obj::Null]);
        for n in all {
            if self.value_of(&Obj::Ref(n)).dict().is_some_and(|d| get(&d, "Type").is("Page")) && self.pages.len() < MOST_PAGES {
                self.page_numbers.insert(n);
                self.pages.push((n, none.clone()));
            }
        }
    }

    /// Places in the file that have names, for links to them.
    fn named(&self) -> &HashMap<Vec<u8>, Obj> {
        self.named.get_or_init(|| {
            let root = self.root();
            let mut all: HashMap<Vec<u8>, Obj> = self.entry(&root, "Dests").dict().unwrap_or_default().into_iter().collect();
            let names = self.entry(&root, "Names").dict().unwrap_or_default();
            let (mut next, mut seen) = (vec![get(&names, "Dests").clone()], HashSet::new());
            while let Some(o) = next.pop() {
                if o.reference().is_some_and(|n| !seen.insert(n)) || self.tired() {
                    continue;
                }
                let Some(d) = self.value_of(&o).dict() else { continue };
                next.extend(self.entry(&d, "Kids").array().unwrap_or_default());
                let mut pairs = self.entry(&d, "Names").array().unwrap_or_default().into_iter();
                while let (Some(key), Some(to)) = (pairs.next(), pairs.next()) {
                    if let Obj::Str(s) = self.value_of(&key) {
                        all.entry(unescape(&s)).or_insert(to);
                    }
                }
            }
            all
        })
    }

    fn bookmarks(&self) -> &[Bookmark] {
        self.bookmarks.get_or_init(|| {
            let top = self.entry(&self.root(), "Outlines").dict().unwrap_or_default();
            self.bookmarks_from(get(&top, "First").reference(), 0, &mut HashSet::new())
        })
    }

    fn bookmarks_from(&self, first: Option<u32>, deep: u32, seen: &mut HashSet<u32>) -> Vec<Bookmark> {
        let (mut all, mut next) = (Vec::new(), first);
        while let Some(n) = next {
            if deep > 32 || seen.len() > BOOKMARKS || !seen.insert(n) {
                break;
            }
            let Some(mut entry) = self.value_of(&Obj::Ref(n)).dict() else { break };
            next = get(&entry, "Next").reference();
            let inside = self.bookmarks_from(get(&entry, "First").reference(), deep + 1, seen);
            let open = self.entry(&entry, "Count").int().is_some_and(|n| n > 0);
            entry.retain(|k, _| [&b"Title"[..], b"Dest", b"A", b"C", b"F"].contains(&&k[..]));
            all.push(Bookmark { entry, open, inside });
        }
        all
    }
}

/// The "12 0" before an "obj", and where it begins.
fn head_before(b: &[u8], at: usize) -> Option<(u32, usize)> {
    let back = |at: usize, most: usize, is: fn(u8) -> bool| at - b.get(..at).unwrap_or_default().iter().rev().take(most).take_while(|c| is(**c)).count();
    let digit: fn(u8) -> bool = |c| c.is_ascii_digit();
    let gen_end = back(at, 32, is_space);
    let gen = back(gen_end, 10, digit);
    let end = back(gen, 32, is_space);
    let start = back(end, 10, digit);
    if gen == gen_end || end == gen || start == end {
        return None;
    }
    let n = std::str::from_utf8(b.get(start..end)?).ok()?.parse().ok().filter(|n| *n < OURS)?;
    Some((n, start))
}

/// The places in a table, the numbers it says are free, and the trailer.
#[allow(clippy::type_complexity)]
fn table(p: &mut Parser, base: usize) -> Option<(Vec<(u32, usize)>, Vec<u32>, Dict)> {
    let (mut used, mut free) = (Vec::new(), Vec::new());
    while !p.passed("trailer") {
        let (first, count) = (p.whole()?, p.whole()?);
        for i in 0..count {
            // Some say there are more than there are.
            p.space();
            if p.rest().starts_with(b"trailer") {
                break;
            }
            let at = p.whole()?;
            p.whole()?;
            p.space();
            let kind = p.word();
            let Some(n) = first.checked_add(i).and_then(|n| u32::try_from(n).ok()).filter(|n| *n < OURS) else { continue };
            match (kind, usize::try_from(at).ok().and_then(|a| a.checked_add(base))) {
                (b"n", Some(at)) => used.push((n, at)),
                (b"f", _) => free.push(n),
                _ => return None,
            }
        }
    }
    match p.value() {
        Ok(Obj::Dict(d)) => Some((used, free, d)),
        _ => None,
    }
}

/// Undoes what makes tables pack better: each byte is written as how it
/// differs from the one before or above.
fn unpredict(mut b: Vec<u8>, kind: usize, step: usize, row: usize) -> Option<Vec<u8>> {
    if kind == 2 {
        for line in b.chunks_mut(row) {
            for i in step..line.len() {
                line[i] = line[i].wrapping_add(line[i - step]);
            }
        }
        return Some(b);
    }
    if kind < 10 {
        return Some(b);
    }
    let mut out = Vec::with_capacity(b.len());
    let mut above = vec![0u8; row];
    for coded in b.chunks(row + 1) {
        let (&how, coded) = coded.split_first()?;
        let mut line = vec![0u8; row];
        for i in 0..coded.len() {
            let left = if i >= step { line[i - step] } else { 0 };
            let corner = if i >= step { above[i - step] } else { 0 };
            let up = above[i];
            let guess = match how {
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => {
                    let p = i16::from(left) + i16::from(up) - i16::from(corner);
                    let far = |v: u8| (p - i16::from(v)).abs();
                    if far(left) <= far(up) && far(left) <= far(corner) {
                        left
                    } else if far(up) <= far(corner) {
                        up
                    } else {
                        corner
                    }
                }
                _ => 0,
            };
            line[i] = coded[i].wrapping_add(guess);
        }
        out.extend(&line[..coded.len()]);
        above = line;
    }
    Some(out)
}

// Writing a new one.

#[derive(Clone, Copy)]
enum Place {
    At(u64),
    In(u32, u32),
    None,
}

/// The numbers of the first two objects.
const ROOT: u32 = 1;
const PAGES: u32 = 2;

struct Out {
    to: BufWriter<File>,
    at: u64,
    /// Of all that's written, for the file's ID: the same pages get the same.
    mix: [u64; 2],
    places: Vec<Place>,
    /// Waiting to be packed together.
    small: Vec<(u32, Vec<u8>)>,
    pages: Vec<Obj>,
    root: Dict,
    info: Obj,
    bookmarks: Vec<Bookmark>,
    form: Form,
    layers: Layers,
}

/// The files' forms as one.
#[derive(Default)]
struct Form {
    fields: Vec<Obj>,
    order: Vec<Obj>,
    resources: BTreeMap<Vec<u8>, Dict>,
    /// The default look of its text.
    looks: Option<Obj>,
    redraw: bool,
    names: HashSet<Vec<u8>>,
}

/// The files' layers as one.
#[derive(Default)]
struct Layers {
    all: Vec<Obj>,
    hidden: Vec<Obj>,
    order: Vec<Obj>,
    one_of: Vec<Obj>,
    fixed: Vec<Obj>,
    when: Vec<Obj>,
}

impl Out {
    fn new(file: File) -> Result<Out, String> {
        let mut out = Out {
            to: BufWriter::with_capacity(1 << 20, file),
            at: 0,
            mix: [0xCBF2_9CE4_8422_2325, 0x6C62_272E_07BB_0142],
            places: vec![Place::None; 3],
            small: Vec::new(),
            pages: Vec::new(),
            root: Dict::new(),
            info: Obj::Null,
            bookmarks: Vec::new(),
            form: Form::default(),
            layers: Layers::default(),
        };
        // Bytes over 127 say it isn't text.
        out.put(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(out)
    }

    fn put(&mut self, b: &[u8]) -> Result<(), String> {
        for part in b.chunks(8) {
            let mut word = [0; 8];
            word[..part.len()].copy_from_slice(part);
            let word = u64::from_le_bytes(word);
            self.mix[0] = (self.mix[0] ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
            self.mix[1] = (self.mix[1].rotate_left(23) ^ word).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        }
        self.at += b.len() as u64;
        self.to.write_all(b).map_err(said)
    }

    fn number(&mut self) -> u32 {
        self.places.push(Place::None);
        self.places.len() as u32 - 1
    }

    fn placed(&mut self, n: u32, place: Place) {
        if let Some(p) = self.places.get_mut(n as usize) {
            *p = place;
        }
    }

    fn write(&mut self, n: u32, o: &Obj) -> Result<(), String> {
        let mut b = Vec::new();
        o.write(&mut b);
        self.small.push((n, b));
        if self.small.len() >= PACK { self.pack() } else { Ok(()) }
    }

    fn write_data(&mut self, n: u32, mut d: Dict, data: &[u8]) -> Result<(), String> {
        set(&mut d, "Length", num(data.len()));
        self.placed(n, Place::At(self.at));
        let mut b = format!("{n} 0 obj\n").into_bytes();
        Obj::Dict(d).write(&mut b);
        b.extend(b"\nstream\n");
        self.put(&b)?;
        self.put(data)?;
        self.put(b"\nendstream\nendobj\n")
    }

    /// Data of ours, deflated.
    fn write_packed(&mut self, n: u32, mut d: Dict, data: &[u8]) -> Result<(), String> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(data).map_err(said)?;
        set(&mut d, "Filter", name("FlateDecode"));
        self.write_data(n, d, &z.finish().map_err(said)?)
    }

    fn pack(&mut self) -> Result<(), String> {
        let small = std::mem::take(&mut self.small);
        if small.is_empty() {
            return Ok(());
        }
        let list = self.number();
        let (mut starts, mut all) = (String::new(), Vec::new());
        for (i, (n, b)) in small.iter().enumerate() {
            self.placed(*n, Place::In(list, i as u32));
            starts += &format!("{n} {} ", all.len());
            all.extend(b);
            all.push(b'\n');
        }
        let mut d = Dict::new();
        set(&mut d, "Type", name("ObjStm"));
        set(&mut d, "N", num(small.len()));
        set(&mut d, "First", num(starts.len()));
        self.write_packed(list, d, &[starts.as_bytes(), &all].concat())
    }

    /// Copies these pages of a file. With a title, its bookmarks go under one
    /// with that.
    fn add(&mut self, doc: &Doc, picked: &[usize], title: Option<&str>, progress: &mut dyn FnMut(f64) -> ControlFlow<()>) -> Result<(), String> {
        doc.spent.set(0);
        let root = doc.root();
        let form = doc.entry(&root, "AcroForm").dict().unwrap_or_default();
        let fields = doc.entry(&form, "Fields").array().unwrap_or_default();
        let mut copy = Copy {
            doc,
            out: self,
            new: HashMap::new(),
            next: Vec::new(),
            shown: HashSet::new(),
            signed: HashSet::new(),
            fields: fields.iter().filter_map(Obj::reference).collect(),
            looks: ["DA", "Q"].map(|k| doc.entry(&form, k)),
            names: Vec::new(),
        };
        // All get their numbers first, for links between them.
        let mut pages = Vec::new();
        for (n, given) in picked.iter().filter_map(|&i| doc.pages.get(i)) {
            check(progress(0.))?;
            let new = copy.out.number();
            // The same page can be there twice.
            copy.new.entry(*n).or_insert(new);
            copy.show_fields(*n);
            pages.push((*n, new, given));
        }
        let count = pages.len().max(1) as f64;
        for (i, (n, new, given)) in pages.into_iter().enumerate() {
            copy.page(n, new, given)?;
            let before = i as f64 * 0.95 / count;
            copy.rest(&mut || progress(before))?;
            check(progress((i + 1) as f64 * 0.95 / count))?;
        }
        copy.form(&form, &fields, &mut || progress(0.95))?;
        copy.layers(&doc.entry(&root, "OCProperties").dict().unwrap_or_default());
        let one = title.is_none();
        // To one page there's no need of them.
        if !one || picked.len() > 1 {
            let mut marks = copy.bookmarks(doc.bookmarks(), one);
            if let Some(title) = title {
                let mut entry = Dict::new();
                set(&mut entry, "Title", text(title));
                if let Some(to) = doc.pages.first().and_then(|p| copy.new.get(&p.0)) {
                    set(&mut entry, "Dest", Obj::Array(vec![Obj::Ref(*to), name("Fit")]));
                }
                marks = vec![Bookmark { entry, open: false, inside: marks }];
            }
            copy.out.bookmarks.append(&mut marks);
        }
        if one {
            for key in ["Lang", "ViewerPreferences", "OutputIntents"] {
                let o = copy.value(get(&root, key).clone());
                set(&mut copy.out.root, key, o);
            }
            if let Obj::Dict(d) = doc.entry(&doc.trailer, "Info") {
                let info = copy.value(Obj::Dict(d));
                let n = copy.out.number();
                copy.out.write(n, &info)?;
                copy.out.info = Obj::Ref(n);
            }
        }
        copy.rest(&mut || progress(0.95))?;
        let names = copy.names;
        self.form.names.extend(names);
        // Without this a page could have been left half empty.
        doc.check_time()?;
        check(progress(1.))
    }

    fn finish(mut self) -> Result<(), String> {
        let mut pages = Dict::new();
        set(&mut pages, "Type", name("Pages"));
        set(&mut pages, "Count", num(self.pages.len()));
        set(&mut pages, "Kids", Obj::Array(std::mem::take(&mut self.pages)));
        self.write(PAGES, &Obj::Dict(pages))?;
        let mut root = std::mem::take(&mut self.root);
        set(&mut root, "Type", name("Catalog"));
        set(&mut root, "Pages", Obj::Ref(PAGES));
        let form = std::mem::take(&mut self.form);
        if !form.fields.is_empty() {
            let mut d = Dict::new();
            set(&mut d, "Fields", Obj::Array(form.fields));
            if !form.order.is_empty() {
                set(&mut d, "CO", Obj::Array(form.order));
            }
            set(&mut d, "DR", Obj::Dict(form.resources.into_iter().map(|(k, v)| (k, Obj::Dict(v))).collect()));
            set(&mut d, "DA", form.looks.unwrap_or(Obj::Null));
            if form.redraw {
                set(&mut d, "NeedAppearances", Obj::Bool(true));
            }
            set(&mut root, "AcroForm", Obj::Dict(d));
        }
        let layers = std::mem::take(&mut self.layers);
        if !layers.all.is_empty() {
            let mut d = Dict::new();
            for (key, list) in [("OFF", layers.hidden), ("Order", layers.order), ("RBGroups", layers.one_of), ("Locked", layers.fixed), ("AS", layers.when)] {
                if !list.is_empty() {
                    set(&mut d, key, Obj::Array(list));
                }
            }
            let mut all = Dict::new();
            set(&mut all, "OCGs", Obj::Array(layers.all));
            set(&mut all, "D", Obj::Dict(d));
            set(&mut root, "OCProperties", Obj::Dict(all));
        }
        let marks = std::mem::take(&mut self.bookmarks);
        if !marks.is_empty() {
            let top = self.number();
            let (mut d, _) = self.write_bookmarks(marks, top)?;
            set(&mut d, "Type", name("Outlines"));
            self.write(top, &Obj::Dict(d))?;
            set(&mut root, "Outlines", Obj::Ref(top));
        }
        self.write(ROOT, &Obj::Dict(root))?;
        self.pack()?;

        // Where everything is.
        let (n, start) = (self.number(), self.at);
        self.placed(n, Place::At(start));
        let wide = if u32::try_from(start).is_ok() { 4 } else { 8 };
        let mut rows = Vec::new();
        for place in &self.places {
            let (kind, a, b) = match *place {
                Place::None => (0, 0, 0xFFFF),
                Place::At(at) => (1, at, 0),
                Place::In(list, i) => (2, u64::from(list), i as u16),
            };
            rows.push(kind);
            rows.extend(&a.to_be_bytes()[8 - wide..]);
            rows.extend(b.to_be_bytes());
        }
        let id = hex(&self.mix.iter().flat_map(|m| m.to_be_bytes()).collect::<Vec<_>>());
        let mut d = Dict::new();
        set(&mut d, "Type", name("XRef"));
        set(&mut d, "Size", num(self.places.len()));
        set(&mut d, "W", Obj::Array(vec![num(1), num(wide), num(2)]));
        set(&mut d, "Root", Obj::Ref(ROOT));
        set(&mut d, "Info", self.info.clone());
        set(&mut d, "ID", Obj::Array(vec![id.clone(), id]));
        self.write_packed(n, d, &rows)?;
        self.put(format!("startxref\n{start}\n%%EOF\n").as_bytes())?;
        self.to.flush().map_err(said)
    }

    /// Returns what the one they're in says of them, and how many are seen
    /// when that one's open.
    fn write_bookmarks(&mut self, marks: Vec<Bookmark>, parent: u32) -> Result<(Dict, usize), String> {
        let numbers: Vec<u32> = marks.iter().map(|_| self.number()).collect();
        let mut seen = marks.len();
        for (i, mark) in marks.into_iter().enumerate() {
            let Some(&n) = numbers.get(i) else { break };
            let mut d = mark.entry;
            set(&mut d, "Parent", Obj::Ref(parent));
            if let Some(&before) = i.checked_sub(1).and_then(|i| numbers.get(i)) {
                set(&mut d, "Prev", Obj::Ref(before));
            }
            if let Some(&after) = numbers.get(i + 1) {
                set(&mut d, "Next", Obj::Ref(after));
            }
            if !mark.inside.is_empty() {
                let (inside, count) = self.write_bookmarks(mark.inside, n)?;
                d.extend(inside);
                if mark.open {
                    seen += count;
                } else {
                    set(&mut d, "Count", num(format!("-{count}")));
                }
            }
            self.write(n, &Obj::Dict(d))?;
        }
        let mut d = Dict::new();
        if let (Some(&first), Some(&last)) = (numbers.first(), numbers.last()) {
            set(&mut d, "First", Obj::Ref(first));
            set(&mut d, "Last", Obj::Ref(last));
            set(&mut d, "Count", num(seen));
        }
        Ok((d, seen))
    }
}

/// Copying from one file into the new one.
struct Copy<'a> {
    doc: &'a Doc,
    out: &'a mut Out,
    /// The new numbers of what's copied or will be.
    new: HashMap<u32, u32>,
    /// Still to be copied: old number, new number.
    next: Vec<(u32, u32)>,
    /// Form fields on these pages, and those they're parts of.
    shown: HashSet<u32>,
    /// Fields that show a signature.
    signed: HashSet<u32>,
    /// The form's outermost fields.
    fields: HashSet<u32>,
    /// What the form says of all its text: look and alignment.
    looks: [Obj; 2],
    /// Names of its outermost fields.
    names: Vec<Vec<u8>>,
}

impl Copy<'_> {
    fn show_fields(&mut self, page: u32) {
        let doc = self.doc;
        let Some(page) = doc.value_of(&Obj::Ref(page)).dict() else { return };
        for n in doc.entry(&page, "Annots").array().unwrap_or_default().iter().filter_map(Obj::reference) {
            if self.is_signed(n) {
                self.signed.insert(n);
                continue;
            }
            let mut next = Some(n);
            while let Some(at) = next.filter(|at| !self.shown.contains(at)) {
                let Some(d) = doc.value_of(&Obj::Ref(at)).dict() else { break };
                // Other notes have parents too, but not of this kind.
                if at == n && !get(&d, "Subtype").is("Widget") {
                    break;
                }
                self.shown.insert(at);
                next = get(&d, "Parent").reference();
            }
        }
    }

    /// Whether it shows a signature: a field's kind and value can be said by
    /// one it's part of.
    fn is_signed(&self, n: u32) -> bool {
        let (mut next, mut kind, mut value) = (Some(n), Obj::Null, Obj::Null);
        for _ in 0..16 {
            let Some(d) = next.and_then(|n| self.doc.value_of(&Obj::Ref(n)).dict()) else { break };
            if next == Some(n) && !get(&d, "Subtype").is("Widget") {
                return false;
            }
            for (key, to) in [("FT", &mut kind), ("V", &mut value)] {
                if *to == Obj::Null {
                    *to = get(&d, key).clone();
                }
            }
            next = get(&d, "Parent").reference();
        }
        kind.is("Sig") && value != Obj::Null
    }

    fn page(&mut self, n: u32, new: u32, given: &Given) -> Result<(), String> {
        let mut d = self.doc.value_of(&Obj::Ref(n)).dict().unwrap_or_default();
        for (key, value) in FROM_GROUP.iter().zip(given.iter()) {
            if self.doc.entry(&d, key) == Obj::Null {
                set(&mut d, key, value.clone());
            }
        }
        // Of the file as a whole: its text's structure, and articles.
        for key in ["Parent", "StructParents", "B"] {
            d.remove(key.as_bytes());
        }
        let mut d = self.entries(d);
        set(&mut d, "Type", name("Page"));
        set(&mut d, "Parent", Obj::Ref(PAGES));
        self.out.pages.push(Obj::Ref(new));
        self.out.write(new, &Obj::Dict(d))
    }

    /// Copies all that what's copied so far needs. That can be very much for
    /// one page, so `go` is asked before each object.
    fn rest(&mut self, go: &mut dyn FnMut() -> ControlFlow<()>) -> Result<(), String> {
        while let Some((n, new)) = self.next.pop() {
            check(go())?;
            let (o, data) = self.doc.load(n).unwrap_or((Obj::Null, None));
            let Obj::Dict(mut d) = o else {
                let o = self.value(o);
                self.out.write(new, &o)?;
                continue;
            };
            let kind = get(&d, "Type");
            // They'd bring in the whole file.
            let whole = ["Catalog", "Pages", "StructTreeRoot", "StructElem"].iter().any(|k| kind.is(k)) || kind.is("Page") && d.contains_key(&b"Parent"[..]);
            if data.is_none() && whole {
                self.out.write(new, &Obj::Null)?;
                continue;
            }
            if self.shown.contains(&n) {
                if let Obj::Array(mut inside) = self.doc.entry(&d, "Kids") {
                    inside.retain(|o| o.reference().is_some_and(|n| self.shown.contains(&n)));
                    set(&mut d, "Kids", Obj::Array(inside));
                }
            }
            if self.signed.contains(&n) {
                // It signs the old file, not this one. What it shows stays, as a picture.
                d.retain(|k, _| [&b"Type"[..], b"Rect", b"AP", b"AS", b"F", b"P", b"Contents", b"OC"].contains(&&k[..]));
                set(&mut d, "Subtype", name("Stamp"));
            } else if self.fields.contains(&n) {
                self.field(&mut d);
            }
            let d = self.entries(d);
            match data {
                Some((start, end)) => self.out.write_data(new, d, self.doc.b.get(start..end).unwrap_or_default())?,
                None => self.out.write(new, &Obj::Dict(d))?,
            }
        }
        Ok(())
    }

    fn value(&mut self, o: Obj) -> Obj {
        match o {
            Obj::Ref(n) => self.reference(n),
            Obj::Array(a) => Obj::Array(a.into_iter().map(|o| self.value(o)).collect()),
            Obj::Dict(d) => Obj::Dict(self.entries(d)),
            o => o,
        }
    }

    fn reference(&mut self, n: u32) -> Obj {
        if let Some(&new) = self.new.get(&n) {
            return Obj::Ref(new);
        }
        let there = self.doc.extra.contains_key(&n) || self.doc.spots.get(&n).is_some_and(|s| *s != Spot::Free);
        if !there || self.doc.page_numbers.contains(&n) || self.doc.groups.contains(&n) {
            return Obj::Null;
        }
        let new = self.out.number();
        self.new.insert(n, new);
        self.next.push((n, new));
        Obj::Ref(new)
    }

    fn entries(&mut self, mut d: Dict) -> Dict {
        let is_goto = |d: &Dict| get(d, "S").is("GoTo");
        if is_goto(&d) {
            let to = self.target(get(&d, "D")).unwrap_or(Obj::Null);
            set(&mut d, "D", to);
            d.remove(&b"SD"[..]);
        } else if get(&d, "Subtype").is("Link") || d.contains_key(&b"Title"[..]) && (d.contains_key(&b"Dest"[..]) || d.contains_key(&b"A"[..])) {
            // Links by name too become plain ones, as names aren't kept.
            let action = self.doc.entry(&d, "A").dict().filter(is_goto);
            let to = action.as_ref().map(|a| get(a, "D")).or(d.get(&b"Dest"[..])).cloned();
            if let Some(to) = to {
                if action.is_some() {
                    d.remove(&b"A"[..]);
                }
                let to = self.target(&to).unwrap_or(Obj::Null);
                set(&mut d, "Dest", to);
            }
        }
        if d.contains_key(&b"Subtype"[..]) {
            d.remove(&b"StructParent"[..]);
        }
        d.into_iter().map(|(k, o)| (k, self.value(o))).collect()
    }

    /// Where a link goes, as [page …], if that page is among these.
    fn target(&self, to: &Obj) -> Option<Obj> {
        let mut to = self.doc.value_of(to);
        for _ in 0..4 {
            to = match to {
                Obj::Array(mut a) => {
                    let first = a.first_mut()?;
                    // Some say which page by counting.
                    if let Some(page) = first.int().and_then(|i| self.doc.pages.get(usize::try_from(i).ok()?)) {
                        *first = Obj::Ref(page.0);
                    }
                    let n = first.reference()?;
                    return (self.doc.page_numbers.contains(&n) && self.new.contains_key(&n)).then_some(Obj::Array(a));
                }
                Obj::Str(s) => self.doc.value_of(self.doc.named().get(&unescape(&s))?),
                Obj::Name(n) => self.doc.value_of(self.doc.named().get(&n)?),
                Obj::Dict(d) => self.doc.entry(&d, "D"),
                _ => return None,
            };
        }
        None
    }

    /// An outermost form field.
    fn field(&mut self, d: &mut Dict) {
        for (key, value) in ["DA", "Q"].iter().zip(&self.looks) {
            if *get(d, key) == Obj::Null {
                set(d, key, value.clone());
            }
        }
        let Obj::Str(raw) = self.doc.entry(d, "T") else { return };
        let said = unescape(&raw);
        // Two files' fields with one name would be one field.
        let mut name = said.clone();
        for n in 2..10_000 {
            if !self.out.form.names.contains(&name) {
                break;
            }
            name = said.clone();
            let wide = said.starts_with(&[0xFE, 0xFF]);
            format!(" {n}").bytes().for_each(|b| name.extend(if wide { vec![0, b] } else { vec![b] }));
        }
        if name != said {
            set(d, "T", hex(&name));
        }
        self.names.push(name);
    }

    fn form(&mut self, form: &Dict, fields: &[Obj], go: &mut dyn FnMut() -> ControlFlow<()>) -> Result<(), String> {
        let here = |c: &Self, list: &[Obj]| list.iter().filter_map(|o| c.new.get(&o.reference().filter(|n| !c.signed.contains(n))?)).map(|n| Obj::Ref(*n)).collect::<Vec<_>>();
        let mine = here(self, fields);
        if mine.is_empty() {
            return Ok(());
        }
        self.out.form.fields.extend(mine);
        let order = here(self, &self.doc.entry(form, "CO").array().unwrap_or_default());
        self.out.form.order.extend(order);
        self.out.form.redraw |= self.doc.entry(form, "NeedAppearances") == Obj::Bool(true);
        if self.out.form.looks.is_none() && self.looks[0] != Obj::Null {
            self.out.form.looks = Some(self.looks[0].clone());
        }
        for (kind, list) in self.doc.entry(form, "DR").dict().unwrap_or_default() {
            let Obj::Dict(list) = self.doc.value_of(&list) else { continue };
            for (key, o) in list {
                if self.out.form.resources.get(&kind).is_some_and(|d| d.contains_key(&key)) {
                    continue;
                }
                let o = self.value(o);
                self.out.form.resources.entry(kind.clone()).or_default().insert(key, o);
            }
        }
        self.rest(go)
    }

    /// Which layers there are, and which don't show.
    fn layers(&mut self, all: &Dict) {
        let doc = self.doc;
        let d = doc.entry(all, "D").dict().unwrap_or_default();
        let set_of = |key: &str| doc.entry(&d, key).array().unwrap_or_default().iter().filter_map(Obj::reference).collect::<HashSet<u32>>();
        let (on, off) = (set_of("ON"), set_of("OFF"));
        let none_on = doc.entry(&d, "BaseState").is("OFF");
        for n in doc.entry(all, "OCGs").array().unwrap_or_default().iter().filter_map(Obj::reference) {
            let Some(&new) = self.new.get(&n) else { continue };
            self.out.layers.all.push(Obj::Ref(new));
            if if none_on { !on.contains(&n) } else { off.contains(&n) } {
                self.out.layers.hidden.push(Obj::Ref(new));
            }
        }
        let list = |c: &Self, key: &str| c.known(doc.entry(&d, key), 0).and_then(Obj::array).unwrap_or_default();
        let (order, one_of, fixed) = (list(self, "Order"), list(self, "RBGroups"), list(self, "Locked"));
        self.out.layers.order.extend(order);
        self.out.layers.one_of.extend(one_of);
        self.out.layers.fixed.extend(fixed);
        for o in doc.entry(&d, "AS").array().unwrap_or_default() {
            let Some(mut d) = doc.value_of(&o).dict() else { continue };
            let Some(list) = self.known(doc.entry(&d, "OCGs"), 0) else { continue };
            d.remove(&b"OCGs"[..]);
            let mut d = self.entries(d);
            set(&mut d, "OCGs", list);
            self.out.layers.when.push(Obj::Dict(d));
        }
    }

    /// A list of layers with only those that are copied, and the names between.
    fn known(&self, o: Obj, deep: usize) -> Option<Obj> {
        match o {
            Obj::Ref(n) => match self.new.get(&n) {
                Some(new) => Some(Obj::Ref(*new)),
                None => self.known(Obj::Array(self.doc.value_of(&o).array()?), deep + 1),
            },
            Obj::Array(a) if deep < 16 => {
                let a: Vec<Obj> = a.into_iter().filter_map(|o| self.known(o, deep + 1)).collect();
                a.iter().any(|o| !matches!(o, Obj::Str(_))).then_some(Obj::Array(a))
            }
            Obj::Str(_) => Some(o),
            _ => None,
        }
    }

    /// With `only`, those to these pages.
    fn bookmarks(&mut self, marks: &[Bookmark], only: bool) -> Vec<Bookmark> {
        let mut all = Vec::new();
        for m in marks {
            let inside = self.bookmarks(&m.inside, only);
            let mut entry = m.entry.clone();
            if only && !self.goes(&entry) {
                if inside.is_empty() {
                    continue;
                }
                entry.remove(&b"A"[..]);
            }
            if get(&entry, "Title") == &Obj::Null {
                set(&mut entry, "Title", text(""));
            }
            all.push(Bookmark { entry: self.entries(entry), open: m.open, inside });
        }
        all
    }

    fn goes(&self, entry: &Dict) -> bool {
        let to = match self.doc.entry(entry, "A") {
            Obj::Dict(a) if get(&a, "S").is("GoTo") => get(&a, "D").clone(),
            _ => get(entry, "Dest").clone(),
        };
        self.target(&to).is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::process::CommandExt as _;
    use super::*;
    use ControlFlow::{Break, Continue};

    /// A PDF of these objects, "12 0 obj" first, with a table of places.
    fn built(objects: &[&str], trailer: &str) -> Vec<u8> {
        let mut b = b"%PDF-1.4\n".to_vec();
        part(&mut b, objects, trailer);
        b
    }

    /// Adds objects and a table of them. Returns where the table is.
    fn part(b: &mut Vec<u8>, objects: &[&str], trailer: &str) -> usize {
        let mut places = Vec::new();
        for o in objects {
            places.push((o.split(' ').next().unwrap().to_string(), b.len()));
            b.extend(format!("{o}\nendobj\n").bytes());
        }
        let at = b.len();
        b.extend(b"xref\n0 1\n0000000000 65535 f \n");
        places.iter().for_each(|(n, at)| b.extend(format!("{n} 1\n{at:010} 00000 n \n").bytes()));
        b.extend(format!("trailer\n<<{trailer}>>\nstartxref\n{at}\n%%EOF\n").bytes());
        at
    }

    /// Two pages, the second with its own size, in a group with a size and turn.
    fn two(more: &[&str]) -> Vec<u8> {
        let mut all = vec![
            "1 0 obj\n<</Type/Catalog/Pages 2 0 R/AcroForm 8 0 R/Outlines 20 0 R/Names<</Dests<</Names[(two) [4 0 R/Fit]]>>>>>>",
            "2 0 obj\n<</Type/Pages/Kids[3 0 R 4 0 R]/Count 2/MediaBox[0 0 200 100]/Rotate 90/Resources<</Font<</F 5 0 R>>>>>>",
            "3 0 obj\n<</Type/Page/Parent 2 0 R/Contents 6 0 R/Annots[7 0 R 9 0 R 10 0 R]>>",
            "4 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 50 50]/Contents 6 0 R/Annots[11 0 R]>>",
            "5 0 obj\n<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>",
            "6 0 obj\n<</Length 12 0 R>>\nstream\nBT /F 9 Tf (a) Tj ET\nendstream",
            "7 0 obj\n<</Type/Annot/Subtype/Link/Rect[0 0 9 9]/Dest(two)>>",
            "9 0 obj\n<</Type/Annot/Subtype/Widget/Parent 13 0 R/P 3 0 R/Rect[0 0 9 9]>>",
            "10 0 obj\n<</Type/Annot/Subtype/Link/Rect[0 0 9 9]/A<</S/GoTo/D[4 0 R/Fit]>>>>",
            "11 0 obj\n<</Type/Annot/Subtype/Widget/Parent 13 0 R/P 4 0 R/Rect[0 0 9 9]>>",
            "12 0 obj\n20",
            "13 0 obj\n<</FT/Tx/T(name)/Kids[9 0 R 11 0 R]>>",
            "8 0 obj\n<</Fields[13 0 R]/DA(/F 0 Tf)/DR<</Font<</F 5 0 R>>>>>>",
            "20 0 obj\n<</First 21 0 R/Last 21 0 R/Count 1>>",
            "21 0 obj\n<</Title(Second)/Dest(two)/Parent 20 0 R>>",
        ];
        all.extend(more);
        built(&all, "/Size 30/Root 1 0 R")
    }

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("pdf-test-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }
        fn file(&self, name: &str, b: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, b).unwrap();
            path
        }
        fn names(&self) -> Vec<String> {
            let mut all: Vec<String> = std::fs::read_dir(&self.0).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
            all.sort();
            all
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn page(doc: &Doc, i: usize) -> Dict {
        doc.value_of(&Obj::Ref(doc.pages[i].0)).dict().unwrap()
    }

    fn all_text(doc: &Doc) -> String {
        let mut all: Vec<u32> = doc.spots.keys().copied().collect();
        all.sort_unstable();
        let mut b = Vec::new();
        all.iter().filter_map(|n| doc.load(*n)).for_each(|(o, _)| {
            o.write(&mut b);
            b.push(b'\n');
        });
        String::from_utf8_lossy(&b).into_owned()
    }

    fn count(b: Vec<u8>) -> Result<usize, String> {
        Doc::read(b).map(|d| d.pages.len())
    }

    #[test]
    fn page_ranges() {
        assert_eq!(ranges("1-3, 5, 8-", 9), Some(vec![(1, 3), (5, 5), (8, 9)]));
        assert_eq!(ranges(" 2 – 2 ", 2), Some(vec![(2, 2)]));
        for bad in ["", "0", "3-2", "1-10", "a", "1,", "-3", "1-2-3", "+1", "99999999999999999999999"] {
            assert_eq!(ranges(bad, 9), None, "{bad}");
        }
    }

    /// Every file and folder in `dir` and in those, with what the files hold.
    fn everything(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut all = BTreeMap::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                all.extend(everything(&path));
                all.insert(path, None);
            } else {
                let b = std::fs::read(&path).unwrap();
                all.insert(path, Some(b));
            }
        }
        all
    }

    /// Stops the work at each of its questions in turn, the last one before
    /// publication too.
    #[test]
    fn stopped_at_any_point_leaves_nothing() {
        type Work<'a> = &'a dyn Fn(&mut dyn FnMut(u32) -> ControlFlow<()>) -> Result<PathBuf, String>;
        let dir = Folder::new("cancel-anywhere");
        let (a, b) = (dir.file("a.pdf", &two(&[])), dir.file("b.pdf", &two(&[])));
        // What's there already, under the names the results would have.
        dir.file("a combined.pdf", b"keep");
        dir.file("a 1.pdf", b"keep");
        std::fs::create_dir(dir.0.join("a pages")).unwrap();
        dir.file("a pages/a 1.pdf", b"keep");
        let before = everything(&dir.0);
        let works: [Work; 4] = [
            &|p| combine(&[a.clone(), b.clone()], p),
            &|p| separate(&a, &Split::Ranges(vec![(1, 1)]), p),
            &|p| separate(&a, &Split::EachPage, p),
            &|p| separate(&a, &Split::Ranges(vec![(1, 2), (2, 2), (2, 2)]), p),
        ];
        for (i, work) in works.iter().enumerate() {
            let mut said = Vec::new();
            let made = work(&mut |p| {
                said.push(p);
                Continue(())
            })
            .unwrap();
            assert!(said.is_sorted() && said.first() == Some(&0) && said.last() == Some(&100), "{i}: {said:?}");
            // Only the last says it's all done.
            assert_eq!(said.iter().filter(|p| **p == 100).count(), 1, "{i}: {said:?}");
            if made.is_dir() {
                std::fs::remove_dir_all(made).unwrap();
            } else {
                std::fs::remove_file(made).unwrap();
            }
            for stop in 0..said.len() {
                let mut asked = 0;
                let result = work(&mut |_| {
                    asked += 1;
                    if asked > stop { Break(()) } else { Continue(()) }
                });
                assert_eq!(result.unwrap_err(), CANCELED, "{i} at {stop}");
                assert_eq!(asked, stop + 1, "{i}: went on after being stopped");
                assert!(everything(&dir.0) == before, "{i} at {stop}: {:?}", everything(&dir.0).keys());
            }
        }
    }

    #[test]
    fn cancel_combine_after_some_pages() {
        let dir = Folder::new("cancel-pages");
        let pages = format!("2 0 obj\n<</Type/Pages/Kids[{}]/Count 300>>", "3 0 R ".repeat(300));
        let pdf = built(&["1 0 obj\n<</Type/Catalog/Pages 2 0 R>>", &pages, "3 0 obj\n<</Type/Page/Parent 2 0 R>>"], "/Size 4/Root 1 0 R");
        let src = dir.file("a.pdf", &pdf);
        let temp = dir.0.join(format!("pdf-{}.tmp", std::process::id()));
        // Numbering the pages is 300 questions, so this is 50 pages into copying.
        let mut asked = 0;
        let result = combine(&[src], &mut |_| {
            asked += 1;
            if asked < 352 {
                return Continue(());
            }
            assert!(temp.is_file());
            Break(())
        });
        assert_eq!(result.unwrap_err(), CANCELED);
        assert_eq!(asked, 352);
        assert_eq!(dir.names(), ["a.pdf"]);
    }

    /// One page can need much of the file.
    #[test]
    fn cancel_among_one_pages_objects() {
        let dir = Folder::new("cancel-objects");
        let refs: String = (10..210).map(|n| format!("{n} 0 R ")).collect();
        let notes: Vec<String> = (10..210).map(|n| format!("{n} 0 obj\n<</Type/Annot/Subtype/Text>>")).collect();
        let page = format!("3 0 obj\n<</Type/Page/Annots[{refs}]>>");
        let mut objects = vec!["1 0 obj\n<</Type/Catalog/Pages 2 0 R>>", "2 0 obj\n<</Type/Pages/Kids[3 0 R]/Count 1>>", &page];
        objects.extend(notes.iter().map(String::as_str));
        let src = dir.file("a.pdf", &built(&objects, "/Root 1 0 R"));
        let mut asked = 0;
        let result = separate(&src, &Split::EachPage, &mut |_| {
            asked += 1;
            if asked < 50 { Continue(()) } else { Break(()) }
        });
        assert_eq!(result.unwrap_err(), CANCELED);
        assert_eq!(asked, 50);
        assert_eq!(dir.names(), ["a.pdf"]);
    }

    /// Where parts are until all are whole, or a single file is.
    fn staging(dir: &Folder) -> PathBuf {
        dir.0.join(format!("pdf-{}.tmp", std::process::id()))
    }

    fn is_hidden(path: &Path) -> bool {
        path.metadata().unwrap().file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
    }

    /// Another file under this one's name.
    fn replace(path: &Path) {
        let new = path.with_extension("new");
        std::fs::write(&new, b"keep").unwrap();
        std::fs::rename(new, path).unwrap();
    }

    #[test]
    fn parts_get_their_names_at_the_end_and_others_files_stay() {
        let dir = Folder::new("cancel-parts");
        let src = dir.file("a.pdf", &two(&[]));
        let folder = staging(&dir);
        let other = folder.join("other.pdf");
        let result = separate(&src, &Split::EachPage, &mut |p| {
            if p < 100 {
                return Continue(());
            }
            // Both are written, and neither is out where it's looked for.
            assert_eq!(everything(&folder).len(), 2);
            assert!(!dir.0.join("a pages").exists());
            std::fs::write(&other, b"keep").unwrap();
            Break(())
        });
        // The folder can't go with that in it, so it's said, and it can be seen.
        assert_eq!(result.unwrap_err(), left(CANCELED.into(), &folder));
        assert!(!is_hidden(&folder));
        assert_eq!(everything(&folder), BTreeMap::from([(other, Some(b"keep".to_vec()))]));
    }

    #[test]
    fn the_folder_appears_with_everything_in_it() {
        let dir = Folder::new("at-once");
        let src = dir.file("a.pdf", &two(&[]));
        let hidden = staging(&dir);
        let mut asked = 0;
        let made = separate(&src, &Split::EachPage, &mut |p| {
            asked += 1;
            assert!(asked == 1 || is_hidden(&hidden));
            assert!(dir.names().iter().all(|n| n == "a.pdf" || dir.0.join(n) == hidden), "at {p}%: {:?}", dir.names());
            Continue(())
        })
        .unwrap();
        assert!(!is_hidden(&made));
        assert_eq!(dir.names(), ["a pages", "a.pdf"]);
        assert_eq!(everything(&made).len(), 2);
    }

    /// Something else takes the name after the last question.
    #[test]
    fn a_name_taken_meanwhile_is_left_alone() {
        let dir = Folder::new("name-taken");
        let src = dir.file("a.pdf", &two(&[]));
        let taken = |name: &'static str| {
            let path = dir.0.join(name);
            move |p: u32| {
                if p == 100 {
                    std::fs::write(&path, b"keep").unwrap();
                }
                Continue(())
            }
        };
        assert_eq!(combine(std::slice::from_ref(&src), &mut taken("a combined.pdf")).unwrap(), dir.0.join("a combined 2.pdf"));
        assert_eq!(separate(&src, &Split::Ranges(vec![(1, 1)]), &mut taken("a 1.pdf")).unwrap(), dir.0.join("a 1 2.pdf"));
        // A file has the name first, then a folder, and an empty one at that.
        assert_eq!(separate(&src, &Split::EachPage, &mut taken("a pages")).unwrap(), dir.0.join("a pages 2"));
        let third = dir.0.join("a pages 3");
        let made = separate(&src, &Split::EachPage, &mut |p| {
            if p == 100 {
                std::fs::create_dir(&third).unwrap();
            }
            Continue(())
        });
        assert_eq!(made.unwrap(), dir.0.join("a pages 4"));
        assert!(everything(&third).is_empty());
        for name in ["a combined.pdf", "a 1.pdf", "a pages"] {
            assert_eq!(std::fs::read(dir.0.join(name)).unwrap(), b"keep", "{name}");
        }
    }

    #[test]
    fn a_file_put_in_place_of_ours_survives() {
        let dir = Folder::new("replaced");
        let src = dir.file("a.pdf", &two(&[]));
        let temp = staging(&dir);
        // One of the parts.
        let part = temp.join("a 1.pdf");
        let result = separate(&src, &Split::EachPage, &mut |p| {
            if p < 100 {
                return Continue(());
            }
            replace(&part);
            Break(())
        });
        assert_eq!(result.unwrap_err(), left(CANCELED.into(), &temp));
        assert_eq!(everything(&temp), BTreeMap::from([(part, Some(b"keep".to_vec()))]));
        std::fs::remove_dir_all(&temp).unwrap();
        // The only file, when stopped and when not.
        for go_on in [false, true] {
            let result = combine(std::slice::from_ref(&src), &mut |p| {
                if p < 100 {
                    return Continue(());
                }
                replace(&temp);
                if go_on { Continue(()) } else { Break(()) }
            });
            let e = result.unwrap_err();
            assert!(go_on || e == CANCELED, "{e}");
            assert_eq!(std::fs::read(&temp).unwrap(), b"keep");
            assert_eq!(dir.names().len(), 2);
            std::fs::remove_file(&temp).unwrap();
        }
    }

    /// Held as a program does that lets nobody rename or delete what it shows.
    fn hold(path: &Path) -> File {
        File::options().read(true).share_mode(1).open(path).unwrap()
    }

    #[test]
    fn a_part_held_open_is_waited_for() {
        let dir = Folder::new("held-a-moment");
        let src = dir.file("a.pdf", &two(&[]));
        let part = staging(&dir).join("a 1.pdf");
        let made = separate(&src, &Split::EachPage, &mut |p| {
            if p == 100 {
                let held = hold(&part);
                std::thread::spawn(move || {
                    std::thread::sleep(WAIT * 3);
                    drop(held);
                });
            }
            Continue(())
        });
        assert_eq!(made.unwrap(), dir.0.join("a pages"));
        assert_eq!(dir.names(), ["a pages", "a.pdf"]);
    }

    #[test]
    fn what_cant_be_removed_is_said() {
        let dir = Folder::new("held");
        let src = dir.file("a.pdf", &two(&[]));
        let temp = staging(&dir);
        let part = temp.join("a 1.pdf");
        let mut held = None;
        let e = separate(&src, &Split::EachPage, &mut |p| {
            if p == 100 {
                held = Some(hold(&part));
            }
            Continue(())
        })
        .unwrap_err();
        assert!(e.ends_with(&format!("\nUnfinished files are left in {}", temp.display())), "{e}");
        // Nothing has the final name, and what could be removed was.
        assert_eq!(dir.names(), ["a.pdf".into(), temp.file_name().unwrap().to_string_lossy().into_owned()]);
        assert_eq!(everything(&temp).keys().collect::<Vec<_>>(), [&part]);
        assert!(!is_hidden(&temp));
    }

    /// Cancel counts while it waits, not only after.
    #[test]
    fn stopped_while_waiting_for_a_part() {
        let dir = Folder::new("cancel-waiting");
        let src = dir.file("a.pdf", &two(&[]));
        let part = staging(&dir).join("a 1.pdf");
        let (mut held, mut waited) = (None, 0);
        let result = separate(&src, &Split::EachPage, &mut |p| {
            if p == 100 {
                held = Some(hold(&part));
            } else if held.is_some() {
                assert_eq!(p, 99);
                waited += 1;
                if waited == 3 {
                    // Let go, so that nothing but the answer stops it.
                    held = None;
                    return Break(());
                }
            }
            Continue(())
        });
        assert_eq!(result.unwrap_err(), CANCELED);
        assert_eq!(waited, 3);
        assert_eq!(dir.names(), ["a.pdf"]);
    }

    #[test]
    fn renaming_an_open_one_never_replaces() {
        let dir = Folder::new("rename-open");
        let (file, folder) = (dir.file("file", b"keep"), dir.0.join("folder"));
        std::fs::create_dir(&folder).unwrap();
        let mut one = Made::default();
        one.file(&dir.0).unwrap().write_all(b"ours").unwrap();
        let mut many = Made::default();
        many.folder(&dir.0).unwrap();
        for made in [&one, &many] {
            let (path, ours) = made.main.as_ref().unwrap();
            for taken in [&file, &folder] {
                assert_eq!(rename(ours, taken).unwrap_err().kind(), ErrorKind::AlreadyExists);
            }
            assert!(path.exists());
        }
        assert_eq!(std::fs::read(&file).unwrap(), b"keep");
        assert!(everything(&folder).is_empty());
        // What's open is renamed, not what has its name by then.
        let (path, ours) = one.main.as_ref().unwrap();
        std::fs::rename(path, dir.0.join("moved")).unwrap();
        std::fs::write(path, b"keep").unwrap();
        let new = one.publish(&dir.0, &"new".into(), ".pdf", &mut || Continue(())).unwrap();
        assert_eq!(std::fs::read(&new).unwrap(), b"ours");
        assert_eq!(std::fs::read(path).unwrap(), b"keep");
        assert!(!dir.0.join("moved").exists() && !is_removed(ours));
    }

    #[test]
    fn nobody_else_can_take_the_folder() {
        let dir = Folder::new("folder-held");
        let src = dir.file("a.pdf", &two(&[]));
        let temp = staging(&dir);
        let cant_take = || {
            let busy = |e: std::io::Error| assert_eq!(e.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
            busy(open(&temp, DELETE, SHARED).unwrap_err());
            busy(std::fs::remove_dir(&temp).unwrap_err());
            busy(std::fs::rename(&temp, dir.0.join("taken")).unwrap_err());
        };
        // While it's empty, when it could be removed otherwise.
        let mut made = Made::default();
        made.folder(&dir.0).unwrap();
        cant_take();
        assert_eq!(made.undo("why".into()), "why");
        assert_eq!(dir.names(), ["a.pdf"]);
        // And at every point of a run.
        let mut asked = 0;
        let made = separate(&src, &Split::EachPage, &mut |_| {
            asked += 1;
            // The first is before there is one.
            if asked > 1 {
                cant_take();
            }
            Continue(())
        });
        assert_eq!(made.unwrap(), dir.0.join("a pages"));
        assert_eq!(dir.names(), ["a pages", "a.pdf"]);
    }

    #[test]
    fn a_folder_left_by_a_crash_is_shown() {
        assert_eq!(["pdf-12.tmp", "pdf-12 3.tmp"].map(made_by), [Some(12); 2]);
        assert_eq!(["pdf-.tmp", "pdf-a.tmp", "pdf-+1.tmp", "pdf-1 a.tmp", "pdf-1", "x pdf-1.tmp", "pdf-99999999999.tmp"].map(made_by), [None; 7]);
        let dir = Folder::new("left-behind");
        let src = dir.file("a.pdf", &two(&[]));
        // `ended` keeps its number from being given to a new process.
        let mut ended = std::process::Command::new("cmd").creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW).args(["/c", "exit"]).spawn().unwrap();
        ended.wait().unwrap();
        let folder = |name: String| {
            let path = dir.0.join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("a 1.pdf"), b"keep").unwrap();
            hide(&open(&path, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, SHARED).unwrap(), true).unwrap();
            assert!(is_hidden(&path));
            path
        };
        let works: [&dyn Fn() -> Result<PathBuf, String>; 3] = [
            &|| combine(std::slice::from_ref(&src), &mut |_| Continue(())),
            &|| separate(&src, &Split::Ranges(vec![(1, 1)]), &mut |_| Continue(())),
            &|| separate(&src, &Split::EachPage, &mut |_| Continue(())),
        ];
        // This process still runs, and the last isn't a name of ours.
        let others = [folder(format!("pdf-{}.tmp", std::process::id())), folder("pdf-notes.tmp".into())];
        for (i, work) in works.iter().enumerate() {
            let stale = [folder(format!("pdf-{}.tmp", ended.id())), folder(format!("pdf-{} 2.tmp", ended.id()))];
            work().unwrap();
            assert!(stale.iter().all(|f| !is_hidden(f)), "{i}");
            assert!(others.iter().all(|f| is_hidden(f)), "{i}");
            for path in stale.iter().chain(&others) {
                assert_eq!(everything(path), BTreeMap::from([(path.join("a 1.pdf"), Some(b"keep".to_vec()))]));
            }
            // One that's in use, as by another PC, is left as it is.
            hide(&open(&stale[0], FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, SHARED).unwrap(), true).unwrap();
            let used = open(&stale[0], DELETE, FILE_SHARE_READ | FILE_SHARE_WRITE).unwrap();
            work().unwrap();
            assert!(is_hidden(&stale[0]), "{i}");
            drop(used);
            stale.iter().for_each(|f| std::fs::remove_dir_all(f).unwrap());
        }
    }

    #[test]
    fn long_paths_and_shares() {
        let text = |p: &str| {
            let w = wide(Path::new(p)).unwrap();
            assert_eq!(w.last(), Some(&0));
            String::from_utf16(&w[..w.len() - 1]).unwrap()
        };
        let long = "a".repeat(250);
        assert_eq!(text(r"C:\a b.pdf"), r"C:\a b.pdf");
        assert_eq!(text(&format!(r"C:\{long}")), format!(r"\\?\C:\{long}"));
        assert_eq!(text(&format!(r"\\pc\share\{long}")), format!(r"\\?\UNC\pc\share\{long}"));
        assert_eq!(text(&format!(r"\\?\C:\{long}")), format!(r"\\?\C:\{long}"));
        // And for real.
        let dir = Folder::new("long-path");
        let deep = dir.0.join("b".repeat(120)).join("c".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        let src = deep.join("a.pdf");
        std::fs::write(&src, two(&[])).unwrap();
        assert_eq!(combine(std::slice::from_ref(&src), &mut |_| Continue(())).unwrap(), deep.join("a combined.pdf"));
        assert_eq!(everything(&separate(&src, &Split::EachPage, &mut |_| Continue(())).unwrap()).len(), 2);
        assert_eq!(everything(&deep).len(), 5);
    }

    /// Windows takes names up to 255 long. The folder's fits, but it's taken,
    /// and the next one doesn't.
    #[test]
    fn a_folder_that_cant_be_named_leaves_nothing() {
        let dir = Folder::new("failed-rename");
        let stem = "a".repeat(249);
        let src = dir.file(&format!("{stem}.pdf"), &two(&[]));
        std::fs::create_dir(dir.0.join(format!("{stem} pages"))).unwrap();
        let before = everything(&dir.0);
        let mut last = 0;
        let result = separate(&src, &Split::EachPage, &mut |p| {
            last = p;
            Continue(())
        });
        assert!(result.is_err());
        assert_eq!(last, 100, "both were written");
        assert!(everything(&dir.0) == before);
    }

    /// Windows takes names up to 255 long, so these can't be written.
    #[test]
    fn a_name_that_cant_be_written_leaves_nothing() {
        let dir = Folder::new("too-long");
        let go = |_: u32| Continue(());
        // "… combined.pdf" is too long.
        let src = dir.file(&format!("{}.pdf", "a".repeat(245)), &two(&[]));
        assert!(combine(std::slice::from_ref(&src), &mut { go }).is_err());
        assert_eq!(everything(&dir.0).len(), 1);
        std::fs::remove_file(src).unwrap();
        // The folder and the first part fit, the second part doesn't.
        let stem = "a".repeat(249);
        let src = dir.file(&format!("{stem}.pdf"), &two(&[]));
        let mut last = 0;
        let result = separate(&src, &Split::Ranges(vec![(1, 1), (1, 2)]), &mut |p| {
            last = p;
            Continue(())
        });
        assert!(result.is_err());
        assert_eq!(last, 50, "the first was written");
        assert_eq!(everything(&dir.0).len(), 1);
    }

    /// The sizes and hashes of what was written before the work could be stopped
    /// (commit b850574). A newer compressor can change them too.
    #[test]
    fn what_isnt_stopped_is_written_as_before() {
        let dir = Folder::new("same-bytes");
        let (a, b) = (dir.file("a.pdf", &two(&[])), dir.file("b.pdf", &two(&[])));
        let go = &mut |_: u32| Continue(());
        combine(&[a.clone(), b.clone()], go).unwrap();
        separate(&a, &Split::EachPage, go).unwrap();
        separate(&a, &Split::Ranges(vec![(1, 2)]), go).unwrap();
        std::fs::remove_file(a).unwrap();
        std::fs::remove_file(b).unwrap();
        let made: Vec<_> = everything(&dir.0)
            .into_iter()
            .filter_map(|(path, bytes)| {
                let bytes = bytes?;
                // FNV-1a.
                let hash = bytes.iter().fold(0xCBF2_9CE4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01B3));
                Some((path.strip_prefix(&dir.0).unwrap().to_string_lossy().replace('\\', "/"), bytes.len(), hash))
            })
            .collect();
        let before = [
            ("a 1-2.pdf", 854, 0x45D3_A863_CA2F_65DF),
            ("a combined.pdf", 1146, 0x6EEE_F5C5_673A_6982),
            ("a pages/a 1.pdf", 756, 0x25C8_0174_390C_75F8),
            ("a pages/a 2.pdf", 720, 0x82F2_CE28_DE02_DD0A),
        ];
        assert_eq!(made, before.map(|(name, len, hash)| (name.to_string(), len, hash)));
    }

    #[test]
    fn separated_page_has_only_what_it_needs() {
        let dir = Folder::new("one");
        let src = dir.file("a.pdf", &two(&[]));
        let made = separate(&src, &Split::Ranges(vec![(1, 1)]), &mut |_| ControlFlow::Continue(())).unwrap();
        assert_eq!(made, dir.0.join("a 1.pdf"));
        let doc = Doc::open(&made).unwrap();
        let p = page(&doc, 0);
        assert_eq!(get(&p, "Rotate").int(), Some(90));
        assert_eq!(doc.entry(&p, "MediaBox").array().unwrap().len(), 4);
        assert!(matches!(doc.entry(&p, "Resources"), Obj::Dict(_)));
        let Obj::Ref(n) = get(&p, "Contents") else { panic!() };
        let (_, Some((a, b))) = doc.load(*n).unwrap() else { panic!() };
        assert_eq!(&doc.b[a..b], b"BT /F 9 Tf (a) Tj ET");
        let text = all_text(&doc);
        assert!(!text.contains("[0 0 50 50]") && !text.contains("/Dest") && !text.contains("GoTo"), "{text}");
        // The other page's part of the field stays behind.
        assert_eq!(text.matches("/Widget").count(), 1);
        assert!(text.contains("/AcroForm") && !text.contains("/Outlines"));
        // Again: a new name, and the same bytes.
        let again = separate(&src, &Split::Ranges(vec![(1, 1)]), &mut |_| ControlFlow::Continue(())).unwrap();
        assert_eq!(again, dir.0.join("a 1 2.pdf"));
        assert_eq!(std::fs::read(made).unwrap(), std::fs::read(again).unwrap());
    }

    #[test]
    fn separated_into_a_folder() {
        let dir = Folder::new("each");
        let src = dir.file("a.pdf", &two(&[]));
        let mut said = Vec::new();
        let made = separate(&src, &Split::EachPage, &mut |p| {
            said.push(p);
            ControlFlow::Continue(())
        }).unwrap();
        assert_eq!(made, dir.0.join("a pages"));
        assert_eq!(Folder(made).names(), ["a 1.pdf", "a 2.pdf"]);
        assert!(said.is_sorted() && said.last() == Some(&100));
        let made = separate(&src, &Split::Ranges(vec![(1, 2), (2, 2), (2, 2)]), &mut |_| ControlFlow::Continue(())).unwrap();
        let both = Doc::open(&made.join("a 1-2.pdf")).unwrap();
        assert_eq!(both.pages.len(), 2);
        assert_eq!(both.bookmarks().len(), 1);
        assert_eq!(all_text(&both).matches("/Dest").count(), 3); // two links and a bookmark
        assert_eq!(Folder(made).names(), ["a 1-2.pdf", "a 2 2.pdf", "a 2.pdf"]);
        assert!(separate(&src, &Split::Ranges(vec![(2, 3)]), &mut |_| ControlFlow::Continue(())).is_err());
        assert_eq!(dir.names(), ["a.pdf"]);
    }

    #[test]
    fn combined() {
        let dir = Folder::new("combine");
        let (a, b) = (dir.file("a.pdf", &two(&[])), dir.file("b é.pdf", &two(&[])));
        let made = combine(&[a.clone(), b.clone(), a.clone()], &mut |_| ControlFlow::Continue(())).unwrap();
        assert_eq!(made, dir.0.join("a combined.pdf"));
        let doc = Doc::open(&made).unwrap();
        assert_eq!(doc.pages.len(), 6);
        let text = all_text(&doc);
        assert_eq!(text.matches("/Helvetica").count(), 3); // one for each file, not page
        assert_eq!(text.matches("/Dest").count(), 3 * 4);
        let marks = doc.bookmarks();
        assert_eq!(marks.iter().map(|m| m.inside.len()).collect::<Vec<_>>(), [1, 1, 1]);
        // Fields with one name would be one field.
        let form = doc.entry(&doc.root(), "AcroForm").dict().unwrap();
        let names: Vec<_> = doc.entry(&form, "Fields").array().unwrap().iter().map(|f| match get(&doc.value_of(f).dict().unwrap(), "T") {
            Obj::Str(s) => unescape(s),
            _ => panic!(),
        }).collect();
        assert_eq!(names, [&b"name"[..], b"name 2", b"name 3"]);
        // One that can't be read leaves nothing behind.
        let bad = dir.file("bad.pdf", b"no");
        assert_eq!(combine(&[a, bad], &mut |_| ControlFlow::Continue(())).unwrap_err(), "bad.pdf: It isn't a PDF");
        assert_eq!(dir.names(), ["a combined.pdf", "a.pdf", "b é.pdf", "bad.pdf"]);
    }

    #[test]
    fn signatures_become_pictures() {
        let dir = Folder::new("signed");
        let b = built(
            &[
                "1 0 obj\n<</Type/Catalog/Pages 2 0 R/AcroForm<</SigFlags 3/Fields[5 0 R 6 0 R 8 0 R]>>>>",
                "2 0 obj\n<</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 9 9]>>",
                "3 0 obj\n<</Type/Page/Annots[5 0 R 7 0 R 8 0 R]>>",
                "4 0 obj\n<</Type/Sig/Contents<00>>>",
                "5 0 obj\n<</Subtype/Widget/FT/Sig/T(a)/V 4 0 R/Rect[0 0 9 9]>>",
                "6 0 obj\n<</FT/Sig/T(b)/V 4 0 R/Kids[7 0 R]>>",
                "7 0 obj\n<</Subtype/Widget/Parent 6 0 R/Rect[0 0 9 9]>>",
                "8 0 obj\n<</Subtype/Widget/FT/Sig/T(c)/Rect[0 0 9 9]>>",
            ],
            "/Root 1 0 R",
        );
        let doc = Doc::open(&combine(&[dir.file("a.pdf", &b)], &mut |_| ControlFlow::Continue(())).unwrap()).unwrap();
        let text = all_text(&doc);
        assert!(text.matches("/Stamp").count() == 2 && text.matches("/Widget").count() == 1 && !text.contains("/V "), "{text}");
        let form = doc.entry(&doc.root(), "AcroForm").dict().unwrap();
        assert_eq!(doc.entry(&form, "Fields").array().unwrap().len(), 1);
    }

    #[test]
    fn hidden_layers_stay_hidden() {
        let dir = Folder::new("layers");
        let b = built(
            &[
                "1 0 obj\n<</Type/Catalog/Pages 2 0 R/OCProperties<</OCGs[5 0 R 6 0 R 7 0 R]/D<</BaseState/OFF/ON[6 0 R]/Order[(x)[5 0 R 7 0 R]6 0 R]>>>>>>",
                "2 0 obj\n<</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 9 9]>>",
                "3 0 obj\n<</Type/Page/Resources<</Properties<</A 5 0 R/B 6 0 R>>>>>>",
                "5 0 obj\n<</Type/OCG/Name(a)>>",
                "6 0 obj\n<</Type/OCG/Name(b)>>",
                "7 0 obj\n<</Type/OCG/Name(c)>>",
            ],
            "/Root 1 0 R",
        );
        let doc = Doc::open(&combine(&[dir.file("a.pdf", &b)], &mut |_| ControlFlow::Continue(())).unwrap()).unwrap();
        let all = doc.entry(&doc.root(), "OCProperties").dict().unwrap();
        assert_eq!(doc.entry(&all, "OCGs").array().unwrap().len(), 2);
        let d = doc.entry(&all, "D").dict().unwrap();
        let hidden = doc.entry(&d, "OFF").array().unwrap();
        assert_eq!(hidden.len(), 1);
        assert_eq!(get(&doc.value_of(&hidden[0]).dict().unwrap(), "Name"), &Obj::Str(b"(a)".to_vec()));
        assert_eq!(doc.entry(&d, "Order").array().unwrap().len(), 3);
    }

    #[test]
    fn broken_and_unusual_files() {
        let good = two(&[]);
        assert_eq!(count(good.clone()), Ok(2));
        assert_eq!(count([b"junk\r\n\r\n", &good[..]].concat()), Ok(2));
        let text = String::from_utf8(good.clone()).unwrap();
        // The places are wrong, or where they're said to be.
        let at = text.rfind("startxref").unwrap();
        assert_eq!(count(format!("{}startxref\n7\n%%EOF", &text[..at]).into()), Ok(2));
        assert_eq!(count(text[..at].into()), Ok(2));
        assert_eq!(count(text.replacen("%PDF-1.4\n", "%PDF-1.4\n%moved\n", 1).into()), Ok(2));
        assert_eq!(count(text.replace("12 0 obj\n20", "12 0 obj\n99").into()), Ok(2));
        // Later parts win.
        let mut more = good.clone();
        let before = text[at + 10..].lines().next().unwrap();
        part(&mut more, &["2 0 obj\n<</Type/Pages/Kids[3 0 R 4 0 R 3 0 R]/Count 3>>"], &format!("/Root 1 0 R/Prev {before}"));
        assert_eq!(count(more.clone()), Ok(3));
        let end = more.len() - 20;
        more.truncate(end);
        assert_eq!(count(more), Ok(2)); // cut short: the last whole one
        // Locked, with nothing else to go by.
        assert_eq!(count(built(&["1 0 obj\n<<>>"], "/Root 1 0 R/Encrypt<</Filter/Standard>>")), Err(LOCKED.into()));
        assert!(count(b"%PDF-1.4".to_vec()).is_err());
        // Groups in one another, and no groups at all.
        let round = ["1 0 obj\n<</Type/Catalog/Pages 2 0 R>>", "2 0 obj\n<</Type/Pages/Kids[2 0 R 3 0 R<</Type/Page>>]>>", "3 0 obj\n<</Type/Page>>"];
        assert_eq!(count(built(&round, "/Root 1 0 R")), Ok(2));
        assert_eq!(count(built(&round[2..], "/Root 1 0 R")), Ok(1));
        // Deeper than the stack would go.
        for deep in ["[", "<</a", "("] {
            assert!(count([b"%PDF-1.4 1 0 obj ", deep.repeat(1_000_000).as_bytes()].concat()).is_err());
        }
    }

    /// Packed objects and places, with a table that only knows some.
    #[test]
    fn packed_and_mixed() {
        let packed = |d: &str, b: &[u8]| {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(b).unwrap();
            let z = z.finish().unwrap();
            [format!("<<{d}/Filter/FlateDecode/Length {}>>stream\r\n", z.len()).as_bytes(), &z, b"\r\nendstream\nendobj\n"].concat()
        };
        let objects = ["<</Type/Catalog/Pages 2 0 R>>", "<</Type/Pages/Kids[3 0 R]/Count 1>>", "<</Type/Page/MediaBox[0 0 9 9]>>"].join(" ");
        let second = objects.find(" <</Type/Pages").unwrap() + 1;
        let third = objects.find(" <</Type/Page/").unwrap() + 1;
        let heads = format!("1 0 2 {second} 3 {third} ");
        let mut b = b"%PDF-1.5\n".to_vec();
        let list = b.len();
        b.extend(b"4 0 obj");
        b.extend(packed(&format!("/Type/ObjStm/N 3/First {}", heads.len()), format!("{heads}{objects}").as_bytes()));
        let places = b.len();
        let rows = [[0, 0, 0, 0], [2, 0, 4, 0], [2, 0, 4, 1], [2, 0, 4, 2], [1, 0, list as u8, 0], [1, (places >> 8) as u8, places as u8, 0]];
        for predictor in [12, 11, 2] {
            let mut coded = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                if predictor > 2 {
                    coded.push(predictor - 10);
                }
                for j in 0..4 {
                    let before = if predictor == 12 { if i > 0 { rows[i - 1][j] } else { 0 } } else if j > 0 { row[j - 1] } else { 0 };
                    coded.push(row[j].wrapping_sub(before));
                }
            }
            let how = if predictor == 2 { "/Colors 1".to_string() } else { String::new() };
            let mut b = b.clone();
            b.extend(b"5 0 obj");
            b.extend(packed(&format!("/Type/XRef/Size 6/W[1 2 1]/Root 1 0 R/DecodeParms<</Predictor {predictor}/Columns 4{how}>>"), &coded));
            let whole = [&b[..], format!("startxref\n{places}\n%%EOF").as_bytes()].concat();
            let mut doc = Doc::read(whole.clone()).unwrap();
            assert_eq!(doc.pages.len(), 1);
            assert!(doc.listed(0), "by its own list");
            // Without the list of places.
            assert_eq!(count(b.clone()), Ok(1));
            // With one for older readers, that points at the packed one.
            let at = b.len();
            b.extend(format!("xref\n0 4\n{}trailer\n<</Root 1 0 R/XRefStm {places}>>\nstartxref\n{at}\n%%EOF", "0000000000 65535 f \n".repeat(4)).bytes());
            let mut doc = Doc::read(b).unwrap();
            assert!(doc.listed(0) && doc.find_pages() == 1 && doc.pages.len() == 1);
        }
    }

    /// How long this thread has been at work. Other programs that keep the PC
    /// busy hardly change it, unlike the time on a clock.
    fn worked() -> Duration {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
        // When it began and ended, and its time in Windows and in the program.
        let mut times = [windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        let [began, ended, kernel, user] = &mut times;
        done(unsafe { GetThreadTimes(GetCurrentThread(), began, ended, kernel, user) }).unwrap();
        // In steps of 100 ns.
        times[2..].iter().map(|t| Duration::from_nanos((u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) * 100)).sum()
    }

    /// Files made to take forever, or all the memory.
    #[test]
    fn hostile_files() {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&vec![b' '; 200 << 20]).unwrap();
        let z = z.finish().unwrap();
        let list = |n: usize| [format!("{n} 0 obj<</Type/ObjStm/N 1/First 5/Filter/FlateDecode/Length {}>>stream\n", z.len()).as_bytes(), &z, b"\nendstream endobj\n"].concat();
        let many = |one: &dyn Fn(usize) -> String, n: usize| (1..n).map(one).collect::<String>().into_bytes();
        let nested = |n: usize| format!("{n} 0 obj<</Type/Pages/Count 9/Kids[{0} 0 R {0} 0 R {0} 0 R]>>endobj\n", n + 1);
        let long = |n: usize| format!("{n} 0 obj<</Type/ObjStm/Length {} 0 R>>stream\n", n + 1);
        let files = [
            many(&|n| format!("{n} 0 obj ( "), 500_000),
            many(&|n| format!("{n} 0 obj << /a [ "), 300_000),
            many(&|_| "1 0 obj (>>stream ".into(), 300_000),
            many(&|_| "<<>>stream ".into(), 1_000_000),
            many(&long, 100_000),
            many(&nested, 100_000),
            [&b"1 0 obj ["[..], &b"0 ".repeat(20_000_000)].concat(),
            [&b"1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj 2 0 obj <</Kids["[..], &b"3 0 R ".repeat(3_000_000), b"]>> endobj 3 0 obj <</Type/Page>> endobj"].concat(),
            (1..40).flat_map(list).collect(),
            [&b"1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj 2 0 obj <</Kids[3 0 R]>> endobj 3 0 obj <</Type/Page>> endobj\nxref\n"[..], &b"0 4294967296 ".repeat(1_000_000), b"startxref\n100"].concat(),
        ];
        for (i, b) in files.iter().enumerate() {
            let (start, before) = (std::time::Instant::now(), worked());
            let said = count([b"%PDF-1.4\n", &b[..]].concat());
            let work = worked() - before;
            println!("{i}: {:.2} s of work in {:.2} s, {said:?}", work.as_secs_f64(), start.elapsed().as_secs_f64());
            assert!(work.as_secs() < 30, "{i}: {work:?}");
        }
    }

    /// Files cut short and with bytes changed: no panic, and no long wait.
    /// PDF_FUZZ can name a list of real ones.
    #[test]
    fn damaged_files() {
        let mut samples = vec![two(&[])];
        let dir = Folder::new("fuzz");
        let packed = combine(&[dir.file("a.pdf", &two(&[])), dir.file("b.pdf", &two(&[]))], &mut |_| ControlFlow::Continue(())).unwrap();
        samples.push(std::fs::read(packed).unwrap());
        if let Ok(list) = std::env::var("PDF_FUZZ") {
            let real = std::fs::read_to_string(list).unwrap();
            samples.extend(real.lines().filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() < 400_000)).take(120).filter_map(|p| std::fs::read(p).ok()));
        }
        let rounds: u64 = std::env::var("PDF_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(150);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let (tried, read, longest) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0), std::sync::Mutex::new(0f64));
        std::thread::scope(|s| {
            for worker in 0..8 {
                let (samples, next, tried, read, longest, dir) = (&samples, &next, &tried, &read, &longest, &dir);
                s.spawn(move || loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(sample) = samples.get(i) else { break };
                    let mut seed = 0x9E37_79B9_7F4A_7C15 ^ (i as u64 + 1);
                    let mut random = move |most: usize| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        (seed % most.max(1) as u64) as usize
                    };
                    for round in 0..rounds {
                        let mut b = sample.clone();
                        match round % 4 {
                            0 => b.truncate(random(b.len())),
                            1 => {
                                let (from, len) = (random(b.len()), random(300));
                                let to = random(b.len());
                                let part: Vec<u8> = b[from..].iter().take(len).copied().collect();
                                b.splice(to..to, part);
                            }
                            // Digits for digits get further in.
                            2 => {
                                for _ in 0..30 {
                                    let at = random(b.len());
                                    if let Some(c) = b[at..].iter_mut().find(|c| c.is_ascii_digit()) {
                                        *c = b'0' + random(10) as u8;
                                    }
                                }
                            }
                            _ => (0..1 + random(60)).for_each(|_| {
                                let at = random(b.len());
                                b[at] = random(256) as u8;
                            }),
                        }
                        let start = std::time::Instant::now();
                        tried.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if let Ok(doc) = Doc::read(b) {
                            read.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let mut out = Out::new(File::create(dir.0.join(format!("{worker}.out"))).unwrap()).unwrap();
                            let all: Vec<usize> = (0..doc.pages.len()).collect();
                            let done = out.add(&doc, &all, Some("t"), &mut |_| ControlFlow::Continue(())).and_then(|()| out.finish());
                            if done.is_ok() {
                                assert_eq!(pages(&dir.0.join(format!("{worker}.out"))), Ok(all.len()));
                            }
                        }
                        let mut l = longest.lock().unwrap();
                        *l = l.max(start.elapsed().as_secs_f64());
                    }
                });
            }
        });
        let longest = longest.into_inner().unwrap();
        println!("{tried:?} damaged, {read:?} read, longest {longest:.2} s");
        assert!(longest < 10.);
    }
}
