//! Layout tables are read from Windows itself: for every physical key we ask
//! ToUnicodeEx what the layout produces in the four states
//! plain / shift / caps / caps+shift. Nothing is hardcoded.
//!
//! On that stand the two shortcuts that retype a selection as another
//! keyboard would have ([`run`]), and then switch the keyboard to it.

use crate::core::commands::Ctx;
use crate::base::notices::Problem;
use crate::core::content::{Content, Origin};
use crate::core::delivery::{self, Baseline, Outcome, Record, Request, To, Why};
use crate::core::selection;
use crate::core::steps;
use crate::core::text::{Cancel, Change, Keyboard, StepContext};
use crate::core::timing::{self, Seen, Waits};
use crate::actions;
use crate::platform::wait::pump_for;
use crate::platform::window::{pid_of, process_name};
use crate::settings::{self, Settings};
use crate::{keys, log};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GetWindowThreadProcessId, PostMessageW, GUITHREADINFO, WM_INPUTLANGCHANGEREQUEST};

pub type Hkl = HKL;

/// For a program that didn't answer Ctrl+C at first.
const PATIENCE_MS: u64 = if cfg!(test) { 20 } else { 1000 };

/// Physical typing keys by scan code. Letter rows come first so that when two
/// keys produce the same character (Hebrew+Caps: both ` and ; give ";"), the
/// letter-block key wins.
const SCANCODES: &[u32] = &[
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, // q .. ]
    0x2B, // backslash
    0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, // a .. '
    0x2C, 0x2D, 0x2E, 0x2F, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, // z .. /
    0x29, // backtick
    0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, // 1 .. =
    0x56, // ISO key between LShift and Z
];

const ST_SHIFT: usize = 1;
const ST_CAPS: usize = 2;

pub struct Layout {
    /// out[state][key index]; state = shift | caps<<1
    pub out: [Vec<Option<String>>; 4],
}

pub fn lang(hkl: Hkl) -> u16 {
    (hkl as usize & 0x3FF) as u16
}

impl Layout {
    pub fn load(hkl: Hkl) -> Layout {
        let mut out: [Vec<Option<String>>; 4] = Default::default();
        for (state, row) in out.iter_mut().enumerate() {
            let mut ks = [0u8; 256];
            if state & ST_SHIFT != 0 {
                ks[VK_SHIFT as usize] = 0x80;
                ks[VK_LSHIFT as usize] = 0x80;
            }
            if state & ST_CAPS != 0 {
                ks[VK_CAPITAL as usize] = 0x01;
            }
            for &sc in SCANCODES {
                row.push(unsafe { key_output(hkl, sc, &ks) });
            }
        }
        Layout { out }
    }

    /// Whether Caps Lock types other letters rather than capitals, as on the
    /// Hebrew layouts, where they're Latin.
    fn caps_is_another_alphabet(&self) -> bool {
        let letter = |s: &Option<String>| s.as_ref().filter(|s| s.chars().all(char::is_alphabetic)).map(|s| s.to_lowercase());
        let keys: Vec<bool> = self.out[0].iter().zip(&self.out[ST_CAPS]).filter_map(|(plain, caps)| Some(letter(plain)? != letter(caps)?)).collect();
        keys.iter().filter(|other| **other).count() * 2 > keys.len()
    }

    pub fn row(&self, shift: bool, caps: bool) -> String {
        let st = shift as usize | (caps as usize) << 1;
        let mut order: Vec<usize> = (0..SCANCODES.len()).collect();
        // print in physical keyboard order: ` 1..= q..\ a..' z../
        order.sort_by_key(|&i| visual_pos(SCANCODES[i]));
        order
            .iter()
            .filter(|&&i| SCANCODES[i] != 0x56)
            .map(|&i| self.out[st][i].clone().unwrap_or_else(|| "_".into()))
            .collect()
    }
}

fn visual_pos(sc: u32) -> u32 {
    match sc {
        0x29 => 0,
        0x02..=0x0D => sc,
        0x10..=0x1B => sc + 0x10,
        0x2B => 0x2C,
        0x1E..=0x28 => sc + 0x20,
        0x2C..=0x35 => sc + 0x30,
        _ => 0x100 + sc,
    }
}

unsafe fn key_output(hkl: Hkl, sc: u32, ks: &[u8; 256]) -> Option<String> {
    let vk = MapVirtualKeyExW(sc, MAPVK_VSC_TO_VK_EX, hkl);
    if vk == 0 {
        return None;
    }
    let mut buf = [0u16; 16];
    // flag 0x4: do not touch the kernel dead-key state
    let n = ToUnicodeEx(vk, sc, ks.as_ptr(), buf.as_mut_ptr(), buf.len() as i32, 0x4, hkl);
    if n <= 0 {
        return None; // nothing, or a dead key
    }
    let s = String::from_utf16_lossy(&buf[..n as usize]);
    if s.chars().any(|c| (c as u32) < 0x20) {
        return None;
    }
    Some(s)
}

/// Converts `text` as if every character had been typed on `src` with
/// `src_caps`, and the same keys (same shift) were pressed again on `dst` with
/// `dst_caps`. Characters `src` cannot produce pass through unchanged.
pub fn convert(text: &str, src: &Layout, src_caps: bool, dst: &Layout, dst_caps: bool) -> String {
    let mut map: HashMap<&str, (usize, bool)> = HashMap::new();
    let mut max_len = 1;
    for shift in [false, true] {
        let st = shift as usize | (src_caps as usize) << 1;
        for (i, s) in src.out[st].iter().enumerate() {
            if let Some(s) = s {
                max_len = max_len.max(s.chars().count());
                map.entry(s.as_str()).or_insert((i, shift));
            }
        }
    }

    let chars: Vec<char> = text.chars().collect();
    let mut res = String::with_capacity(text.len());
    let mut pos = 0;
    'outer: while pos < chars.len() {
        for len in (1..=max_len.min(chars.len() - pos)).rev() {
            let cand: String = chars[pos..pos + len].iter().collect();
            if let Some(&(i, shift)) = map.get(cand.as_str()) {
                match &dst.out[shift as usize | (dst_caps as usize) << 1][i] {
                    Some(t) => res.push_str(t),
                    None => res.push_str(&cand),
                }
                pos += len;
                continue 'outer;
            }
        }
        res.push(chars[pos]);
        pos += 1;
    }
    res
}

pub fn installed() -> Vec<Hkl> {
    unsafe {
        let n = GetKeyboardLayoutList(0, std::ptr::null_mut());
        let mut v = vec![std::ptr::null_mut(); n.max(0) as usize];
        let n = GetKeyboardLayoutList(n, v.as_mut_ptr());
        v.truncate(n.max(0) as usize);
        v
    }
}

/// The languages there are to swap between, for the user.
pub fn says_installed() -> String {
    let mut names: Vec<String> = Vec::new();
    for h in installed() {
        let name = language(h);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if installed().len() < 2 {
        names.push("add another in Windows Settings → Language".into());
    }
    names.join(", ")
}

/// "Hebrew", in English like the rest of Drawer.
fn language(hkl: Hkl) -> String {
    use windows_sys::Win32::Globalization::{GetLocaleInfoW, LOCALE_SENGLISHLANGUAGENAME};
    let mut buf = [0u16; 128];
    let n = unsafe { GetLocaleInfoW(hkl as usize as u32 & 0xFFFF, LOCALE_SENGLISHLANGUAGENAME, buf.as_mut_ptr(), buf.len() as i32) };
    if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]) } else { format!("{:04X}", hkl as usize & 0xFFFF) }
}

// ----------------------------------------------- the wrong keyboard ----

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// Retype the text on another language's layout, with Caps Lock off.
    Lang,
    /// Retype the text on the same layout with Caps Lock flipped.
    Caps,
}

impl Mode {
    /// The text step that does it.
    fn step(self) -> &'static str {
        match self {
            Mode::Lang => actions::LAYOUT_SWAP,
            Mode::Caps => actions::CAPS_SWAP,
        }
    }
}

/// The keyboard a text should have been typed on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Destination {
    pub layout: isize,
    pub caps: bool,
}

/// None if there's no other layout to go to.
pub fn destination(k: &Keyboard, mode: Mode) -> Option<Destination> {
    if mode == Mode::Caps {
        return Some(Destination { layout: k.source, caps: !k.caps });
    }
    // Typed on this very layout, with Caps Lock on by mistake.
    if k.caps && Layout::load(k.source as Hkl).caps_is_another_alphabet() {
        return Some(Destination { layout: k.source, caps: false });
    }
    let others = || k.others.iter().filter(|&&h| h != k.source);
    let layout = *others().find(|&&h| lang(h as Hkl) != lang(k.source as Hkl)).or_else(|| others().next())?;
    Some(Destination { layout, caps: false })
}

/// As if typed on the other layout, with Caps Lock off.
pub fn swap(text: &str, keyboard: &Keyboard) -> Change {
    retype(text, keyboard, Mode::Lang)
}

/// As if typed on the same layout with Caps Lock the other way.
pub fn flip_caps(text: &str, keyboard: &Keyboard) -> Change {
    retype(text, keyboard, Mode::Caps)
}

fn retype(text: &str, k: &Keyboard, mode: Mode) -> Change {
    let Some(to) = destination(k, mode) else { return Change::Unchanged };
    let new = convert(text, &Layout::load(k.source as Hkl), k.caps, &Layout::load(to.layout as Hkl), to.caps);
    if new == text { Change::Unchanged } else { Change::Changed(new) }
}

// ---------------------------------------------------- the shortcuts ----

thread_local! {
    /// The layouts seen here, the one used last first.
    static LAST: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

pub fn lang_swap(c: &Ctx) -> Result<(), Problem> {
    run(c, Mode::Lang)
}

pub fn caps_swap(c: &Ctx) -> Result<(), Problem> {
    run(c, Mode::Caps)
}

/// Of a window's thread.
fn keyboard_of(thread: u32) -> Keyboard {
    let source = unsafe { GetKeyboardLayout(thread) };
    let all = installed().into_iter().map(|h| h as isize).collect();
    let others = LAST.with_borrow_mut(|last| others(last, source as isize, all));
    Keyboard { source: source as isize, caps: caps_on(thread), others }
}

/// The other layouts of `all`, the ones used last first, now that `source` is used.
fn others(last: &mut Vec<isize>, source: isize, mut all: Vec<isize>) -> Vec<isize> {
    last.retain(|h| *h != source);
    all.retain(|h| *h != source);
    all.sort_by_key(|h| last.iter().position(|l| l == h).unwrap_or(usize::MAX));
    last.insert(0, source);
    all
}

fn caps_on(target_tid: u32) -> bool {
    unsafe {
        let me = GetCurrentThreadId();
        let attached = AttachThreadInput(me, target_tid, 1) != 0;
        let on = GetKeyState(VK_CAPITAL as i32) & 1 != 0;
        if attached {
            AttachThreadInput(me, target_tid, 0);
        }
        on
    }
}

/// The control that types, in `window`.
fn focus_in(window: HWND, thread: u32) -> HWND {
    unsafe {
        let mut gti: GUITHREADINFO = std::mem::zeroed();
        gti.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(thread, &mut gti) != 0 && !gti.hwndFocus.is_null() { gti.hwndFocus } else { window }
    }
}

/// The last swap, to tell whether it's asked for again because nothing came of it.
struct Last {
    window: isize,
    app: String,
    mode: Mode,
    keyboard: Keyboard,
    to: Destination,
    text: String,
    new: String,
    waits: Waits,
    at: Instant,
}

/// So long after, the same text is more likely typed anew.
const AGAIN: Duration = Duration::from_secs(15);

thread_local! {
    static LAST_SWAP: RefCell<Option<Last>> = const { RefCell::new(None) };
}

/// The last swap, if this text shows that it didn't land: it's still as it was,
/// though the keyboard went along. Typed anew, it would be on the old one.
fn not_landed(window: HWND, mode: Mode, k: &Keyboard, text: &str) -> Option<Last> {
    let last = LAST_SWAP.take()?;
    let same = last.window == window as isize && last.mode == mode && last.at.elapsed() < AGAIN && (k.source, k.caps) == (last.to.layout, last.to.caps);
    (same && text.contains(last.text.trim()) && !text.contains(last.new.trim())).then_some(last)
}

fn run(c: &Ctx, mode: Mode) -> Result<(), Problem> {
    let since = Baseline::now();
    selection::wait_for_target(c)?;
    let t0 = Instant::now();
    let thread = unsafe { GetWindowThreadProcessId(c.target, std::ptr::null_mut()) };
    let focus = focus_in(c.target, thread);
    let app = process_name(pid_of(c.target));
    let k = keyboard_of(thread);
    let Some(to) = destination(&k, mode) else {
        log!("{app}: no layout to swap to from {:08X}", k.source);
        return Ok(());
    };
    log!("{app}: {mode:?} src {:08X} caps={} -> dst {:08X} caps={}", k.source, k.caps, to.layout, to.caps);
    // As soon as it's pasted, as the user may type on; back if nothing came of it.
    let now = Cell::new(Destination { layout: k.source, caps: k.caps });
    let follow = |to: Destination| {
        let before = now.replace(to);
        if before.caps != to.caps {
            keys::toggle_caps();
        }
        if before.layout != to.layout {
            unsafe { PostMessageW(focus, WM_INPUTLANGCHANGEREQUEST, 0, to.layout) };
        }
    };
    let swapped = retype_selection(c, &app, &k, &to, mode, since, &follow);
    match &swapped {
        Ok(Some((to, _))) => follow(*to),
        _ => follow(Destination { layout: k.source, caps: k.caps }),
    }
    let Some((_, trouble)) = swapped? else { return Ok(()) };
    log!("{app}: done in {} ms", t0.elapsed().as_millis());
    trouble.map_or(Ok(()), Err)
}

/// The selection, or the line without one. None: there's no text in it.
fn read(c: &Ctx, wait: u64, seen: &mut Seen) -> Result<Option<String>, Problem> {
    let mut copy = |wait| {
        let t = Instant::now();
        let got = selection::copy_timed(c, wait)?;
        if got.is_some() {
            seen.answers.push(t.elapsed().as_millis() as u64);
        }
        Ok::<_, Problem>(got)
    };
    let mut got = copy(wait)?;
    if got.as_ref().is_none_or(|(text, line)| text.is_empty() || *line) {
        if !keys::select_line(c.target) {
            return Err("Could not select the line in the original window".into());
        }
        pump_for(30);
        got = copy(wait)?;
        if got.is_none() {
            // Not even that: it may only be slow today.
            got = copy((wait * 3).max(PATIENCE_MS))?;
        }
        if got.is_none() {
            return Err("Nothing to retype".into());
        }
    }
    Ok(got.map(|(text, _)| text).filter(|t| !t.is_empty()))
}

/// Where the keyboard should go: the text is as it should be now. Once it was
/// pasted that's so, whatever happened after; that comes with it. None: it stays.
/// `follow` is told where as soon as the paste is on its way.
fn retype_selection(c: &Ctx, app: &str, k: &Keyboard, to: &Destination, mode: Mode, since: Baseline, follow: &dyn Fn(Destination)) -> Result<Option<(Destination, Option<Problem>)>, Problem> {
    let cfg = settings::get();
    let (mut waits, mut check) = timing::waits(app, &cfg);
    let mut seen = Seen::default();
    let Some(text) = read(c, waits.copy, &mut seen)? else { return Ok(None) };
    let (mut k, mut to) = (k.clone(), *to);
    if let Some(last) = not_landed(c.target, mode, &k, &text) {
        // The keyboard followed it, so by that this would go the wrong way.
        (k, to) = (last.keyboard, last.to);
        timing::failed(&last.app, last.waits, &Seen::default(), "The paste didn't land, it was asked for again");
        (waits, check) = timing::waits(app, &cfg);
    }
    let step = steps::find(mode.step()).ok_or("There's no such command")?;
    let context = StepContext { progress: &|_| {}, cancel: &Cancel::default(), keyboard: Some(&k) };
    let Change::Changed(new) = (step.run)(&text, &context)? else {
        selection::require_target(c.target)?;
        return Ok(Some((to, None)));
    };
    let paste = |waits: Waits| {
        let request = Request {
            what: step.words.result,
            content: Content::plain(new.clone(), Origin::Unknown),
            to: To::Swap(c.into(), to.layout as u32 & 0xFFFF),
            since,
            history: Record::History,
        };
        delivery::deliver_with(c.hwnd, request, &Settings { ready_ms: waits.before, post_ms: waits.after, ..cfg.clone() }, &|| follow(to))
    };
    let mut outcome = paste(waits);
    // Copying again tells: what was pasted isn't selected any more. Not while the
    // user types on, whose keys would mix with it.
    let still_selected = || !keys::any_held(c.vk) && matches!(selection::copy_timed(c, waits.copy), Ok(Some((t, _))) if t == text);
    if outcome == (Outcome::Pasted { on_clipboard: false }) && check && still_selected() {
        timing::failed(app, waits, &seen, "The paste didn't land");
        seen = Seen::default();
        waits = timing::waits(app, &cfg).0;
        outcome = paste(waits);
    }
    if outcome.pasted() {
        timing::landed(app, waits, &seen);
        LAST_SWAP.set(Some(Last { window: c.target as isize, app: app.into(), mode, keyboard: k, to, text, new: new.clone(), waits, at: Instant::now() }));
    } else if matches!(outcome, Outcome::Held(_, Why::NotRead)) {
        timing::failed(app, waits, &seen, Why::NotRead.says());
    }
    match outcome {
        Outcome::Pasted { .. } => Ok(Some((to, None))),
        other if other.pasted() => Ok(Some((to, Some(other.notice("Retyped").0)))),
        other => Err(other.notice("").0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(id: &str) -> Hkl {
        let w = crate::platform::wide(id);
        let hkl = unsafe { LoadKeyboardLayoutW(w.as_ptr(), KLF_NOTELLSHELL) };
        assert!(!hkl.is_null());
        hkl
    }

    fn load(id: &str) -> Layout {
        Layout::load(loaded(id))
    }

    const EN_PLAIN: &str = "`1234567890-=qwertyuiop[]\\asdfghjkl;'zxcvbnm,./";
    const EN_SHIFT: &str = "~!@#$%^&*()_+QWERTYUIOP{}|ASDFGHJKL:\"ZXCVBNM<>?";
    const HE_PLAIN: &str = ";1234567890-=/'קראטוןםפ][\\שדגכעיחלךף,זסבהנמצתץ.";
    const HE_SHIFT: &str = "~!@#$%^&*)(_+QWERTYUIOP}{|ASDFGHJKL:\"ZXCVBNM><?";

    #[test]
    fn english_to_hebrew() {
        let (en, he) = (load("00000409"), load("0002040D"));
        assert_eq!(convert("akuo", &en, false, &he, false), "שלום");
        assert_eq!(convert(EN_PLAIN, &en, false, &he, false), HE_PLAIN);
        assert_eq!(convert(EN_SHIFT, &en, false, &he, false), HE_SHIFT);
        assert_eq!(convert("(akuo)", &en, false, &he, false), ")שלום(");
        assert_eq!(convert("akuo 👋\r\n\tt,s", &en, false, &he, false), "שלום 👋\r\n\tאתד");
    }

    #[test]
    fn hebrew_to_english() {
        let (en, he) = (load("00000409"), load("0002040D"));
        assert_eq!(convert("שלום", &he, false, &en, false), "akuo");
        assert_eq!(convert(HE_PLAIN, &he, false, &en, false), EN_PLAIN);
        assert_eq!(convert(HE_SHIFT, &he, false, &en, false), EN_SHIFT);
        // characters Hebrew cannot type stay
        assert_eq!(convert("₪€ é", &he, false, &en, false), "₪€ é");
    }

    #[test]
    fn caps_goes_to_hebrew() {
        let (en, he) = (load("00000409"), load("0002040D"));
        // Hebrew layout + caps: punctuation is English, letters uppercase
        assert_eq!(convert("AKUO; ,", &he, true, &he, false), "שלוםף ת");
        // English layout + caps
        assert_eq!(convert("AKUO", &en, true, &he, false), "שלום");
    }

    #[test]
    fn caps_flip_keeps_layout() {
        let (en, he) = (load("00000409"), load("0002040D"));
        // typed with caps on by mistake -> as if caps were off
        assert_eq!(convert("hELLO wORLD 1!", &en, true, &en, false), "Hello World 1!");
        assert_eq!(convert("Hello", &en, false, &en, true), "hELLO");
        // Hebrew layout: caps on gives Latin capitals on the letter keys
        assert_eq!(convert("AKUO", &he, true, &he, false), "שלום");
        assert_eq!(convert("שלום", &he, false, &he, true), "AKUO");
    }

    #[test]
    fn mixed_relies_on_source_layout() {
        let (en, he) = (load("00000409"), load("0002040D"));
        assert_eq!(convert("שלום akuo", &en, false, &he, false), "שלום שלום");
        assert_eq!(convert("שלום akuo", &he, false, &en, false), "akuo akuo");
    }

    // ------------------------------------------------ the shortcuts ----

    use crate::clip;
    use crate::platform::fake::{self, When, EDITOR, OTHER, TRAY};

    const EN: isize = 0x0409_0409;
    const HE: isize = 0xF03D_040D;
    const GERMAN: isize = 0x0407_0407;

    fn on(source: isize, caps: bool) -> Keyboard {
        Keyboard { source, caps, others: vec![HE, EN] }
    }

    #[test]
    fn where_each_keyboard_goes() {
        let to = |layout, caps| Some(Destination { layout, caps });
        assert_eq!(destination(&on(EN, false), Mode::Lang), to(HE, false));
        assert_eq!(destination(&on(HE, false), Mode::Lang), to(EN, false));
        assert_eq!(destination(&on(GERMAN, false), Mode::Lang), to(HE, false));
        // With Caps Lock on, Latin letters came from either: Hebrew was meant.
        let (en, he) = (loaded("00000409") as isize, loaded("0002040D") as isize);
        let on_real = |source| Keyboard { source, caps: true, others: vec![en, he] };
        assert_eq!(destination(&on_real(en), Mode::Lang), to(he, false));
        assert_eq!(destination(&on_real(he), Mode::Lang), to(he, false));
        assert_eq!(destination(&Keyboard { others: vec![EN], ..on(EN, false) }, Mode::Lang), None);
        for (source, caps) in [(EN, true), (HE, false), (GERMAN, false)] {
            assert_eq!(destination(&on(source, caps), Mode::Caps), to(source, !caps));
        }
        // One of the same language is better than none.
        assert_eq!(destination(&Keyboard { others: vec![0x0809_0409, HE], ..on(EN, false) }, Mode::Lang), to(HE, false));
        assert_eq!(destination(&Keyboard { others: vec![0x0809_0409], ..on(EN, false) }, Mode::Lang), to(0x0809_0409, false));
        // The one used last is offered first.
        assert_eq!(destination(&Keyboard { others: vec![0x0C0D, HE], ..on(EN, false) }, Mode::Lang), to(0x0C0D, false));
    }

    #[test]
    fn it_goes_back_to_the_layout_used_before() {
        let (mut last, all) = (Vec::new(), vec![1, 2, 3]);
        assert_eq!(others(&mut last, 1, all.clone()), [2, 3]);
        assert_eq!(others(&mut last, 3, all.clone()), [1, 2]);
        assert_eq!(others(&mut last, 2, all.clone()), [3, 1]);
        assert_eq!(others(&mut last, 2, all), [3, 1]);
    }

    /// Retypes what `selected` answers to each Ctrl+C, with Caps Lock flipped.
    fn flip(selected: impl Fn() + 'static) -> Result<(bool, Option<Problem>), Problem> {
        let k = caps_on_english();
        fake::copies(OTHER, "mine");
        // What was pasted over isn't selected any more.
        let before = fake::pasted().len();
        fake::answer_copy(move || if fake::pasted().len() == before { selected() });
        LAST_SWAP.set(None);
        flip_again(&k).map(|to| to.map_or((false, None), |(_, trouble)| (true, trouble)))
    }

    fn flip_again(k: &Keyboard) -> Result<Option<(Destination, Option<Problem>)>, Problem> {
        let c = Ctx { hwnd: TRAY, target: EDITOR, vk: 0 };
        retype_selection(&c, "test.exe", k, &destination(k, Mode::Caps).unwrap(), Mode::Caps, Baseline::now(), &|_| {})
    }

    #[test]
    fn a_selection_is_retyped_and_the_clipboard_given_back() {
        assert_eq!(flip(|| fake::copies(EDITOR, "hELLO")), Ok((true, None)));
        assert_eq!((fake::pasted(), fake::text().as_deref()), (vec![Some("Hello".into())], Some("mine")));
        // Nothing to change in it, but the keyboard is still the wrong one.
        assert_eq!(flip(|| fake::copies(EDITOR, "123")), Ok((true, None)));
        assert_eq!((fake::pasted().len(), fake::text().as_deref()), (1, Some("mine")));
    }

    #[test]
    fn without_a_selection_it_is_the_line() {
        let selected = |line: &'static str| {
            let before = fake::pressed(VK_END);
            move || fake::copies(EDITOR, if fake::pressed(VK_END) > before { line } else { "" })
        };
        assert_eq!(flip(selected("a LINE")), Ok((true, None)));
        assert_eq!(fake::pasted(), [Some("A line".into())]);
        // There's none either: the keyboard stays, too.
        assert_eq!(flip(selected("")), Ok((false, None)));
        assert_eq!((fake::pasted().len(), fake::text().as_deref()), (1, Some("mine")));
    }

    fn caps_on_english() -> Keyboard {
        let en = unsafe { LoadKeyboardLayoutW(crate::platform::wide("00000409").as_ptr(), KLF_NOTELLSHELL) } as isize;
        Keyboard { source: en, caps: true, others: vec![en] }
    }

    #[test]
    fn a_paste_that_does_not_land_is_done_again_with_longer_waits() {
        fake::copies(OTHER, "mine");
        // The first Ctrl+V is lost: the text stays selected.
        fake::answer_copy(|| if fake::pasted().len() < 2 { fake::copies(EDITOR, "hELLO") });
        let before = timing::waits("test.exe", &settings::get()).0;
        assert!(matches!(flip_again(&caps_on_english()), Ok(Some((_, None)))));
        assert_eq!((fake::pasted(), fake::text().as_deref()), (vec![Some("Hello".into()); 2], Some("mine")));
        // Longer at first, then shorter again as that one landed.
        assert!(timing::waits("test.exe", &settings::get()).0.before > before.before);
    }

    /// The keyboard went along with a paste that didn't land. Asked for again,
    /// it's the same text that's wanted, not that one swapped the other way.
    #[test]
    fn asked_again_for_the_same_text_it_goes_the_same_way() {
        assert_eq!(flip(|| fake::copies(EDITOR, "hELLO")), Ok((true, None)));
        let now = Keyboard { caps: false, ..caps_on_english() };
        let n = fake::pasted().len();
        fake::answer_copy(move || if fake::pasted().len() == n { fake::copies(EDITOR, "hELLO") });
        let (to, _) = flip_again(&now).unwrap().unwrap();
        assert!(!to.caps);
        assert_eq!(fake::pasted(), vec![Some("Hello".into()); 2]);
        // The same text typed anew isn't that: it's on the old keyboard.
        let waits = || timing::waits("test.exe", &settings::get()).0.before;
        let (n, before) = (fake::pasted().len(), waits());
        fake::answer_copy(move || if fake::pasted().len() == n { fake::copies(EDITOR, "hELLO") });
        assert!(!flip_again(&caps_on_english()).unwrap().unwrap().0.caps);
        assert!(waits() < before);
        // And what did land can be swapped back.
        let n = fake::pasted().len();
        fake::answer_copy(move || if fake::pasted().len() == n { fake::copies(EDITOR, "Hello") });
        assert!(flip_again(&now).unwrap().unwrap().0.caps);
        assert_eq!(fake::pasted().last().unwrap().as_deref(), Some("hELLO"));
    }

    #[test]
    fn a_program_that_copies_nothing_is_told() {
        fake::copies(OTHER, "mine");
        fake::answer_copy(|| {});
        assert!(flip_again(&caps_on_english()).unwrap_err().text.contains("Nothing to retype"));
        assert_eq!((fake::pasted().len(), fake::text().as_deref()), (0, Some("mine")));
    }

    #[test]
    fn the_keyboard_follows_only_what_was_pasted() {
        // Pasted, though the clipboard can't be given back then. Said so.
        fake::at(When::Pasted, || fake::lock(true));
        let (follow, trouble) = flip(|| fake::copies(EDITOR, "hELLO")).unwrap();
        assert!(follow && trouble.unwrap().text.contains("Could not restore your clipboard"));
        fake::lock(false);
        assert_eq!(fake::pasted().len(), 1);

        // Not pasted: said so, with the text to copy; the clipboard is as it was.
        fake::refuse_keys_for(b'V' as u16);
        let e = flip(|| fake::copies(EDITOR, "hELLO")).unwrap_err();
        assert!(matches!(e.button, Some(crate::base::notices::Button::CopyHeld(_))));
        assert_eq!((fake::pasted().len(), fake::text().as_deref()), (1, Some("mine")));
        assert!(!clip::borrowed());
    }
}
