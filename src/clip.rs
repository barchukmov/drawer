//! Clipboard round-trip: save everything, borrow the clipboard, put it all back.
//!
//! Our temporary text is marked so Win+V history, cloud clipboard and
//! clipboard managers skip it. It is offered with delayed rendering only to
//! learn *who* reads it and when: the target app reading it means it has
//! noticed the new clipboard and will not paste from a stale cache. Every
//! reader gets the data (declining makes CopyQ retry ~100x in a tight loop,
//! holding the clipboard open so the target's paste fails).

//!
//! It also keeps count of the user's own copies ([`user_copies`]), whatever
//! Drawer itself does to the clipboard in between, so nothing of Drawer's
//! replaces something the user copied later.

use crate::platform::wait::pump_for;
use crate::platform::window::{in_front, pid_of, pids_in, process_name};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::DataExchange::{GetClipboardFormatNameW, RegisterClipboardFormatW};

#[cfg(test)]
use crate::platform::fake as win;

pub const CF_UNICODETEXT: u32 = 13;
pub const CF_LOCALE: u32 = 16;

/// The clipboard formats and their bytes.
pub type Formats = [(u32, Vec<u8>)];

struct State {
    /// What's offered but not made yet: UTF-16 with its zero.
    pending: Mutex<Option<Vec<u8>>>,
    /// The processes of the program we paste into.
    target: Mutex<Vec<u32>>,
    target_read: AtomicBool,
    rendered: AtomicBool,
    /// From `borrow` until the clipboard is given back: what's on it meanwhile
    /// is nobody's copy, and the history leaves it alone.
    borrowed: AtomicBool,
    /// The sequence number after we last put something there that isn't for
    /// the history.
    restored: AtomicU32,
    changes: Mutex<Changes>,
}

struct Changes {
    /// The clipboard's sequence number when we last looked.
    seq: u32,
    /// How often it had changed by the user's doing, outside Drawer.
    copies: u64,
    /// How many copies they made through Drawer.
    picks: u64,
    /// The number of the last thing they asked for (`Baseline`), and of the
    /// last pick that got there.
    asks: u64,
    picked: u64,
    /// Drawer's window that writes: what it owns is Drawer's.
    ours: usize,
    /// What Drawer last put there for good, if that's what it did last. Only
    /// true of the clipboard while `ours` owns it: see [`written`].
    written: Option<Record>,
    /// The processes of the program that was sent Ctrl+C: what they copy is
    /// for Drawer.
    asked: Vec<u32>,
}

impl State {
    const fn new() -> State {
        State {
            pending: Mutex::new(None),
            target: Mutex::new(Vec::new()),
            target_read: AtomicBool::new(false),
            rendered: AtomicBool::new(false),
            borrowed: AtomicBool::new(false),
            restored: AtomicU32::new(0),
            changes: Mutex::new(Changes { seq: 0, copies: 0, picks: 0, asks: 0, picked: 0, ours: 0, written: None, asked: Vec::new() }),
        }
    }
}

#[cfg(not(test))]
fn state() -> &'static State {
    static STATE: State = State::new();
    &STATE
}

/// Each test has a clipboard of its own (`platform::fake`).
#[cfg(test)]
fn state() -> &'static State {
    thread_local!(static STATE: &'static State = Box::leak(Box::new(State::new())));
    STATE.with(|s| *s)
}

fn changes() -> MutexGuard<'static, Changes> {
    state().changes.lock().unwrap_or_else(|p| p.into_inner())
}

/// What the user had copied when they asked for something, whatever Drawer did
/// to the clipboard itself, and its place among all they asked for: what
/// they pick is written in the order it was asked for, however long it waited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Baseline {
    copies: u64,
    ask: u64,
}

impl Baseline {
    /// Take it as the user asks: at the shortcut or the click, or when they
    /// stop talking. One for each thing they ask for.
    pub fn now() -> Baseline {
        let mut c = look();
        c.asks += 1;
        Baseline { copies: c.copies, ask: c.asks }
    }
}

/// What mustn't be written over.
#[derive(Clone, Copy, Debug)]
pub enum Since {
    /// Anything after this was asked for: the user's own copies since then,
    /// and what they picked in Drawer later.
    Asked(Baseline),
    /// Anything after so many ([`user_copies`]): since a loan.
    Copies(u64),
}

impl Since {
    fn passed(self, c: &Changes) -> bool {
        match self {
            Since::Asked(b) => c.copies != b.copies || c.picked > b.ask,
            Since::Copies(n) => c.copies + c.picks != n,
        }
    }
}

pub fn borrowed() -> bool {
    state().borrowed.load(Ordering::SeqCst)
}

pub fn restored() -> u32 {
    state().restored.load(Ordering::SeqCst)
}

/// Set once the target (or a windowless reader, which is how WinRT/OLE
/// clipboard listeners read) has fetched our text.
pub fn target_read() -> bool {
    state().target_read.load(Ordering::SeqCst)
}

/// Set once anyone has fetched our text. After that it sits on the clipboard
/// as plain data and further reads go unnoticed.
pub fn rendered() -> bool {
    state().rendered.load(Ordering::SeqCst)
}

/// Also when a job ends, however it ended.
pub fn give_back() {
    changes().asked.clear();
    state().borrowed.store(false, Ordering::SeqCst);
}

/// How many times the user has copied something, as far as Drawer noticed:
/// the same number as before means nothing newer. Copies made through Drawer
/// (`pick` in [`write`]) count; what it borrows the clipboard for, or leaves
/// there as a job's result, doesn't, nor does a program's answer to Drawer's
/// own Ctrl+C.
///
/// A program that only makes a format once it's asked for changes the
/// sequence number again then. If neither we nor the history asked, that
/// looks like a new copy: a result is then held, never lost.
pub fn user_copies() -> u64 {
    let c = look();
    c.copies + c.picks
}

fn look() -> MutexGuard<'static, Changes> {
    let mut c = changes();
    let now = win::seq();
    if now != c.seq {
        c.seq = now;
        let owner = win::owner();
        let ours = !owner.is_null() && owner as usize == c.ours;
        let pid = pid_of(owner);
        let answer = !c.asked.is_empty() && (pid == 0 || c.asked.contains(&pid));
        if !ours && !answer {
            c.copies += 1;
        }
    }
    c
}

/// With the clipboard open: what changed since the last look was our doing.
fn own_changes() {
    changes().seq = win::seq();
}

/// What was on the clipboard.
#[derive(Debug, PartialEq)]
pub struct Saved {
    pub formats: Vec<(u32, Vec<u8>)>,
    /// Marked as not to be kept.
    pub private: bool,
}

/// The clipboard while Drawer uses it: what it's owed back.
#[must_use]
pub struct Loan {
    /// None: it needn't be put back.
    saved: Option<Saved>,
    /// `user_copies` when it was borrowed.
    pub copies: u64,
    /// The sequence number after it was emptied.
    seq: u32,
}

impl Loan {
    pub fn is_owed(&self) -> bool {
        self.saved.is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Written {
    Yes,
    /// The user copied something else meanwhile, which was left alone.
    NewerCopy,
    Failed,
}

/// Who may keep what's put on the clipboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Record {
    /// Drawer's history, as any copy, and other programs.
    History,
    /// The same, and the history says what it is.
    Made(Made),
    /// Other programs only: it's in Drawer's History already.
    Kept,
    /// Nobody: marked for other clipboard managers, too.
    Private,
}

/// What Drawer made a text from, or of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Made {
    Screen,
    Dictation,
    Cleaned,
}

/// What Drawer last put on the clipboard, if that's still what is there: what
/// decides whether the history takes it. Whose it is, and not what's in it: the
/// same text copied in another program is that program's. With the clipboard
/// open, so that nothing else gets there before it's read.
pub fn written() -> Option<Record> {
    let c = changes();
    let owner = win::owner();
    c.written.filter(|_| !owner.is_null() && owner as usize == c.ours)
}

/// The Windows calls. The tests have `platform::fake` instead.
#[cfg(not(test))]
mod win {
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::DataExchange::*;
    use windows_sys::Win32::System::Memory::*;

    pub fn open(hwnd: HWND) -> bool {
        unsafe { OpenClipboard(hwnd) != 0 }
    }

    pub fn close() {
        unsafe { CloseClipboard() };
    }

    /// The window that has it open now is its owner from here on.
    pub fn empty(_: HWND) -> bool {
        unsafe { EmptyClipboard() != 0 }
    }

    /// None: made when it's asked for (`render`).
    pub fn set(format: u32, bytes: Option<&[u8]>) -> bool {
        unsafe {
            let Some(bytes) = bytes else {
                SetClipboardData(format, std::ptr::null_mut());
                return true;
            };
            let data = global_from(bytes);
            if data.is_null() {
                return false;
            }
            let set = !SetClipboardData(format, data).is_null();
            if !set {
                GlobalFree(data);
            }
            set
        }
    }

    pub fn get(format: u32) -> Option<Vec<u8>> {
        unsafe { global_bytes(GetClipboardData(format)) }
    }

    pub fn formats() -> Vec<u32> {
        std::iter::successors(Some(unsafe { EnumClipboardFormats(0) }), |f| Some(unsafe { EnumClipboardFormats(*f) })).take_while(|f| *f != 0).collect()
    }

    pub fn has(format: u32) -> bool {
        unsafe { IsClipboardFormatAvailable(format) != 0 }
    }

    pub fn seq() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    pub fn owner() -> HWND {
        unsafe { GetClipboardOwner() }
    }

    /// The window that has it open.
    pub fn reader() -> HWND {
        unsafe { GetOpenClipboardWindow() }
    }

    unsafe fn global_bytes(h: HANDLE) -> Option<Vec<u8>> {
        if h.is_null() {
            return None;
        }
        let size = GlobalSize(h);
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, size).to_vec();
        GlobalUnlock(h);
        Some(v)
    }

    unsafe fn global_from(bytes: &[u8]) -> HANDLE {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
        if h.is_null() {
            return h;
        }
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            GlobalFree(h);
            return std::ptr::null_mut();
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        GlobalUnlock(h);
        h
    }
}

/// GDI-handle formats (not HGLOBAL) and OLE plumbing that cannot be revived
/// from raw bytes. Images survive through CF_DIB / CF_DIBV5.
fn skip_format(fmt: u32, name: &str) -> bool {
    matches!(fmt, 2 | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E | 0x300..=0x3FF)
        || name == "DataObject"
        || name == "Ole Private Data"
}

pub fn format_name(fmt: u32) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClipboardFormatNameW(fmt, buf.as_mut_ptr(), buf.len() as i32) };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        format!("#{fmt}")
    }
}

struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        win::close();
    }
}

/// How often to ask for the clipboard, 10 ms apart, while another program has
/// it open.
const TRIES: u32 = if cfg!(test) { 3 } else { 100 };

fn open(hwnd: HWND) -> Option<Open> {
    for _ in 0..TRIES {
        if win::open(hwnd) {
            return Some(Open);
        }
        pump_for(10);
    }
    crate::log!("OpenClipboard failed (held by {:?})", win::reader());
    None
}

/// The clipboard open to read. Reading may make a program produce what it
/// promised, which isn't a new copy.
struct Reading(#[allow(dead_code)] Open);
impl Drop for Reading {
    fn drop(&mut self) {
        own_changes();
    }
}

/// Like `open`, for the history's thread: sleeps between tries, as pumping
/// there would handle the next copy inside this one.
pub fn open_waiting(hwnd: HWND) -> Option<impl Drop> {
    for _ in 0..40 {
        if win::open(hwnd) {
            let open = Open;
            user_copies();
            return Some(Reading(open));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    crate::log!("a copy wasn't kept: the clipboard stayed open");
    None
}

/// A format's bytes, if it's there, with the clipboard open.
pub fn data(fmt: u32) -> Option<Vec<u8>> {
    if win::has(fmt) { win::get(fmt) } else { None }
}

/// A text as CF_UNICODETEXT has it.
pub fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// CF_UNICODETEXT's bytes as text, up to its zero.
pub fn text_of(b: &[u8]) -> String {
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

fn snapshot() -> Option<Saved> {
    let (formats, private) = (win::formats(), is_private());
    let kept = formats.iter().filter(|f| !skip_format(**f, &format_name(**f)));
    let saved: Vec<_> = kept.filter_map(|f| Some((*f, win::get(*f)?))).collect();
    if saved.is_empty() && !formats.is_empty() {
        return None;
    }
    Some(Saved { formats: saved, private })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    NotInFront,
    /// It can't be opened, or what's on it can't be put back later.
    Unavailable,
}

impl From<Refusal> for String {
    fn from(r: Refusal) -> String {
        match r {
            Refusal::NotInFront => "The target window lost focus",
            Refusal::Unavailable => "The clipboard is unavailable",
        }
        .into()
    }
}

/// Emptied by `hwnd`, for this.
fn now_ours(hwnd: HWND, written: Option<Record>) {
    let mut c = changes();
    (c.ours, c.written) = (hwnd as usize, written);
}

/// Saves and empties it, open as it is. `since`: with nothing the user copied
/// after that, it needn't be saved.
fn borrow(hwnd: HWND, target: HWND, since: Option<Baseline>) -> Result<Loan, Refusal> {
    let copies = user_copies();
    let replaceable = since.is_some_and(|s| !Since::Asked(s).passed(&changes()));
    state().borrowed.store(true, Ordering::SeqCst);
    let taken = (|| {
        let saved = if replaceable { None } else { Some(snapshot().ok_or(Refusal::Unavailable)?) };
        // Reading delayed data may have changed the focus.
        if !in_front(target) {
            return Err(Refusal::NotInFront);
        }
        if !win::empty(hwnd) {
            return Err(Refusal::Unavailable);
        }
        now_ours(hwnd, None);
        Ok(saved)
    })();
    own_changes();
    match taken {
        Ok(saved) => Ok(Loan { saved, copies, seq: win::seq() }),
        Err(e) => {
            give_back();
            Err(e)
        }
    }
}

/// Saves and empties the clipboard for one Ctrl+C. What `target` copies from
/// here to [`finish`] is its answer.
pub fn begin_copy(hwnd: HWND, target: HWND) -> Result<Loan, Refusal> {
    let _o = open(hwnd).ok_or(Refusal::Unavailable)?;
    let loan = borrow(hwnd, target, None)?;
    changes().asked = pids_in(target);
    Ok(loan)
}

/// Whether there's a text since `begin_copy`.
pub fn answered(loan: &Loan) -> bool {
    win::seq() != loan.seq && win::has(CF_UNICODETEXT)
}

/// The text the target answered with, and whether it's a whole line copied
/// without a selection, which some editors note beside it.
pub fn selection(hwnd: HWND, loan: &Loan) -> Result<(String, bool), String> {
    let _o = Reading(open(hwnd).ok_or("Could not read the clipboard")?);
    if user_copies() != loan.copies {
        return Err("Clipboard changed while copying the selection".into());
    }
    let bytes = data(CF_UNICODETEXT).ok_or("Could not read the selected text")?;
    let whole_line = win::formats().into_iter().any(|f| {
        f >= 0xC000
            && format_name(f).to_ascii_lowercase().contains("metadata")
            && win::get(f).is_some_and(|b| String::from_utf8_lossy(&b).replace(' ', "").contains("\"is_entire_line\":true"))
    });
    Ok((text_of(&bytes), whole_line))
}

/// Puts back what was borrowed, whatever happened meanwhile, unless the user
/// copied something: that stays. Failed, it's the error, and there's no other
/// copy of it: it goes to `core::held`.
pub fn finish(hwnd: HWND, loan: Loan) -> Result<Written, Saved> {
    let back = match loan.saved {
        // Worth waiting for once more.
        Some(saved) => match write_as(hwnd, &saved.formats, None, Since::Copies(loan.copies)) {
            Written::Failed => match write_as(hwnd, &saved.formats, None, Since::Copies(loan.copies)) {
                Written::Failed => Err(saved),
                back => Ok(back),
            },
            back => Ok(back),
        },
        None => Ok(Written::Yes),
    };
    give_back();
    back
}

/// Borrows the clipboard for a calibration, with `sentinel` on it. After an
/// error what was there is back, but for what comes with it (see [`finish`]).
pub fn begin_calibration(hwnd: HWND, target: HWND, sentinel: &str) -> Result<Loan, (String, Option<Saved>)> {
    let refused = |r: Refusal| (r.into(), None);
    let loan = {
        let _o = open(hwnd).ok_or(refused(Refusal::Unavailable))?;
        borrow(hwnd, target, None).map_err(refused)?
    };
    if write_as(hwnd, &[(CF_UNICODETEXT, utf16(sentinel))], None, Since::Copies(loan.copies)) != Written::Yes {
        return Err(("The clipboard changed or is unavailable".into(), finish(hwnd, loan).err()));
    }
    give_back(); // the trials borrow it themselves
    Ok(loan)
}

/// Puts `formats` on the clipboard for good.
///
/// - `pick`: the user chose to copy this, so it counts as their last copy.
/// - `since`: not over anything the user copied after that, which is looked
///   up with the clipboard open, so nothing gets in between.
pub fn write(hwnd: HWND, formats: &Formats, record: Record, pick: bool, since: Since) -> Written {
    write_as(hwnd, formats, Some((record, pick)), since)
}

/// `new`: None when putting something back as it was.
fn write_as(hwnd: HWND, formats: &Formats, new: Option<(Record, bool)>, since: Since) -> Written {
    let mut ok = true;
    let for_history = new.is_some_and(|n| matches!(n.0, Record::History | Record::Made(_)));
    {
        let Some(_o) = open(hwnd) else { return Written::Failed };
        if since.passed(&look()) {
            forget(); // that's not on the clipboard any more
            return Written::NewerCopy;
        }
        if !win::empty(hwnd) {
            return Written::Failed;
        }
        now_ours(hwnd, new.map(|n| n.0));
        forget();
        if new.is_some_and(|n| n.0 == Record::Private) {
            mark_private();
        }
        let has = |format| formats.iter().any(|f| f.0 == format);
        if let Some((_, b)) = formats.iter().find(|f| f.0 == CF_UNICODETEXT).filter(|_| new.is_some() && !has(CF_LOCALE)) {
            win::set(CF_LOCALE, Some(&locale_of(&text_of(b)).to_le_bytes()));
        }
        for (fmt, b) in formats {
            ok &= win::set(*fmt, Some(b));
        }
        // Noted before anyone hears of the change, which is on closing.
        own_changes();
        if new.is_some_and(|n| n.1) {
            let mut c = changes();
            c.picks += 1;
            if let Since::Asked(b) = since {
                c.picked = b.ask;
            }
        }
        if !for_history {
            state().restored.store(win::seq(), Ordering::SeqCst);
        }
    }
    // Closing counts too if a format was made from another (CF_TEXT).
    if !for_history && win::owner() == hwnd {
        state().restored.store(win::seq(), Ordering::SeqCst);
    }
    if ok { Written::Yes } else { Written::Failed }
}

pub fn seq() -> u32 {
    win::seq()
}

pub fn register(name: &str) -> u32 {
    let w = crate::platform::wide(name);
    unsafe { RegisterClipboardFormatW(w.as_ptr()) }
}

const EXCLUDE: &str = "ExcludeClipboardContentFromMonitorProcessing";
const IN_HISTORY: &str = "CanIncludeInClipboardHistory";
/// Older convention honoured by CopyQ, Ditto, ClipX and most clipboard managers.
const IGNORE: &str = "Clipboard Viewer Ignore";

/// Keeps a text out of Win+V history, cloud clipboard and clipboard managers
/// (Ditto etc. honour the first marker).
fn mark_private() {
    for name in [EXCLUDE, IN_HISTORY, "CanUploadToCloudClipboard", IGNORE] {
        win::set(register(name), Some(&0u32.to_le_bytes()));
    }
}

/// Whether whoever copied this marked it as not to be kept, as password
/// managers do. With the clipboard open.
pub fn is_private() -> bool {
    [EXCLUDE, IGNORE].iter().any(|m| win::has(register(m))) || data(register(IN_HISTORY)).is_some_and(|b| b.iter().take(4).all(|&x| x == 0))
}

/// The language of a text, for CF_LOCALE: programs that ask for ANSI CF_TEXT
/// get it converted with that language's code page (otherwise Hebrew becomes
/// "????").
pub fn locale_of(text: &str) -> u32 {
    let of = |c: char| match c {
        '\u{0590}'..='\u{05FF}' => Some(0x040D),
        '\u{0600}'..='\u{06FF}' => Some(0x0401),
        '\u{0400}'..='\u{04FF}' => Some(0x0419),
        '\u{0370}'..='\u{03FF}' => Some(0x0408),
        _ => None,
    };
    text.chars().find_map(of).unwrap_or(0x0409)
}

/// Borrows the clipboard to paste `text` into `target`. `since`: see `borrow`.
/// Give it back with [`finish`], or replace the text with [`write`].
pub fn offer_text(hwnd: HWND, target: HWND, text: &str, lcid: u32, since: Option<Baseline>) -> Result<Loan, Refusal> {
    let _o = open(hwnd).ok_or(Refusal::Unavailable)?;
    let loan = borrow(hwnd, target, since)?;
    let s = state();
    *s.target.lock().unwrap() = pids_in(target);
    *s.pending.lock().unwrap() = Some(utf16(text));
    s.target_read.store(false, Ordering::SeqCst);
    s.rendered.store(false, Ordering::SeqCst);
    mark_private();
    win::set(CF_LOCALE, Some(&lcid.to_le_bytes()));
    win::set(CF_UNICODETEXT, None); // delayed rendering
    own_changes();
    Ok(loan)
}

/// WM_RENDERFORMAT: the clipboard is already open by the requester.
pub fn render(fmt: u32) {
    if fmt != CF_UNICODETEXT {
        return;
    }
    let s = state();
    let Some(bytes) = s.pending.lock().unwrap().clone() else { return };
    if !win::set(CF_UNICODETEXT, Some(&bytes)) {
        return;
    }
    s.rendered.store(true, Ordering::SeqCst);
    let pid = pid_of(win::reader());
    if pid == 0 || s.target.lock().unwrap().contains(&pid) {
        s.target_read.store(true, Ordering::SeqCst);
    }
    crate::log!("clipboard text rendered for {}", process_name(pid));
}

/// WM_RENDERALLFORMATS: exiting while still owning delayed data.
pub fn render_all(hwnd: HWND) {
    if !win::open(hwnd) {
        return;
    }
    let _o = Open;
    if win::owner() == hwnd {
        render(CF_UNICODETEXT);
    }
}

pub fn still_ours(hwnd: HWND) -> bool {
    win::owner() == hwnd && win::has(CF_UNICODETEXT)
}

fn forget() {
    *state().pending.lock().unwrap() = None;
}
