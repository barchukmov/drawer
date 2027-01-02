//! For the tests: a clipboard, a keyboard and a window in front that aren't
//! the user's. `clip`, `keys` and `window` use these in every test, so none
//! touches the real ones. Each test's thread has its own.
//!
//! A window's process id is its handle's number.

use crate::clip::{self, CF_UNICODETEXT};
use std::cell::RefCell;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;

/// Drawer's own window.
pub const TRAY: HWND = 1 as HWND;
/// The program the text is for.
pub const EDITOR: HWND = 20 as HWND;
/// A window inside `EDITOR`, of another process: a WebView2 page.
pub const PAGE: HWND = 21 as HWND;
/// Another program.
pub const OTHER: HWND = 30 as HWND;

#[derive(Clone, PartialEq, Debug)]
enum Data {
    Here(Vec<u8>),
    /// Another program makes it once someone asks.
    Late(Vec<u8>),
    /// So does Drawer.
    Ours,
}

/// When something happens: as the clipboard is about to be opened or was
/// just closed for the nth time, or Ctrl+V was just pressed.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum When {
    Open(u32),
    Closed(u32),
    Pasted,
}

type Event = Box<dyn FnOnce()>;

#[derive(Default)]
struct Desk {
    formats: Vec<(u32, Data)>,
    seq: u32,
    owner: usize,
    open: bool,
    opened: u32,
    /// Some other program keeps it open.
    locked: bool,
    reader: u32,
    front: usize,
    held: bool,
    /// Windows doesn't let these through; all of them if empty.
    refused: Option<Vec<u16>>,
    slow: bool,
    /// The program's page reads the clipboard, not its window.
    page_reads: bool,
    pressed: Vec<(Vec<u16>, u16)>,
    /// What each Ctrl+V put in the program.
    pasted: Vec<Option<String>>,
    /// What the program does at Ctrl+C.
    answer: Option<Box<dyn Fn()>>,
    events: Vec<(When, Event)>,
}

thread_local! {
    static DESK: RefCell<Desk> = RefCell::new(Desk { front: EDITOR as usize, ..Desk::default() });
}

fn desk<T>(f: impl FnOnce(&mut Desk) -> T) -> T {
    DESK.with_borrow_mut(f)
}

fn happen(when: When) {
    let due: Vec<Event> = desk(|d| {
        let (due, rest) = std::mem::take(&mut d.events).into_iter().partition(|e| e.0 == when);
        d.events = rest;
        due.into_iter().map(|e| e.1).collect()
    });
    due.into_iter().for_each(|f| f());
}

// ------------------------------------------------- setting the scene ----

pub fn at(when: When, f: impl FnOnce() + 'static) {
    desk(|d| d.events.push((when, Box::new(f))));
}

/// `n` more openings from now.
pub fn next_open(n: u32) -> When {
    When::Open(desk(|d| d.opened) + n)
}

pub fn next_close(n: u32) -> When {
    When::Closed(desk(|d| d.opened) + n)
}

pub fn set_front(window: HWND) {
    desk(|d| d.front = window as usize);
}

pub fn lock(locked: bool) {
    desk(|d| d.locked = locked);
}

pub fn hold_a_key(held: bool) {
    desk(|d| d.held = held);
}

/// Windows doesn't let keys through.
pub fn refuse_keys() {
    desk(|d| d.refused = Some(Vec::new()));
}

pub fn refuse_keys_for(vk: u16) {
    desk(|d| d.refused = Some(vec![vk]));
}

/// The program doesn't get to reading what it's told to paste.
pub fn be_slow() {
    desk(|d| d.slow = true);
}

/// What's pasted goes to `PAGE`.
pub fn paste_in_page() {
    desk(|d| d.page_reads = true);
}

pub fn answer_copy(f: impl Fn() + 'static) {
    desk(|d| d.answer = Some(Box::new(f)));
}

/// `program` puts these on the clipboard; `late`: it makes them when asked.
pub fn copies_formats(program: HWND, formats: Vec<(u32, Vec<u8>)>, late: bool) {
    desk(|d| {
        d.seq += 1 + if late { 0 } else { formats.len() as u32 };
        d.owner = program as usize;
        d.formats = formats.into_iter().map(|(f, b)| (f, if late { Data::Late(b) } else { Data::Here(b) })).collect();
    });
}

pub fn copies(program: HWND, text: &str) {
    copies_formats(program, vec![(CF_UNICODETEXT, clip::utf16(text))], false);
}

// ------------------------------------------------- what came of it ----

/// What's on the clipboard, as whoever pastes from it now would get it.
pub fn text() -> Option<String> {
    get(CF_UNICODETEXT).map(|b| clip::text_of(&b))
}

pub fn on_clipboard() -> Vec<(u32, Vec<u8>)> {
    formats().into_iter().filter_map(|f| Some((f, get(f)?))).collect()
}

pub fn pasted() -> Vec<Option<String>> {
    desk(|d| d.pasted.clone())
}

pub fn pressed(vk: u16) -> usize {
    desk(|d| d.pressed.iter().filter(|p| p.1 == vk).count())
}

// --------------------------------------------------- the clipboard ----

pub fn open(_: HWND) -> bool {
    if desk(|d| d.locked) {
        return false;
    }
    let n = desk(|d| {
        assert!(!d.open, "opened twice");
        d.opened += 1;
        d.opened
    });
    happen(When::Open(n));
    desk(|d| d.open = true);
    true
}

pub fn close() {
    let n = desk(|d| {
        d.open = false;
        d.opened
    });
    happen(When::Closed(n));
}

pub fn empty(window: HWND) -> bool {
    desk(|d| {
        assert!(d.open);
        d.formats.clear();
        d.seq += 1;
        d.owner = window as usize;
    });
    true
}

pub fn set(format: u32, bytes: Option<&[u8]>) -> bool {
    desk(|d| {
        d.seq += bytes.is_some() as u32;
        let new = bytes.map_or(Data::Ours, |b| Data::Here(b.to_vec()));
        match d.formats.iter_mut().find(|f| f.0 == format) {
            Some(f) => f.1 = new,
            None => d.formats.push((format, new)),
        }
    });
    true
}

pub fn get(format: u32) -> Option<Vec<u8>> {
    match desk(|d| d.formats.iter().find(|f| f.0 == format).map(|f| f.1.clone()))? {
        Data::Here(b) => Some(b),
        Data::Late(b) => {
            set(format, Some(&b));
            Some(b)
        }
        Data::Ours => {
            clip::render(format);
            desk(|d| d.formats.iter().find(|f| f.0 == format).and_then(|f| match &f.1 {
                Data::Here(b) => Some(b.clone()),
                _ => None,
            }))
        }
    }
}

pub fn formats() -> Vec<u32> {
    desk(|d| d.formats.iter().map(|f| f.0).collect())
}

pub fn has(format: u32) -> bool {
    formats().contains(&format)
}

pub fn seq() -> u32 {
    desk(|d| d.seq)
}

pub fn owner() -> HWND {
    desk(|d| d.owner) as HWND
}

pub fn reader() -> HWND {
    desk(|d| d.reader) as usize as HWND
}

// ------------------------------------------- the keyboard, windows ----

pub fn front() -> HWND {
    desk(|d| d.front) as HWND
}

pub fn children(window: HWND) -> Vec<HWND> {
    if window == EDITOR { vec![PAGE] } else { Vec::new() }
}

pub fn pid_of(window: HWND) -> u32 {
    window as usize as u32
}

pub fn held() -> bool {
    desk(|d| d.held)
}

pub fn press(mods: Vec<u16>, vk: u16) -> bool {
    let ctrl = mods == [VK_CONTROL];
    let refused = desk(|d| {
        d.pressed.push((mods, vk));
        d.refused.as_ref().is_some_and(|r| r.is_empty() || r.contains(&vk))
    });
    if refused {
        return false;
    }
    if ctrl && vk == b'C' as u16 {
        if let Some(f) = desk(|d| d.answer.take()) {
            f();
            desk(|d| d.answer = Some(f));
        }
    }
    if ctrl && vk == b'V' as u16 {
        happen(When::Pasted);
        let got = if desk(|d| d.slow) {
            None
        } else {
            desk(|d| d.reader = if d.page_reads { PAGE as usize } else { d.front } as u32);
            text()
        };
        desk(|d| {
            d.reader = 0;
            d.pasted.push(got);
        });
    }
    true
}
