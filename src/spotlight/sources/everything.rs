//! Files and folders from Everything, asked directly over its IPC (the
//! WM_COPYDATA protocol its SDK uses), as Flow Launcher does. No es.exe:
//! no process per keystroke, no temp file, and Everything hands back size,
//! date, folder-or-file, run count and which part of the name matched, so
//! nothing has to touch the disk.

use crate::spotlight::item::{Item, Query};
use crate::spotlight::source::{Activation, Source};
use std::cell::RefCell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The view that draws these items.
pub const KIND: &str = "file";
const NAME: &str = "everything";
const TIMEOUT: Duration = Duration::from_secs(5);
/// Everything returns this many candidates, which the ranker then orders;
/// more than the bar shows, so the best names aren't cut by Everything's sort.
/// Sorted by name: on a big index, sorting by date costs Everything ~200 ms
/// more per search (measured), and the ranker reorders anyway.
const CANDIDATES: u32 = 300;
/// Shorter queries aren't sent to Everything.
const MIN_CHARS: usize = 2;

// ---- Everything's IPC (everything_ipc.h) ----
const IPC_CLASSES: [&str; 2] = ["EVERYTHING_TASKBAR_NOTIFICATION", "EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)"];
const COPYDATA_QUERY2W: usize = 18;
const COPYDATA_INC_RUN_COUNTW: usize = 24;
const SEARCH_REGEX: u32 = 0x8;
const REQUEST_FULL_PATH_AND_FILE_NAME: u32 = 0x4;
const REQUEST_SIZE: u32 = 0x10;
const REQUEST_DATE_MODIFIED: u32 = 0x40;
const REQUEST_RUN_COUNT: u32 = 0x400;
const REQUEST_HIGHLIGHTED_FILE_NAME: u32 = 0x2000;
const SORT_NAME_ASCENDING: u32 = 1;
const ITEM_FOLDER: u32 = 0x1;
const ITEM_DRIVE: u32 = 0x2;
/// Our id on replies, so a stray WM_COPYDATA isn't taken for one.
const REPLY_ID: usize = 0x4452_5752;

/// What the view shows about a hit.
pub struct FileHit {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub run_count: u32,
}

/// A row that isn't a file: something to do about Everything itself.
enum Fix {
    Start(PathBuf),
}

pub struct Everything {
    exe: PathBuf,
}

impl Everything {
    /// `exe` is Everything.exe, to start it when it isn't running.
    pub fn new(exe: &str) -> Self {
        Everything { exe: exe.trim().trim_matches('"').into() }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn ipc_window() -> HWND {
    for class in IPC_CLASSES {
        let c = wide(class);
        let h = unsafe { FindWindowW(c.as_ptr(), std::ptr::null()) };
        if !h.is_null() {
            return h;
        }
    }
    std::ptr::null_mut()
}

thread_local! {
    /// The reply to this thread's query, as the bytes Everything sent.
    static REPLY: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn reply_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA {
        let cds = &*(lp as *const COPYDATASTRUCT);
        if cds.dwData == REPLY_ID && !cds.lpData.is_null() {
            let bytes = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize).to_vec();
            REPLY.set(Some(bytes));
            return 1;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// A message-only window for Everything's reply, gone when dropped.
struct ReplyWindow(HWND);

impl ReplyWindow {
    fn new() -> Result<Self, String> {
        static CLASS: OnceLock<Vec<u16>> = OnceLock::new();
        let class = CLASS.get_or_init(|| {
            let name = wide("DrawerEverythingReply");
            unsafe {
                let mut wc: WNDCLASSW = std::mem::zeroed();
                wc.lpfnWndProc = Some(reply_proc);
                wc.hInstance = GetModuleHandleW(std::ptr::null());
                wc.lpszClassName = name.as_ptr();
                RegisterClassW(&wc);
            }
            name
        });
        let h = unsafe { CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null()) };
        if h.is_null() {
            return Err("Could not create a window for Everything's reply".into());
        }
        // When drawer runs as administrator, Windows drops messages from
        // Everything (not elevated) unless the window lets them in.
        unsafe { ChangeWindowMessageFilterEx(h, WM_COPYDATA, MSGFLT_ALLOW, std::ptr::null_mut()) };
        Ok(ReplyWindow(h))
    }
}

impl Drop for ReplyWindow {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

enum Asked {
    Reply(Vec<u8>),
    NotRunning,
}

/// Sends one query and pumps this thread's messages until the reply comes.
///
/// No cancelling once sent: Everything runs a query it was handed whatever
/// we do, and replying to a window we'd already closed holds it up for the
/// next one (seconds, measured), so a replaced query is still waited out.
/// Superseded queries are dropped before they're sent instead.
fn ask(search: &str, regex: bool, sort: u32, max: u32) -> Result<Asked, String> {
    let flags = REQUEST_FULL_PATH_AND_FILE_NAME | REQUEST_SIZE | REQUEST_DATE_MODIFIED | REQUEST_RUN_COUNT | REQUEST_HIGHLIGHTED_FILE_NAME;
    let everything = ipc_window();
    if everything.is_null() {
        return Ok(Asked::NotRunning);
    }
    let reply = ReplyWindow::new()?;
    REPLY.set(None);
    // EVERYTHING_IPC_QUERY2: seven DWORDs, then the search text.
    let mut buf: Vec<u8> = Vec::new();
    for v in [reply.0 as usize as u32, REPLY_ID as u32, if regex { SEARCH_REGEX } else { 0 }, 0, max, flags, sort] {
        buf.extend(v.to_le_bytes());
    }
    for u in wide(search) {
        buf.extend(u.to_le_bytes());
    }
    let cds = COPYDATASTRUCT { dwData: COPYDATA_QUERY2W, cbData: buf.len() as u32, lpData: buf.as_mut_ptr().cast() };
    let mut accepted = 0usize;
    // Takes as long as Everything is busy with an earlier query; it still
    // gets this one if we time out, so wait the whole TIMEOUT, don't resend.
    let sent = unsafe { SendMessageTimeoutW(everything, WM_COPYDATA, reply.0 as WPARAM, &cds as *const _ as LPARAM, SMTO_NORMAL, TIMEOUT.as_millis() as u32, &mut accepted) };
    if sent == 0 {
        let err = unsafe { GetLastError() };
        crate::log!("everything: query not delivered (error {err})");
        if err == ERROR_TIMEOUT {
            return Err("Everything is busy and didn't take the search.".into());
        }
        return Ok(Asked::NotRunning); // gone
    }
    if accepted == 0 {
        return Err("Everything refused the search. Is IPC turned off in its options?".into());
    }
    let start = Instant::now();
    loop {
        if let Some(bytes) = REPLY.take() {
            return Ok(Asked::Reply(bytes));
        }
        if start.elapsed() > TIMEOUT {
            return Err("Everything took too long to answer.".into());
        }
        unsafe {
            MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 15, QS_ALLINPUT);
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// One result, read from an EVERYTHING_IPC_LIST2 reply.
struct Raw {
    path: String,
    is_dir: bool,
    size: Option<u64>,
    modified: Option<SystemTime>,
    run_count: u32,
    highlighted_name: Option<String>,
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u32(&mut self) -> Option<u32> {
        let v = u32::from_le_bytes(self.b.get(self.at..self.at + 4)?.try_into().ok()?);
        self.at += 4;
        Some(v)
    }
    fn u64(&mut self) -> Option<u64> {
        let v = u64::from_le_bytes(self.b.get(self.at..self.at + 8)?.try_into().ok()?);
        self.at += 8;
        Some(v)
    }
    /// A length in UTF-16 units, the text, and its terminating null.
    fn text(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        let bytes = self.b.get(self.at..self.at + n * 2)?;
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        self.at += (n + 1) * 2;
        Some(String::from_utf16_lossy(&units))
    }
}

fn filetime(ft: u64) -> Option<SystemTime> {
    const UNIX_1601: u64 = 116_444_736_000_000_000;
    (ft != 0 && ft != u64::MAX && ft > UNIX_1601).then(|| UNIX_EPOCH + Duration::from_nanos((ft - UNIX_1601) * 100))
}

fn parse(b: &[u8]) -> Option<Vec<Raw>> {
    let mut head = Reader { b, at: 0 };
    let (_total, count, _offset, flags, _sort) = (head.u32()?, head.u32()?, head.u32()?, head.u32()?, head.u32()?);
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let mut entry = Reader { b, at: 20 + i * 8 };
        let (item_flags, data) = (entry.u32()?, entry.u32()?);
        let mut r = Reader { b, at: data as usize };
        let mut raw = Raw { path: String::new(), is_dir: item_flags & (ITEM_FOLDER | ITEM_DRIVE) != 0, size: None, modified: None, run_count: 0, highlighted_name: None };
        // The fields come in the order of their request bits.
        for bit in 0..16 {
            let f = 1u32 << bit;
            if flags & f == 0 {
                continue;
            }
            match f {
                0x1 | 0x2 | 0x8 | 0x200 | 0x4000 | 0x8000 => {
                    r.text()?;
                }
                REQUEST_FULL_PATH_AND_FILE_NAME => raw.path = r.text()?,
                REQUEST_HIGHLIGHTED_FILE_NAME => raw.highlighted_name = Some(r.text()?),
                REQUEST_SIZE => raw.size = Some(r.u64()?).filter(|&n| n != u64::MAX && !raw.is_dir),
                REQUEST_DATE_MODIFIED => raw.modified = filetime(r.u64()?),
                0x20 | 0x80 | 0x800 | 0x1000 => {
                    r.u64()?;
                }
                0x100 => {
                    r.u32()?;
                }
                REQUEST_RUN_COUNT => raw.run_count = r.u32()?,
                _ => return None,
            }
        }
        out.push(raw);
    }
    Some(out)
}

/// Everything marks the matched parts with `*`; `**` is a literal star.
/// Returns the plain name and the byte ranges that were marked.
fn highlights(marked: &str) -> (String, Vec<Range<usize>>) {
    let mut plain = String::with_capacity(marked.len());
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut on = false;
    let mut chars = marked.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '*' {
            if chars.peek() == Some(&'*') {
                chars.next();
            } else {
                on = !on;
                continue;
            }
        }
        let start = plain.len();
        plain.push(c);
        if on {
            match ranges.last_mut() {
                Some(r) if r.end == start => r.end = plain.len(),
                _ => ranges.push(start..plain.len()),
            }
        }
    }
    (plain, ranges)
}

/// A query typed as a path: `C:\foo\` lists C:\foo, `C:\foo\bar` lists
/// what in C:\foo matches "bar". Returns (folder, filter), or None.
fn split_path(text: &str) -> Option<(PathBuf, String)> {
    let t = text.trim();
    let b = t.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return None;
    }
    let i = t.rfind('\\')?;
    let dir = PathBuf::from(&t[..=i]);
    dir.is_dir().then(|| (dir, t[i + 1..].to_string()))
}

/// Lists a folder directly; much faster than asking Everything for
/// `parent:` (which still scans the whole index).
fn list_dir(dir: &Path, filter: &str, cancel: &AtomicBool) -> Result<Vec<Item>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("Can't read {}: {e}", dir.display()))?;
    let mut items = Vec::new();
    for e in entries.flatten() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let hl = if filter.trim().is_empty() {
            Vec::new()
        } else {
            match crate::spotlight::fuzzy::fuzzy(filter, &name) {
                Some(m) => m.ranges,
                None => continue,
            }
        };
        let meta = e.metadata().ok(); // from the directory listing; no extra disk read
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let path = e.path();
        let mut item = Item::new(NAME, KIND, path.display().to_string(), name, dir.display().to_string(), 0, Arc::new(()));
        item.highlights = hl;
        // folders first, then by name (the ranker sees an empty title score
        // when there's no filter)
        item.boost = if is_dir { 10. } else { 0. };
        item.data = Arc::new(FileHit { size: meta.as_ref().filter(|m| m.is_file()).map(|m| m.len()), modified: meta.as_ref().and_then(|m| m.modified().ok()), is_dir, path, run_count: 0 });
        items.push(item);
    }
    items.sort_by_key(|i| i.title.to_lowercase());
    for (rank, it) in items.iter_mut().enumerate() {
        it.source_rank = rank;
    }
    Ok(items)
}

fn boost(path: &str, run_count: u32) -> f32 {
    let p = path.to_lowercase() + "\\";
    // Noisy folders (node_modules, temp...) are the bias's buried folders now.
    let mut b = 0.;
    b -= p.matches('\\').count() as f32 * 0.5; // shallower first
    b + (4. * (1. + run_count as f32).ln()).min(12.) // opened through Everything before
}

/// Everything's latest answers, newest last, to narrow while it works on the
/// next one. That is how its own window feels instant: each keystroke
/// filters what the last one found instead of scanning the whole index.
static RECENT: std::sync::Mutex<std::collections::VecDeque<(String, Vec<Item>)>> = std::sync::Mutex::new(std::collections::VecDeque::new());
const RECENT_MAX: usize = 8;

fn remember(search: &str, items: &[Item]) {
    let mut recent = RECENT.lock().unwrap_or_else(|p| p.into_inner());
    recent.retain(|(s, _)| s != search);
    if recent.len() >= RECENT_MAX {
        recent.pop_front();
    }
    recent.push_back((search.to_string(), items.to_vec()));
}

/// Search terms, if `text` is plain words (Everything ANDs them, each a
/// substring of the name, or of the full path when it has a `\`). None for
/// anything with operators, wildcards or functions, which we don't mimic.
fn plain_terms(text: &str) -> Option<Vec<String>> {
    if text.contains(['"', '|', '!', '<', '>', '*', '?', ':']) {
        return None;
    }
    let terms: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    (!terms.is_empty()).then_some(terms)
}

/// Whether everything matching `new` also matches `old`: each old term is
/// inside some new term. Then `new`'s results are a subset of `old`'s.
fn narrows(old: &[String], new: &[String]) -> bool {
    old.iter().all(|o| new.iter().any(|n| n.contains(o.as_str())))
}

/// The closest earlier answer, filtered down to `text`. Incomplete when that
/// answer was cut at CANDIDATES; Everything's real one replaces it.
fn narrowed(text: &str) -> Option<Vec<Item>> {
    let terms = plain_terms(text)?;
    let recent = RECENT.lock().unwrap_or_else(|p| p.into_inner());
    let (_, items) = recent
        .iter()
        .filter_map(|(s, items)| Some((plain_terms(s)?, items)))
        .filter(|(old, _)| narrows(old, &terms))
        .max_by_key(|(old, _)| old.iter().map(String::len).sum::<usize>())?;
    let keep = |it: &Item| {
        let (name, path) = (it.title.to_lowercase(), it.id.to_lowercase());
        terms.iter().all(|t| if t.contains('\\') { path.contains(t.as_str()) } else { name.contains(t.as_str()) })
    };
    let out: Vec<Item> = items
        .iter()
        .filter(|it| keep(it))
        .enumerate()
        .map(|(rank, it)| {
            let mut it = it.clone();
            it.source_rank = rank;
            it.highlights.clear(); // marks were for the old query; the ranker redoes them
            it
        })
        .collect();
    Some(out)
}

impl Source for Everything {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, query: &Query, cancel: &AtomicBool) -> Result<Vec<Item>, String> {
        let text = query.text.trim();
        if text.is_empty() {
            return Ok(Vec::new());
        }
        // A path lists that folder; `@pattern` = regex, as in Flow Launcher.
        if let Some((dir, filter)) = split_path(text) {
            return list_dir(&dir, &filter, cancel);
        }
        // One letter matches most of a big index: slow for Everything, and
        // the next keystroke replaces it anyway.
        if text.chars().count() < MIN_CHARS {
            return Ok(Vec::new());
        }
        let (search, regex) = match text.strip_prefix('@') {
            Some(re) => (re.to_string(), true),
            None => (text.to_string(), false),
        };
        let sort = SORT_NAME_ASCENDING;
        // One query at a time: Everything 1.4 answers them in turn, so while
        // one runs a newer one just waits here (or gives up if replaced),
        // instead of stale searches piling up in Everything.
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(Vec::new());
            }
            match ONE.try_lock() {
                Ok(g) => break g,
                Err(std::sync::TryLockError::Poisoned(p)) => break p.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        let bytes = match ask(&search, regex, sort, CANDIDATES.max(query.limit as u32 * 6))? {
            Asked::Reply(b) => b,
            Asked::NotRunning => {
                let mut fix = Item::new(NAME, "plain", "everything:start".into(), "Everything isn't running".into(), "Press Enter to start it; the search bar needs it for files and folders".into(), 0, Arc::new(Fix::Start(self.exe.clone())));
                fix.boost = 500.; // above everything else
                return Ok(vec![fix]);
            }
        };
        let raws = parse(&bytes).ok_or("Everything's reply couldn't be read.")?;
        let mut items = Vec::with_capacity(raws.len());
        for (rank, raw) in raws.into_iter().enumerate() {
            let path = PathBuf::from(&raw.path);
            let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw.path.clone());
            let subtitle = path.parent().map(|d| d.display().to_string()).unwrap_or_default();
            let mut item = Item::new(NAME, KIND, raw.path.clone(), title, subtitle, rank, Arc::new(()));
            if let Some((plain, marks)) = raw.highlighted_name.as_deref().map(highlights) {
                if plain == item.title {
                    item.highlights = marks;
                }
            }
            item.boost = boost(&raw.path, raw.run_count);
            item.data = Arc::new(FileHit { path, is_dir: raw.is_dir, size: raw.size, modified: raw.modified, run_count: raw.run_count });
            items.push(item);
        }
        if !regex {
            remember(&search, &items);
        }
        Ok(items)
    }

    fn provisional(&self, query: &Query) -> Option<Vec<Item>> {
        let text = query.text.trim();
        if text.starts_with('@') || text.as_bytes().get(1) == Some(&b':') {
            return None; // regex, or a path (listed from disk, already fast)
        }
        narrowed(text)
    }

    fn activate(&self, item: &Item, how: Activation) -> Result<(), String> {
        if let Some(Fix::Start(exe)) = item.data::<Fix>() {
            if !exe.is_file() {
                return Err(format!("Everything isn't installed at {}. Get it from voidtools.com, or set its path in Settings → Tools.", exe.display()));
            }
            return shell(None, exe, Some("-startup"));
        }
        let hit = item.data::<FileHit>().ok_or("not a file")?;
        let done = match how {
            Activation::Open => shell(None, &hit.path, None),
            Activation::Admin => shell(Some("runas"), &hit.path, None),
            Activation::Reveal => shell(None, Path::new("explorer.exe"), Some(&format!("/select,\"{}\"", hit.path.display()))),
        };
        if done.is_ok() && how != Activation::Reveal {
            inc_run_count(&hit.path);
        }
        done
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        let path = PathBuf::from(id);
        let meta = std::fs::metadata(&path).ok()?;
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| id.to_string());
        let subtitle = path.parent().map(|d| d.display().to_string()).unwrap_or_default();
        let mut item = Item::new(NAME, KIND, id.to_string(), title, subtitle, 0, Arc::new(()));
        item.boost = boost(id, 0);
        let is_dir = meta.is_dir();
        item.data = Arc::new(FileHit { size: (!is_dir).then(|| meta.len()), modified: meta.modified().ok(), is_dir, path, run_count: 0 });
        Some(item)
    }
}

/// Tells Everything a file was opened, so it ranks higher next time.
fn inc_run_count(path: &Path) {
    let everything = ipc_window();
    if everything.is_null() {
        return;
    }
    let mut name = wide(&path.display().to_string());
    let cds = COPYDATASTRUCT { dwData: COPYDATA_INC_RUN_COUNTW, cbData: (name.len() * 2) as u32, lpData: name.as_mut_ptr().cast() };
    let mut r = 0usize;
    unsafe { SendMessageTimeoutW(everything, WM_COPYDATA, 0, &cds as *const _ as LPARAM, SMTO_NORMAL, 500, &mut r) };
}

/// Everything's run count for a file (for tests).
#[cfg(test)]
fn run_count(path: &Path) -> usize {
    const COPYDATA_GET_RUN_COUNTW: usize = 20;
    let mut name = wide(&path.display().to_string());
    let cds = COPYDATASTRUCT { dwData: COPYDATA_GET_RUN_COUNTW, cbData: (name.len() * 2) as u32, lpData: name.as_mut_ptr().cast() };
    let mut r = 0usize;
    unsafe { SendMessageTimeoutW(ipc_window(), WM_COPYDATA, 0, &cds as *const _ as LPARAM, SMTO_NORMAL, 500, &mut r) };
    r
}

/// Opens a file or folder the way double-clicking it in Explorer would
/// (`verb` "runas" = as administrator).
fn shell(verb: Option<&str>, file: &Path, args: Option<&str>) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let f = wide(&file.display().to_string());
    let dir = wide(&file.parent().map(|d| d.display().to_string()).unwrap_or_default());
    let v = verb.map(wide);
    let a = args.map(wide);
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            v.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
            f.as_ptr(),
            a.as_ref().map_or(std::ptr::null(), |a| a.as_ptr()),
            dir.as_ptr(),
            SW_SHOWNORMAL,
        )
    };
    match r as isize {
        n if n > 32 => Ok(()),
        5 if verb == Some("runas") => Ok(()), // the user said no to UAC
        n => Err(format!("Could not open {} (error {n})", file.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_marks() {
        let (plain, r) = highlights("my *rep*ort **x*.txt*");
        assert_eq!(plain, "my report *x.txt");
        assert_eq!(r, vec![3..6, 12..16]);
    }

    #[test]
    fn narrowing() {
        let t = |s: &str| plain_terms(s).unwrap();
        assert!(narrows(&t("dr"), &t("drawer")));
        assert!(narrows(&t("draw"), &t("src drawer")));
        assert!(!narrows(&t("drawer"), &t("draw")));
        assert_eq!(plain_terms("ext:pdf"), None);
        let file = |p: &str| {
            let path = PathBuf::from(p);
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            Item::new(NAME, KIND, p.into(), name, String::new(), 0, Arc::new(()))
        };
        remember("zqxnarrowtest", &[file(r"C:\a\zqxnarrowtest-one.txt"), file(r"C:\src\zqxnarrowtest-two.rs"), file(r"C:\b\zqxnarrowtest-three.txt")]);
        let got: Vec<String> = narrowed("zqxnarrowtest-t").unwrap().into_iter().map(|i| i.title).collect();
        assert_eq!(got, ["zqxnarrowtest-two.rs", "zqxnarrowtest-three.txt"]);
        let got: Vec<String> = narrowed(r"zqxnarrowtest src\").unwrap().into_iter().map(|i| i.title).collect();
        assert_eq!(got, ["zqxnarrowtest-two.rs"]);
        assert!(narrowed("unrelatedzz").is_none());
    }

    #[test]
    fn path_queries() {
        assert_eq!(split_path(r"C:\Windows\"), Some((r"C:\Windows\".into(), String::new())));
        assert_eq!(split_path(r"C:\Windows\notep"), Some((r"C:\Windows\".into(), "notep".into())));
        assert_eq!(split_path(r"C:\"), Some((r"C:\".into(), String::new())));
        assert_eq!(split_path("report"), None);
        assert_eq!(split_path(r"C:\no-such-dir-here\x"), None);
        let found = list_dir(Path::new(r"C:\Windows"), "notep", &AtomicBool::new(false)).unwrap();
        assert!(found.iter().any(|i| i.title.eq_ignore_ascii_case("notepad.exe")));
    }

    /// Typing fast: a search per keystroke on its own thread, each one
    /// cancelling the last, as the bar does.
    #[test]
    #[ignore]
    fn everything_typing() {
        let src = Arc::new(Everything::new(r"C:\Program Files\Everything\Everything.exe"));
        let word = "invoice";
        let mut prev: Option<Arc<AtomicBool>> = None;
        let mut handles = vec![];
        for n in 1..=word.len() {
            if let Some(c) = prev.take() { c.store(true, Ordering::Relaxed); }
            let cancel = Arc::new(AtomicBool::new(false));
            prev = Some(cancel.clone());
            let (src, q) = (src.clone(), word[..n].to_string());
            handles.push(std::thread::spawn(move || {
                let t = Instant::now();
                let r = src.search(&Query { text: q.clone(), limit: 50 }, &cancel).map(|v| v.len());
                println!("{q:?} -> {r:?} in {:?} (cancelled={})", t.elapsed(), cancel.load(Ordering::Relaxed));
                r
            }));
            std::thread::sleep(Duration::from_millis(70));
        }
        let last = handles.pop().unwrap().join().unwrap();
        for h in handles { let _ = h.join(); }
        assert!(last.unwrap() > 0);
    }

    /// Against the running Everything: cargo test everything_live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn everything_live() {
        let src = Everything::new(r"C:\Program Files\Everything\Everything.exe");
        let cancel = AtomicBool::new(false);
        for q in ["notepad.exe", "notepad.exe", "notepad.exe", "drawer", "invoice", r"C:\Windows\", "@^cargo\\.toml$"] {
            let t = Instant::now();
            let items = src.search(&Query { text: q.into(), limit: 50 }, &cancel).unwrap();
            println!("{q:?}: {} items in {:?}", items.len(), t.elapsed());
            for it in items.iter().take(4) {
                let h = it.data::<FileHit>().unwrap();
                println!("   {} | {} | dir={} size={:?} mod={:?} runs={} hl={:?}", it.title, it.subtitle, h.is_dir, h.size, h.modified.is_some(), h.run_count, it.highlights);
            }
            assert!(!items.is_empty(), "{q}");
        }
        // run count round trip on a scratch file
        let f = std::env::temp_dir().join("drawer-runcount-test.txt");
        std::fs::write(&f, "x").unwrap();
        std::thread::sleep(Duration::from_millis(1500)); // let Everything index it
        let before = run_count(&f);
        inc_run_count(&f);
        let after = run_count(&f);
        println!("run count {before} -> {after}");
        let _ = std::fs::remove_file(&f);
        assert_eq!(after, before + 1);
    }
}


