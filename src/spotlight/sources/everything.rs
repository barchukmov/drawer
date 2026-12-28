//! Files and folders from Everything, asked directly over its IPC (the
//! WM_COPYDATA protocol its SDK uses), as Flow Launcher does. No es.exe:
//! no process per keystroke, no temp file, and Everything hands back size,
//! date, folder-or-file, run count and which part of the name matched, so
//! nothing has to touch the disk.

use crate::platform::shell::{self, LaunchOutcome};
use crate::platform::wide;
use crate::base::notices::Problem;
use crate::core::commands::{after_launch, Act, After, Meta, Offer};
use crate::core::content::size_text;
use crate::core::refs::Place;
use crate::core::registry::Registry;
use crate::programs::EVERYTHING;
use crate::search::item::{Evidence, Icon, Item, Kinds, Query};
use crate::search::source::{elevates, only_opens, opens, Activation, Answer as Found, Preview, Source, Unanswered};
use crate::spotlight::links::{self, Read};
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

pub const NAME: &str = "everything";
const TIMEOUT: Duration = Duration::from_secs(5);
/// Everything returns this many candidates, newest first, which the ranker
/// then orders; more than the bar shows. Newest first so that when a search
/// matches more than this, the recently changed files are the ones kept.
/// It costs Everything ~200 ms more than name order on a big index
/// (measured), so `first` has something to show meanwhile.
const CANDIDATES: u32 = 300;
/// Shorter queries aren't sent to Everything.
const MIN_CHARS: usize = 2;

// ---- Everything's IPC (everything_ipc.h) ----
const IPC_CLASSES: [&str; 2] = ["EVERYTHING_TASKBAR_NOTIFICATION", "EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)"];
/// Its search windows.
const WINDOW_CLASSES: [&str; 2] = ["EVERYTHING", "EVERYTHING_(1.5a)"];
const COPYDATA_QUERY2W: usize = 18;
const COPYDATA_INC_RUN_COUNTW: usize = 24;
const SEARCH_REGEX: u32 = 0x8;
const SEARCH_MATCH_DIACRITICS: u32 = 0x10;
const REQUEST_FULL_PATH_AND_FILE_NAME: u32 = 0x4;
const REQUEST_SIZE: u32 = 0x10;
const REQUEST_DATE_MODIFIED: u32 = 0x40;
const REQUEST_RUN_COUNT: u32 = 0x400;
const REQUEST_HIGHLIGHTED_FILE_NAME: u32 = 0x2000;
const SORT_DATE_MODIFIED_DESCENDING: u32 = 14;
const ITEM_FOLDER: u32 = 0x1;
const ITEM_DRIVE: u32 = 0x2;
/// Our id on replies, so a stray WM_COPYDATA isn't taken for one.
const REPLY_ID: usize = 0x4452_5752;

/// One file or folder, as it was when it was found.
struct FileHit {
    path: PathBuf,
    is_dir: bool,
    size: Option<u64>,
    modified: Option<SystemTime>,
}

/// `id`: its path, unless that's from before it moved.
fn item(id: String, title: String, subtitle: String, hit: FileHit) -> Item {
    let mut it = Item::new(NAME, id, title, subtitle, 0, Arc::new(()));
    it.icon = Some(Icon::File { path: hit.path.clone(), is_dir: hit.is_dir, modified: hit.modified });
    it.detail = hit.size.map(size_text).unwrap_or_default();
    it.data = Arc::new(hit);
    it
}

/// One that's nowhere, by its name.
#[cfg(test)]
pub(crate) fn sample(path: &str, is_dir: bool) -> Item {
    let title = Path::new(path).file_name().unwrap().to_string_lossy().into_owned();
    item(path.into(), title, String::new(), FileHit { path: path.into(), is_dir, size: None, modified: None })
}

/// Below a file's name: its folder. Not for what's in the Start menu, which
/// is an app to whoever looks for it.
fn folder_line(path: &Path) -> String {
    let folder = path.parent().map(|d| d.display().to_string()).unwrap_or_default();
    if folder.to_lowercase().contains(r"\microsoft\windows\start menu") { String::new() } else { folder }
}

/// Whether a path is the Everything program: the one in Settings, or one
/// with its name (a saved item may have the path from before it was changed).
pub fn is_everything(path: &Path, configured: &str) -> bool {
    let named = path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Everything.exe") || n.eq_ignore_ascii_case("Everything64.exe"));
    named || path.as_os_str().eq_ignore_ascii_case(configured.trim().trim_matches('"'))
}

/// Brings up a search window Everything already has. False without one: it
/// isn't running, or only in the notification area, and starting it (again)
/// opens one.
fn focus_window() -> bool {
    let open = WINDOW_CLASSES.iter().find_map(|c| crate::platform::window::windows_of_class(c, true).first().copied());
    if let Some(h) = open {
        crate::platform::window::activate(h);
    }
    open.is_some()
}

pub struct Everything<'a> {
    exe: PathBuf,
    commands: &'a Registry,
    /// How an internet shortcut is read, to copy its address.
    read: Read,
}

impl<'a> Everything<'a> {
    /// `exe` is Everything.exe, to start it when it isn't running.
    pub fn new(exe: &str, commands: &'a Registry) -> Self {
        Everything { exe: exe.trim().trim_matches('"').into(), commands, read: links::from_disk }
    }

    #[cfg(test)]
    pub(crate) fn reading(self, read: Read) -> Self {
        Everything { read, ..self }
    }
}

/// How it can be opened. None: it isn't one of ours.
fn ways(item: &Item) -> Vec<Activation> {
    match item.data::<FileHit>() {
        Some(hit) if !hit.is_dir && elevates(&hit.path.to_string_lossy()) => vec![Activation::Open, Activation::Reveal, Activation::Admin],
        Some(_) => vec![Activation::Open, Activation::Reveal],
        None => Vec::new(),
    }
}

/// `exe`: Everything's.
fn launch(exe: &Path, item: &Item, how: Activation) -> LaunchOutcome {
    if !ways(item).contains(&how) {
        if let Err(e) = only_opens(how) {
            return LaunchOutcome::Failed(e);
        }
    }
    let Some(hit) = item.data::<FileHit>() else { return LaunchOutcome::Failed("not a file".into()) };
    let done = match how {
        Activation::Open if is_everything(&hit.path, &exe.to_string_lossy()) && focus_window() => LaunchOutcome::Opened,
        Activation::Open => shell::open_file(None, &hit.path, None),
        Activation::Admin => shell::open_file(Some("runas"), &hit.path, None),
        Activation::Reveal => shell::reveal(&hit.path),
    };
    count_open(&done, how, || inc_run_count(&hit.path));
    done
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
fn ask(search: &str, search_flags: u32, sort: u32, max: u32) -> Result<Asked, String> {
    #[cfg(test)]
    ASKED.fetch_add(1, Ordering::Relaxed);
    let fields = REQUEST_FULL_PATH_AND_FILE_NAME | REQUEST_SIZE | REQUEST_DATE_MODIFIED | REQUEST_RUN_COUNT | REQUEST_HIGHLIGHTED_FILE_NAME;
    exchange(COPYDATA_QUERY2W, |reply| {
        // EVERYTHING_IPC_QUERY2: seven DWORDs, then the search text.
        let mut buf: Vec<u8> = Vec::new();
        for v in [reply, REPLY_ID as u32, search_flags, 0, max, fields, sort] {
            buf.extend(v.to_le_bytes());
        }
        for u in wide(search) {
            buf.extend(u.to_le_bytes());
        }
        buf
    })
}

/// Queries sent (for tests).
#[cfg(test)]
static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Hands Everything one request (`build` gets our reply window) and waits
/// for its answer.
fn exchange(kind: usize, build: impl FnOnce(u32) -> Vec<u8>) -> Result<Asked, String> {
    let everything = ipc_window();
    if everything.is_null() {
        return Ok(Asked::NotRunning);
    }
    let reply = ReplyWindow::new()?;
    REPLY.set(None);
    let mut buf = build(reply.0 as usize as u32);
    let cds = COPYDATASTRUCT { dwData: kind, cbData: buf.len() as u32, lpData: buf.as_mut_ptr().cast() };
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

/// The results, and how many matched in all.
fn parse(b: &[u8]) -> Option<(Vec<Raw>, u32)> {
    let mut head = Reader { b, at: 0 };
    let (total, count, _offset, flags, _sort) = (head.u32()?, head.u32()?, head.u32()?, head.u32()?, head.u32()?);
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
    Some((out, total))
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
/// `parent:` (which still scans the whole index). At most `most`.
fn list_dir(dir: &Path, filter: &str, most: usize, cancel: &AtomicBool) -> Result<Vec<Item>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("Can't read {}: {e}", dir.display()))?;
    let mut found = Vec::new();
    for e in entries.flatten() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let (score, marks) = if filter.trim().is_empty() {
            (0., Vec::new())
        } else {
            match crate::spotlight::fuzzy::fuzzy(filter, &name) {
                Some(m) => (m.score, m.ranges),
                None => continue,
            }
        };
        let meta = e.metadata().ok(); // from the directory listing; no extra disk read
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let path = e.path();
        let hit = FileHit { size: meta.as_ref().filter(|m| m.is_file()).map(|m| m.len()), modified: meta.as_ref().and_then(|m| m.modified().ok()), is_dir, path: path.clone() };
        let mut item = item(path.display().to_string(), name, dir.display().to_string(), hit);
        item.evidence = Evidence::marked(marks);
        // folders first, then newest first (the ranker sees an empty title
        // score when there's no filter)
        item.boost = if is_dir { 10. } else { 0. };
        found.push((score, item));
    }
    Ok(at_most(found, most))
}

/// Newest first. If there are more, those that match best, or else the newest;
/// folders among them, as they come first, but never only those: as many files
/// if there are.
fn at_most(mut found: Vec<(f32, Item)>, most: usize) -> Vec<Item> {
    let modified = |i: &Item| i.data::<FileHit>().and_then(|h| h.modified);
    found.sort_by(|(a, x), (b, y)| b.total_cmp(a).then_with(|| modified(y).cmp(&modified(x))));
    let (mut items, mut files): (Vec<Item>, Vec<Item>) = found.into_iter().map(|(_, i)| i).partition(|i| i.data::<FileHit>().is_some_and(|h| h.is_dir));
    items.truncate((most / 2).max(most.saturating_sub(files.len())));
    files.truncate(most - items.len());
    items.append(&mut files);
    items.sort_by_key(|i| std::cmp::Reverse(modified(i)));
    for (rank, it) in items.iter_mut().enumerate() {
        it.source_rank = rank;
    }
    items
}

fn boost(path: &str, run_count: u32) -> f32 {
    let p = path.to_lowercase() + "\\";
    // Noisy folders (node_modules, temp...) are the bias's buried folders now.
    let mut b = 0.;
    b -= p.matches('\\').count() as f32 * 0.5; // shallower first
    b + (4. * (1. + run_count as f32).ln()).min(12.) // opened through Everything before
}

/// One of Everything's answers, kept to narrow down.
struct Answer {
    search: String,
    items: Vec<Item>,
    /// Everything returned every match (fewer than it was allowed to), so a
    /// narrower search's matches are all in `items`.
    complete: bool,
    at: Instant,
}

/// Everything's latest answers, newest last, to narrow while it works on the
/// next one. That is how its own window feels instant: each keystroke
/// filters what the last one found instead of scanning the whole index.
static RECENT: std::sync::Mutex<std::collections::VecDeque<Answer>> = std::sync::Mutex::new(std::collections::VecDeque::new());
const RECENT_MAX: usize = 8;
/// How long a complete answer stands in for asking Everything again: files
/// made since won't show, but a query is typed in a few seconds.
const FRESH: Duration = Duration::from_secs(10);

fn remember(search: &str, items: &[Item], complete: bool) {
    let mut recent = RECENT.lock().unwrap_or_else(|p| p.into_inner());
    recent.retain(|a| a.search != search);
    if recent.len() >= RECENT_MAX {
        recent.pop_front();
    }
    recent.push_back(Answer { search: search.to_string(), items: items.to_vec(), complete, at: Instant::now() });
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

/// Narrowed down from an earlier answer.
struct Narrowed {
    items: Vec<Item>,
    /// Exactly Everything's answer: what the bar may show as final.
    exact: bool,
}

/// The closest earlier answer, filtered down to `text`. Exact when that
/// answer was complete, fresh, and our filter surely agrees with
/// Everything's (ASCII search; nothing dropped that a looser reading
/// would keep); otherwise Everything's real answer replaces it.
fn narrowed(text: &str) -> Option<Narrowed> {
    let terms = plain_terms(text)?;
    let recent = RECENT.lock().unwrap_or_else(|p| p.into_inner());
    let usable = |a: &Answer| a.complete && a.at.elapsed() < FRESH;
    // A usable answer over a closer one: it can stand in for Everything.
    let (old, a) = recent
        .iter()
        .filter_map(|a| Some((plain_terms(&a.search)?, a)))
        .filter(|(old, _)| narrows(old, &terms))
        .max_by_key(|(old, a)| (usable(a), old.iter().map(String::len).sum::<usize>()))?;
    let ascii = text.is_ascii() && !text.contains('/');
    // The same search again is asked anew: whoever repeats it may be
    // looking for a file made since. Only narrower ones are answered here.
    let mut exact = usable(a) && ascii && old != terms;
    let has_path = terms.iter().any(|t| t.contains('\\'));
    let mut out = Vec::new();
    for it in &a.items {
        let (name, path) = (it.title.to_lowercase(), it.id.to_lowercase());
        if terms.iter().all(|t| if t.contains('\\') { path.contains(t.as_str()) } else { name.contains(t.as_str()) }) {
            let mut it = it.clone();
            it.source_rank = out.len();
            // Everything's marks were for the old query.
            it.evidence = Evidence::marked(if ascii { marks(&it.title, &terms) } else { Vec::new() });
            out.push(it);
        } else if exact {
            // Everything folds case beyond ASCII (and accents, for searches
            // that have them), and may match every term against the path
            // once one has a `\`.
            let looser = has_path && terms.iter().all(|t| path.contains(t.as_str()));
            let folded = if has_path { !it.id.is_ascii() } else { !it.title.is_ascii() };
            if looser || folded {
                exact = false;
            }
        }
    }
    Some(Narrowed { items: out, exact })
}

/// Where each plain term first appears in `name`, as Everything marks it.
/// Empty if none do, so the ranker marks its own.
fn marks(name: &str, terms: &[String]) -> Vec<Range<usize>> {
    let lower = name.to_ascii_lowercase(); // same byte offsets as `name`
    let mut out: Vec<Range<usize>> = terms.iter().filter(|t| !t.contains('\\')).filter_map(|t| lower.find(t.as_str()).map(|i| i..i + t.len())).collect();
    out.sort_by_key(|r| r.start);
    out.dedup_by(|b, a| {
        if b.start <= a.end {
            a.end = a.end.max(b.end);
            true
        } else {
            false
        }
    });
    out
}

/// Waits for this query's turn. One at a time: Everything 1.4 answers them in
/// turn, so while one runs a newer one just waits here (or gives up if
/// replaced: None), instead of stale searches piling up in Everything.
fn turn(cancel: &AtomicBool) -> Option<std::sync::MutexGuard<'static, ()>> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        match ONE.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// The newest files with this extension (for tests).
#[cfg(test)]
pub(crate) fn newest(ext: &str, n: u32) -> Vec<PathBuf> {
    let Ok(Asked::Reply(b)) = ask(&format!("ext:{ext} size:>1kb !\"$Recycle.Bin\""), 0, SORT_DATE_MODIFIED_DESCENDING, n) else { return Vec::new() };
    read(&b).map(|(items, _)| items.into_iter().map(|i| i.id.into()).collect()).unwrap_or_default()
}

/// How Everything is asked for files of these kinds.
fn files_like(kinds: &Kinds, text: &str) -> String {
    let mut s = format!("ext:{} !\"\\$Recycle.Bin\\\" !\"\\AppData\\\"", kinds.extensions().join(";"));
    match text.trim() {
        // What programs keep for themselves isn't what one looks for.
        "" => s += " !\"\\Program Files\" !\"\\ProgramData\\\" !\"C:\\Windows\\\" !\"\\node_modules\\\" !\"\\.\"",
        text => s += &format!(" <{text}>"),
    }
    s
}

/// The items in a reply, and how many matched in all.
fn read(bytes: &[u8]) -> Result<(Vec<Item>, u32), String> {
    let (raws, total) = parse(&bytes).ok_or("Everything's reply couldn't be read.")?;
    let mut items = Vec::with_capacity(raws.len());
    for (rank, raw) in raws.into_iter().enumerate() {
        let path = PathBuf::from(&raw.path);
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw.path.clone());
        let subtitle = folder_line(&path);
        let mut item = item(raw.path.clone(), title, subtitle, FileHit { path, is_dir: raw.is_dir, size: raw.size, modified: raw.modified });
        item.source_rank = rank;
        if let Some((plain, marks)) = raw.highlighted_name.as_deref().map(highlights) {
            if plain == item.title {
                item.evidence = Evidence::marked(marks);
            }
        }
        item.boost = boost(&raw.path, raw.run_count);
        items.push(item);
    }
    Ok((items, total))
}

impl Source for Everything<'_> {
    fn name(&self) -> &str {
        NAME
    }

    fn search(&self, query: &Query, cancel: &AtomicBool) -> Found {
        let text = query.text.trim();
        if text.is_empty() {
            return Ok(Vec::new());
        }
        // A path lists that folder; `@pattern` = regex, as in Flow Launcher.
        if let Some((dir, filter)) = split_path(text) {
            return Ok(list_dir(&dir, &filter, query.candidates, cancel)?);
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
        let sort = SORT_DATE_MODIFIED_DESCENDING;
        // An earlier complete answer already holds every match: no need to
        // ask Everything at all (~200 ms saved per keystroke).
        let ask_always = cfg!(test) && std::env::var_os("DRAWER_ASK_ALWAYS").is_some();
        let exact = || narrowed(text).filter(|n| !regex && !ask_always && n.exact).map(|n| n.items);
        if let Some(items) = exact() {
            return Ok(items);
        }
        let Some(_turn) = turn(cancel) else { return Ok(Vec::new()) };
        // The query we waited on may have been complete and broader.
        if let Some(items) = exact() {
            return Ok(items);
        }
        // Accents fold ("cafe" finds "café"). Matching them exactly would
        // halve Everything's time (~190 -> ~100 ms, measured), but miss those.
        let flags = if regex { SEARCH_REGEX } else { 0 };
        let bytes = match ask(&search, flags, sort, CANDIDATES.max(query.candidates as u32))? {
            Asked::Reply(b) => b,
            Asked::NotRunning => return Err(not_running(&self.exe)),
        };
        let (items, total) = read(&bytes)?;
        if !regex {
            remember(&search, &items, items.len() as u32 >= total);
        }
        Ok(items)
    }

    fn provisional(&self, query: &Query) -> Option<Vec<Item>> {
        let text = query.text.trim();
        if text.starts_with('@') || text.as_bytes().get(1) == Some(&b':') {
            return None; // regex, or a path (listed from disk, already fast)
        }
        narrowed(text).map(|n| n.items)
    }

    /// Names that start with the query, accents as typed: ~190 ms, where the
    /// whole search takes ~560 (`everything_first`). Everything sends each
    /// answer in one piece, so asking twice is the only way to have something
    /// sooner. Newest first like the whole search: name order takes half the
    /// time, but put old files on top that the newest then had to push down.
    fn first(&self, query: &Query, cancel: &AtomicBool) -> Option<Vec<Item>> {
        let text = query.text.trim();
        let terms = plain_terms(text)?;
        if text.chars().count() < MIN_CHARS || text.starts_with('@') || text.contains(['\\', '/']) || terms.is_empty() {
            return None;
        }
        let known = || narrowed(text).is_some_and(|n| n.exact); // `search` is instant
        if known() {
            return None;
        }
        let _turn = turn(cancel)?;
        if known() {
            return None;
        }
        // A failure is `search`'s to report.
        let Ok(Asked::Reply(bytes)) = ask(&format!("startwith:{text}"), SEARCH_MATCH_DIACRITICS, SORT_DATE_MODIFIED_DESCENDING, CANDIDATES) else { return None };
        let (items, _) = read(&bytes).ok()?;
        remember(text, &items, false); // to narrow down for the next keystroke
        Some(items)
    }

    fn quick(&self) -> bool {
        false
    }

    fn browse(&self, query: &Query, kinds: &Kinds, cancel: &AtomicBool) -> Option<Found> {
        let _turn = turn(cancel)?;
        let answer = ask(&files_like(kinds, &query.text), 0, SORT_DATE_MODIFIED_DESCENDING, query.candidates as u32);
        Some(answer.map_err(Unanswered::from).and_then(|answer| match answer {
            Asked::Reply(bytes) => Ok(read(&bytes)?.0),
            Asked::NotRunning => Err(not_running(&self.exe)),
        }))
    }

    fn activate(&self, item: &Item, how: Activation) -> LaunchOutcome {
        launch(&self.exe, item, how)
    }

    fn offers(&self, item: &Item, _query: &str) -> Option<Vec<Offer>> {
        let open = |how| {
            let (exe, item) = (self.exe.clone(), item.clone());
            Act::Work(Arc::new(move || after_launch(launch(&exe, &item, how))))
        };
        let url = item.data::<FileHit>().filter(|h| !h.is_dir).and_then(|h| links::copy_in(self.commands, &h.path, &item.title, self.read));
        Some(opens(self.commands, &ways(item), open).into_iter().chain(url).collect())
    }

    fn files(&self, item: &Item) -> Vec<PathBuf> {
        item.data::<FileHit>().map(|h| h.path.clone()).into_iter().collect()
    }

    fn preview(&self, item: &Item) -> Option<Preview> {
        let FileHit { path, is_dir, size, modified } = item.data()?;
        Some(Preview { path: path.clone(), is_dir: *is_dir, modified: *modified, size: *size })
    }

    fn resolve(&self, id: &str) -> Option<Item> {
        let mut path = PathBuf::from(id);
        if is_everything(&path, &self.exe.to_string_lossy()) && !path.is_file() {
            path = self.exe.clone(); // it moved, and Settings knows where to
        }
        let meta = std::fs::metadata(&path).ok()?;
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| id.to_string());
        let subtitle = folder_line(&path);
        let is_dir = meta.is_dir();
        let mut item = item(id.to_string(), title, subtitle, FileHit { size: (!is_dir).then(|| meta.len()), modified: meta.modified().ok(), is_dir, path });
        item.boost = boost(id, 0);
        Some(item)
    }

    /// Everything itself: Settings has a place for where it is.
    fn missing(&self, id: &str) -> Option<Problem> {
        is_everything(id.as_ref(), &self.exe.to_string_lossy()).then(|| EVERYTHING.locate().err())?
    }
}

const NOT_RUNNING: &str = "Everything isn't running, so files and folders can't be found";

fn not_running(exe: &Path) -> Unanswered {
    let meta = Meta {
        id: "everything:start".into(),
        title: "Start Everything".into(),
        subtitle: "The search needs it for files and folders".into(),
        keywords: String::new(),
        icon: "play".into(),
        default_key: None,
        place: Place::Search,
    };
    let exe = exe.to_path_buf();
    let act = Act::Work(Arc::new(move || start(&exe, || EVERYTHING.locate(), |exe| shell::open_file(None, exe, Some("-startup")), wait_until_up)));
    Unanswered { text: NOT_RUNNING.into(), fix: Some(Offer { meta: Arc::new(meta), label: None, act }) }
}

/// Starts it, for a launch thread. `up`: waits until it can answer.
fn start(exe: &Path, locate: impl FnOnce() -> Result<PathBuf, Problem>, open: impl FnOnce(&Path) -> LaunchOutcome, up: impl FnOnce()) -> Result<After, Problem> {
    let exe = if exe.is_file() { exe.to_path_buf() } else { locate()? };
    Ok(match after_launch(open(&exe))? {
        After::Opened => {
            up();
            After::Changed
        }
        other => other,
    })
}

/// It reads its index first, and finds nothing until it has. If it takes longer
/// than this, the search says again that it isn't there.
fn wait_until_up() {
    let begun = Instant::now();
    while begun.elapsed() < Duration::from_secs(10) && !is_up() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn is_up() -> bool {
    const IS_DB_LOADED: WPARAM = 401;
    let everything = ipc_window();
    let mut loaded = 0usize;
    !everything.is_null() && unsafe { SendMessageTimeoutW(everything, WM_USER, IS_DB_LOADED, 0, SMTO_NORMAL, 500, &mut loaded) } != 0 && loaded != 0
}

/// Tells Everything a file was opened, so it ranks higher next time.
fn inc_run_count(path: &Path) {
    let everything = ipc_window();
    if everything.is_null() {
        return;
    }
    let mut name = wide(path);
    let cds = COPYDATASTRUCT { dwData: COPYDATA_INC_RUN_COUNTW, cbData: (name.len() * 2) as u32, lpData: name.as_mut_ptr().cast() };
    let mut r = 0usize;
    unsafe { SendMessageTimeoutW(everything, WM_COPYDATA, 0, &cds as *const _ as LPARAM, SMTO_NORMAL, 500, &mut r) };
}

/// Everything's run count for a file (for tests).
#[cfg(test)]
fn run_count(path: &Path) -> usize {
    const COPYDATA_GET_RUN_COUNTW: usize = 20;
    let mut name = wide(path);
    let cds = COPYDATASTRUCT { dwData: COPYDATA_GET_RUN_COUNTW, cbData: (name.len() * 2) as u32, lpData: name.as_mut_ptr().cast() };
    let mut r = 0usize;
    unsafe { SendMessageTimeoutW(ipc_window(), WM_COPYDATA, 0, &cds as *const _ as LPARAM, SMTO_NORMAL, 500, &mut r) };
    r
}

fn count_open(outcome: &LaunchOutcome, how: Activation, increment: impl FnOnce()) {
    if *outcome == LaunchOutcome::Opened && how != Activation::Reveal {
        increment();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::fake::commands;
    use crate::search::source::{ADMIN, COPY_URL, OPEN, REVEAL};

    fn ids(offers: &[Offer]) -> Vec<&str> {
        offers.iter().map(|o| o.meta.id.as_str()).collect()
    }

    /// None of it reads the disk.
    #[test]
    fn a_file_is_dragged_shown_and_opened_by_what_it_is() {
        let r = commands();
        let all = Everything::new(r"C:\nowhere\Everything.exe", &r).reading(|_| panic!("read"));
        for (path, is_dir, want) in [
            (r"C:\none\a.txt", false, vec![OPEN, REVEAL]),
            (r"C:\none\a.exe", false, vec![OPEN, REVEAL, ADMIN]),
            (r"C:\none\a.URL", false, vec![OPEN, REVEAL, COPY_URL]),
            (r"C:\none\a.url", true, vec![OPEN, REVEAL]),
            (r"C:\none\a.exe", true, vec![OPEN, REVEAL]),
        ] {
            let it = sample(path, is_dir);
            assert_eq!(ids(&all.offers(&it, "").unwrap()), want, "{path} {is_dir}");
            assert_eq!(all.files(&it), [PathBuf::from(path)]);
            assert_eq!(all.preview(&it), Some(Preview { path: path.into(), is_dir, modified: None, size: None }));
            assert_eq!(it.icon, Some(Icon::File { path: path.into(), is_dir, modified: None }));
        }
        // What another source made isn't a file.
        let other = crate::search::fake::item(NAME, "x");
        assert!(all.offers(&other, "").unwrap().is_empty() && all.files(&other).is_empty() && all.preview(&other).is_none());
    }

    #[test]
    fn files_are_listed_by_their_kinds() {
        assert!(files_like(&Kinds::new(["pdf"]), "").starts_with("ext:pdf !"));
        let all = files_like(&Kinds::new(["png", "jpg"]), " cat | dog ");
        assert!(all.starts_with("ext:png;jpg !") && all.ends_with(" <cat | dog>") && !all.contains("Program Files"));
    }

    /// How long a list of files takes: cargo test lists_in_time -- --ignored --nocapture
    #[test]
    #[ignore = "asks Everything"]
    fn lists_in_time() {
        let r = commands();
        let all = Everything::new("", &r);
        let kinds = Kinds::new(["mp4", "mov", "mkv", "webm", "avi", "gif", "png", "jpg", "webp", "mp3", "wav", "flac", "m4a", "pdf"]);
        for text in ["", "a", "clip"] {
            let t = Instant::now();
            let n = all.browse(&Query { text: text.into(), candidates: 200 }, &kinds, &AtomicBool::new(false)).unwrap().map(|l| l.len());
            println!("{:>5} ms {n:?} {text:?}", t.elapsed().as_millis());
        }
    }

    #[test]
    fn a_file_has_its_size_at_the_end() {
        let hit = |size| FileHit { path: "a".into(), is_dir: false, size, modified: None };
        let detail = |size| item("a".into(), "a".into(), String::new(), hit(size)).detail;
        assert_eq!((detail(None), detail(Some(2048))), (String::new(), size_text(2048)));
    }

    /// The address is read when it's asked for.
    #[test]
    fn a_file_with_no_address_says_so_when_asked() {
        let r = commands();
        for (read, why) in [((|_| Ok(b"[InternetShortcut]\nURL=steam://run/1".to_vec())) as Read, "a.url has no URL."), (|_| Err(std::io::ErrorKind::NotFound.into()), "Could not read a.url")] {
            let offers = Everything::new("", &r).reading(read).offers(&sample(r"C:\none\a.url", false), "").unwrap();
            let Act::Work(work) = &offers.iter().find(|o| o.meta.id == COPY_URL).unwrap().act else { panic!() };
            let said = work().unwrap_err().text;
            assert!(said.starts_with(why), "{said}");
        }
    }

    #[test]
    fn while_it_is_not_running_it_offers_to_start() {
        let why = not_running(Path::new(r"C:\nowhere\Everything.exe"));
        assert_eq!(why.text, NOT_RUNNING);
        let fix = why.fix.unwrap();
        assert_eq!((fix.label(), matches!(fix.act, Act::Work(_))), ("Start Everything", true));
        // It's for no row, so it's no command of the bar's.
        assert!(crate::core::registry::shared().find(&fix.meta.id).is_none());
    }

    #[test]
    fn it_is_started_where_it_is_and_waited_for() {
        let (here, gone) = (std::env::current_exe().unwrap(), PathBuf::from(r"C:\nowhere\Everything.exe"));
        let run = |exe: &Path, found: Result<PathBuf, Problem>, outcome| {
            let (mut opened, mut waited) = (None, false);
            let after = start(exe, || found, |exe| { opened = Some(exe.to_path_buf()); outcome }, || waited = true);
            (after.map_err(|p| p.text), opened, waited)
        };
        let no = || Err("Everything isn't found.".into());
        // Afterwards the bar searches again.
        assert_eq!(run(&here, no(), LaunchOutcome::Opened), (Ok(After::Changed), Some(here.clone()), true));
        assert_eq!(run(&gone, Ok(here.clone()), LaunchOutcome::Opened), (Ok(After::Changed), Some(here.clone()), true));
        assert_eq!(run(&gone, no(), LaunchOutcome::Opened), (Err("Everything isn't found.".into()), None, false));
        assert_eq!(run(&here, no(), LaunchOutcome::Declined), (Ok(After::Stay), Some(here.clone()), false));
        assert_eq!(run(&here, no(), LaunchOutcome::Failed("blocked".into())), (Err("blocked".into()), Some(here.clone()), false));
    }

    /// Of a big folder, the newest of both, or the best matches.
    #[test]
    fn a_folder_s_list_has_its_folders_and_its_newest_files() {
        let one = |score, name: String, is_dir, age| (score, item(name.clone(), name.clone(), String::new(), FileHit { path: name.into(), is_dir, size: None, modified: Some(UNIX_EPOCH + Duration::from_secs(1000 - age)) }));
        let all = |folders: u64, files: u64| (0..folders).map(|n| one(0., format!("d{n}"), true, 500 + n)).chain((0..files).map(|n| one(0., format!("f{n}"), false, n))).collect::<Vec<_>>();
        let names = |found, most| at_most(found, most).into_iter().map(|i| i.title).collect::<Vec<_>>();
        assert_eq!(names(all(9, 9), 4), ["f0", "f1", "d0", "d1"]);
        assert_eq!(names(all(1, 9), 4), ["f0", "f1", "f2", "d0"]);
        assert_eq!(names(all(9, 1), 4), ["f0", "d0", "d1", "d2"]);
        assert_eq!(names(all(1, 1), 4), ["f0", "d0"]);
        assert_eq!(at_most(all(2, 2), 4).iter().map(|i| i.source_rank).collect::<Vec<_>>(), [0, 1, 2, 3]);
        // An old one that matches better isn't lost among newer ones.
        assert_eq!(names(vec![one(50., "new".into(), false, 1), one(60., "newer".into(), false, 0), one(90., "old".into(), false, 9)], 2), ["newer", "old"]);
        assert!(names(all(3, 3), 0).is_empty());
    }

    #[test]
    fn only_opened_files_increment_everything_run_count() {
        let mut runs = 0;
        count_open(&LaunchOutcome::Declined, Activation::Admin, || runs += 1);
        count_open(&LaunchOutcome::Failed("failed".into()), Activation::Open, || runs += 1);
        count_open(&LaunchOutcome::Opened, Activation::Reveal, || runs += 1);
        assert_eq!(runs, 0);
        count_open(&LaunchOutcome::Opened, Activation::Open, || runs += 1);
        count_open(&LaunchOutcome::Opened, Activation::Admin, || runs += 1);
        assert_eq!(runs, 2);
    }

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
            Item::new(NAME, p.into(), name, String::new(), 0, Arc::new(()))
        };
        let titles = |n: Option<Narrowed>| n.unwrap().items.into_iter().map(|i| i.title).collect::<Vec<_>>();
        remember("zqxnarrowtest", &[file(r"C:\a\zqxnarrowtest-one.txt"), file(r"C:\src\zqxnarrowtest-two.rs"), file(r"C:\b\zqxnarrowtest-three.txt")], false);
        assert_eq!(titles(narrowed("zqxnarrowtest-t")), ["zqxnarrowtest-two.rs", "zqxnarrowtest-three.txt"]);
        assert_eq!(titles(narrowed(r"zqxnarrowtest src\")), ["zqxnarrowtest-two.rs"]);
        assert!(!narrowed("zqxnarrowtest-t").unwrap().exact, "cut answers aren't exact");
        assert!(narrowed("unrelatedzz").is_none());
        // complete answers stand in for Everything, when nothing is in doubt
        remember("zqxexact", &[file(r"C:\a\zqxexact-one.txt"), file(r"C:\a\zqxexact-two.txt"), file(r"C:\x\zqxexact-thrée.txt")], true);
        let n = narrowed("zqxexact-o").unwrap();
        assert!(!n.exact, "a non-ASCII name was dropped: Everything may fold é to e");
        remember("zqxexact", &[file(r"C:\a\zqxexact-one.txt"), file(r"C:\a\zqxexact-two.txt"), file(r"C:\x\zqxexact-three.txt")], true);
        let n = narrowed("ZQXexact-t").unwrap();
        assert!(n.exact);
        assert_eq!(n.items.iter().map(|i| (i.title.as_str(), i.source_rank, i.evidence.marks.clone())).collect::<Vec<_>>(), [("zqxexact-two.txt", 0, vec![0..10]), ("zqxexact-three.txt", 1, vec![0..10])]);
        assert!(narrowed(r"zqxexact a\ t").unwrap().exact);
        remember("zqxpath", &[file(r"C:\a\zqxpath-one.txt"), file(r"C:\a\one\zqxpath-two.txt")], true);
        assert!(!narrowed(r"zqxpath a\ one").unwrap().exact, "Everything may match `one` against the path too");
        assert!(!narrowed("zqxexact-t/").unwrap().exact);
        assert!(narrowed("unrelatedzz").is_none());
    }

    #[test]
    fn knows_everything_itself() {
        let set = r#""D:\Tools\ev.exe""#;
        assert!(is_everything(Path::new(r"C:\Program Files\Everything\everything.EXE"), set));
        assert!(is_everything(Path::new(r"d:\tools\EV.exe"), set));
        assert!(!is_everything(Path::new(r"C:\Downloads\Everything-1.4.1-Setup.exe"), set));
        assert!(!is_everything(Path::new(r"C:\Everything"), set));
        // Saved with a path that's gone: the one in Settings is opened.
        let me = std::env::current_exe().unwrap();
        let gone = r"C:\gone\Everything.exe";
        let found = Everything::new(&me.display().to_string(), crate::core::registry::shared()).resolve(gone).unwrap();
        assert_eq!(found.id, gone);
        assert_eq!(found.data::<FileHit>().unwrap().path, me);
        assert!(Everything::new(r"C:\gone\too.exe", crate::core::registry::shared()).resolve(gone).is_none());
        // Of any other file there's no more to say than that it's gone.
        assert!(Everything::new("", crate::core::registry::shared()).missing(r"C:\gone\a.txt").is_none());
    }

    #[test]
    fn path_queries() {
        assert_eq!(split_path(r"C:\Windows\"), Some((r"C:\Windows\".into(), String::new())));
        assert_eq!(split_path(r"C:\Windows\notep"), Some((r"C:\Windows\".into(), "notep".into())));
        assert_eq!(split_path(r"C:\"), Some((r"C:\".into(), String::new())));
        assert_eq!(split_path("report"), None);
        assert_eq!(split_path(r"C:\no-such-dir-here\x"), None);
        let found = list_dir(Path::new(r"C:\Windows"), "notep", 300, &AtomicBool::new(false)).unwrap();
        assert!(found.iter().any(|i| i.title.eq_ignore_ascii_case("notepad.exe")));
        assert_eq!(list_dir(Path::new(r"C:\Windows"), "", 9, &AtomicBool::new(false)).unwrap().len(), 9);
    }

    /// Typing as the bar sees it: a keystroke every `gap`, each one
    /// cancelling the last, waiting the bar's debounce, showing the
    /// provisional answer, then the real one. Prints, per word, how long
    /// after the last keystroke the final answer came and how many queries
    /// Everything got; `DRAWER_ASK_ALWAYS=1` turns off answering from
    /// complete earlier answers, for comparison.
    /// cargo test --release everything_typing -- --ignored --nocapture
    #[test]
    #[ignore]
    fn everything_typing() {
        let src = Arc::new(Everything::new(r"C:\Program Files\Everything\Everything.exe", crate::core::registry::shared()));
        let (debounce, settle) = (Duration::from_millis(30), Duration::from_millis(200));
        let mut finals = vec![];
        for gap in [90u64, 160] {
            for word in ["invoice", "readme.md", "notepad.exe", "cargo.toml", "drawer src", "screenshot"] {
                RECENT.lock().unwrap().clear();
                let asked = ASKED.load(Ordering::Relaxed);
                let mut prev: Option<Arc<AtomicBool>> = None;
                let mut handles = vec![];
                for n in 1..=word.len() {
                    if let Some(c) = prev.take() {
                        c.store(true, Ordering::Relaxed);
                    }
                    let cancel = Arc::new(AtomicBool::new(false));
                    prev = Some(cancel.clone());
                    let (src, q) = (src.clone(), word[..n].to_string());
                    handles.push(std::thread::spawn(move || {
                        let t = Instant::now();
                        std::thread::sleep(debounce);
                        if cancel.load(Ordering::Relaxed) {
                            return None;
                        }
                        let query = Query { text: q, candidates: 50 };
                        let mut early = src.provisional(&query).filter(|v| !v.is_empty()).map(|_| t.elapsed());
                        if let Some(found) = src.first(&query, &cancel) {
                            early = early.or((!found.is_empty()).then(|| t.elapsed()));
                            std::thread::sleep(settle.saturating_sub(t.elapsed()));
                        }
                        let r = src.search(&query, &cancel).map(|v| v.len());
                        Some((early, t.elapsed(), r))
                    }));
                    std::thread::sleep(Duration::from_millis(gap));
                }
                let last = handles.pop().unwrap().join().unwrap().unwrap();
                for h in handles {
                    let _ = h.join();
                }
                let sent = ASKED.load(Ordering::Relaxed) - asked;
                println!("{gap:3} ms/key {word:12?}: first shown {:>9?}, final {:>9?} ({:?} items), {sent} queries sent", last.0, last.1, last.2);
                finals.push(last.1);
            }
        }
        println!("final answer after the last keystroke: {}", stats(finals));
    }

    /// One raw query; (time, results returned, total matches).
    fn timed(kind: usize, search: &str, flags: u32, sort: u32, max: u32, fields: u32) -> (Duration, u32, u32) {
        let t = Instant::now();
        let answer = exchange(kind, |reply| {
            let mut buf = Vec::new();
            let head: Vec<u32> = if kind == COPYDATA_QUERY2W { vec![reply, REPLY_ID as u32, flags, 0, max, fields, sort] } else { vec![reply, REPLY_ID as u32, flags, 0, max] };
            for v in head {
                buf.extend(v.to_le_bytes());
            }
            for u in wide(search) {
                buf.extend(u.to_le_bytes());
            }
            buf
        });
        let b = match answer {
            Ok(Asked::Reply(b)) => b,
            Ok(Asked::NotRunning) => panic!("Everything isn't running"),
            Err(e) => {
                // Everything stalls now and then (busy taking in file
                // changes, e.g. during a build); count it as a timeout.
                println!("   {search:?}: {e}");
                return (TIMEOUT, 0, 0);
            }
        };
        let el = t.elapsed();
        let w = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        // LIST2: total, count, ...; LISTW (v1): folders, files, total, numfolders, numfiles, count, ...
        if kind == COPYDATA_QUERY2W { (el, w(1), w(0)) } else { (el, w(5), w(2)) }
    }

    fn stats(mut v: Vec<Duration>) -> String {
        v.sort();
        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        let mean = v.iter().map(|d| ms(*d)).sum::<f64>() / v.len() as f64;
        format!("median {:6.1} ms  mean {:6.1}  p90 {:6.1}  max {:6.1}", ms(v[v.len() / 2]), mean, ms(v[v.len() * 9 / 10]), ms(v[v.len() - 1]))
    }

    const QUERIES: [&str; 12] = ["inv", "invo", "invoice", "note", "notepad", "dra", "drawer", "read", "readme", "cargo", "main.rs", "src main"];

    /// Waits until Everything answers promptly again after a stall.
    fn settle() {
        for _ in 0..60 {
            if timed(COPYDATA_QUERY2W, "zqxj settle", 0, 1, 1, REQUEST_FULL_PATH_AND_FILE_NAME).0 < Duration::from_millis(1000) {
                return;
            }
        }
    }

    /// What makes Everything answer sooner: query kind, sort, fields, size,
    /// search flags. Configs take turns on each query, so Everything's
    /// stalls (it stops answering while it takes in a burst of file
    /// changes, e.g. a build) hit them all alike; medians are what count.
    /// cargo test --release everything_bench -- --ignored --nocapture
    #[test]
    #[ignore]
    fn everything_bench() {
        const FULL: u32 = REQUEST_FULL_PATH_AND_FILE_NAME | REQUEST_SIZE | REQUEST_DATE_MODIFIED | REQUEST_RUN_COUNT | REQUEST_HIGHLIGHTED_FILE_NAME;
        const PATH: u32 = REQUEST_FULL_PATH_AND_FILE_NAME;
        const MATCH_DIACRITICS: u32 = 0x10;
        let configs: [(&str, usize, u32, u32, u32, u32); 6] = [
            ("name asc, folds accents", COPYDATA_QUERY2W, 0, 1, 300, FULL),
            ("date desc, folds accents", COPYDATA_QUERY2W, 0, 14, 300, FULL),
            ("date asc, folds accents", COPYDATA_QUERY2W, 0, 13, 300, FULL),
            ("date desc, 100 results", COPYDATA_QUERY2W, 0, 14, 100, FULL),
            ("name asc, exact accents", COPYDATA_QUERY2W, MATCH_DIACRITICS, 1, 300, FULL),
            ("date desc, exact accents", COPYDATA_QUERY2W, MATCH_DIACRITICS, 14, 300, FULL),
        ];
        settle();
        let mut times: Vec<Vec<Duration>> = vec![vec![]; configs.len()];
        let mut got = vec![0u32; configs.len()];
        let rounds = 3;
        for _ in 0..rounds {
            for q in QUERIES {
                for (i, &(_, kind, flags, sort, max, fields)) in configs.iter().enumerate() {
                    let (d, n, _) = timed(kind, q, flags, sort, max, fields);
                    if d >= TIMEOUT {
                        settle();
                    }
                    times[i].push(d);
                    got[i] += n;
                }
            }
        }
        for (i, (label, ..)) in configs.iter().enumerate() {
            println!("{label:26} {}  ({} results avg)", stats(times[i].clone()), got[i] / (rounds * QUERIES.len() as u32));
        }
        for q in QUERIES {
            let (_, _, total) = timed(COPYDATA_QUERY2W, q, 0, 1, 0, PATH);
            println!("{q:?} matches {total}");
        }
    }

    /// Candidates for the first, quick question, per query.
    /// cargo test --release everything_first -- --ignored --nocapture
    #[test]
    #[ignore]
    fn everything_first() {
        const FULL: u32 = REQUEST_FULL_PATH_AND_FILE_NAME | REQUEST_SIZE | REQUEST_DATE_MODIFIED | REQUEST_RUN_COUNT | REQUEST_HIGHLIGHTED_FILE_NAME;
        const EXACT: u32 = SEARCH_MATCH_DIACRITICS;
        let configs: [(&str, &str, u32, u32, u32); 7] = [
            ("as now: date, folds", "", 0, 14, FULL),
            ("name, folds", "", 0, 1, FULL),
            ("name, exact", "", EXACT, 1, FULL),
            ("name, exact, path only", "", EXACT, 1, REQUEST_FULL_PATH_AND_FILE_NAME),
            ("date, exact", "", EXACT, 14, FULL),
            ("starts with, date, exact", "startwith:", EXACT, 14, FULL),
            ("starts with, name, exact", "startwith:", EXACT, 1, FULL),
        ];
        settle();
        let mut all: Vec<Vec<Duration>> = vec![vec![]; configs.len()];
        for q in ["invoice", "notepad", "cargo", "drawer", "read", "ph"] {
            for (i, (label, prefix, flags, sort, fields)) in configs.iter().enumerate() {
                let mut t = vec![];
                let mut total = 0;
                for _ in 0..4 {
                    let r = timed(COPYDATA_QUERY2W, &format!("{prefix}{q}"), *flags, *sort, 300, *fields);
                    t.push(r.0);
                    total = r.2;
                }
                all[i].extend(&t);
                t.sort();
                println!("{q:8} {label:26} {:>7.1} ms  {total} matches", t[1].as_secs_f64() * 1000.);
            }
        }
        for (i, c) in configs.iter().enumerate() {
            println!("all      {:26} {}", c.0, stats(all[i].clone()));
        }
    }

    /// Does Everything reuse the last answer when the next query narrows it?
    /// "invo" right after "inv" vs after an unrelated query; and two queries
    /// at once vs one.
    #[test]
    #[ignore]
    fn everything_refine() {
        const FULL: u32 = REQUEST_FULL_PATH_AND_FILE_NAME | REQUEST_SIZE | REQUEST_DATE_MODIFIED | REQUEST_RUN_COUNT | REQUEST_HIGHLIGHTED_FILE_NAME;
        let q = |s: &str| timed(COPYDATA_QUERY2W, s, 0, 1, 300, FULL).0;
        let (mut warm, mut cold, mut same) = (vec![], vec![], vec![]);
        for _ in 0..4 {
            for (a, b) in [("inv", "invo"), ("dra", "draw"), ("read", "readm"), ("carg", "cargo"), ("note", "notep")] {
                q("zqxj");
                cold.push(q(b));
                q(a);
                warm.push(q(b));
                same.push(q(b));
            }
        }
        println!("narrowing, cold:        {}", stats(cold));
        println!("narrowing, after prefix: {}", stats(warm));
        println!("same query again:        {}", stats(same));
        let (mut one, mut two) = (vec![], vec![]);
        for s in QUERIES {
            one.push(q(s));
            let t = Instant::now();
            let h = std::thread::spawn(move || timed(COPYDATA_QUERY2W, s, 0, 1, 300, FULL).0);
            q(&format!("{s} "));
            h.join().unwrap();
            two.push(t.elapsed());
        }
        println!("one query:               {}", stats(one));
        println!("two at once (both done): {}", stats(two));
    }

    /// The first query after Everything sat idle, vs right after another.
    /// cargo test --release everything_idle -- --ignored --nocapture
    #[test]
    #[ignore]
    fn everything_idle() {
        let q = |s: &str| timed(COPYDATA_QUERY2W, s, SEARCH_MATCH_DIACRITICS, 1, 300, REQUEST_FULL_PATH_AND_FILE_NAME).0;
        for idle in [0u64, 5, 20, 60] {
            std::thread::sleep(Duration::from_secs(idle));
            let first = q("invoice");
            let second = q("notepad");
            let third = q("cargo");
            println!("after {idle:2} s idle: {first:?}, then {second:?}, {third:?}");
        }
    }

    /// Accents fold and results come newest first, against the running
    /// Everything: cargo test --release everything_accents_order -- --ignored
    #[test]
    #[ignore]
    fn everything_accents_order() {
        let src = Everything::new(r"C:\Program Files\Everything\Everything.exe", crate::core::registry::shared());
        let cancel = AtomicBool::new(false);
        let f = std::env::temp_dir().join("drawer-caf\u{e9}-accent-test.txt");
        std::fs::write(&f, "x").unwrap();
        // Everything takes a moment to index it.
        let mut found = Vec::new();
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(500));
            found = src.search(&Query { text: "drawer-cafe-accent".into(), candidates: 50 }, &cancel).unwrap();
            if !found.is_empty() {
                break;
            }
        }
        let _ = std::fs::remove_file(&f);
        assert!(found.iter().any(|i| i.title.contains("caf\u{e9}")), "cafe should find caf\u{e9}");
        let items = src.search(&Query { text: "cargo".into(), candidates: 50 }, &cancel).unwrap();
        let dates: Vec<SystemTime> = items.iter().filter_map(|i| i.data::<FileHit>()?.modified).collect();
        assert!(dates.len() > 10);
        assert!(dates.windows(2).all(|w| w[0] >= w[1]), "newest first");
        println!("ok: {} results, newest {:?}", items.len(), dates[0]);
    }

    /// Against the running Everything: cargo test everything_live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn everything_live() {
        let src = Everything::new(r"C:\Program Files\Everything\Everything.exe", crate::core::registry::shared());
        let cancel = AtomicBool::new(false);
        for q in ["notepad.exe", "notepad.exe", "notepad.exe", "drawer", "invoice", r"C:\Windows\", "@^cargo\\.toml$"] {
            let t = Instant::now();
            let items = src.search(&Query { text: q.into(), candidates: 50 }, &cancel).unwrap();
            println!("{q:?}: {} items in {:?}", items.len(), t.elapsed());
            for it in items.iter().take(4) {
                let h = it.data::<FileHit>().unwrap();
                println!("   {} | {} | dir={} size={:?} mod={:?} hl={:?}", it.title, it.subtitle, h.is_dir, h.size, h.modified.is_some(), it.evidence.marks);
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
