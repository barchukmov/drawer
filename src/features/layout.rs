//! Layout tables are read from Windows itself: for every physical key we ask
//! ToUnicodeEx what the layout produces in the four states
//! plain / shift / caps / caps+shift. Nothing is hardcoded.
//!
//! On that stand the two shortcuts that retype a selection as another
//! keyboard would have ([`run`]), and then switch the keyboard to it.

use crate::core::commands::Ctx;
use crate::base::notices::Problem;
use crate::core::content::{Content, Origin};
use crate::core::delivery::{self, Baseline, Outcome, Record, Request, To};
use crate::core::selection;
use crate::core::steps;
use crate::core::text::{Cancel, Change, Keyboard, StepContext};
use crate::actions;
use crate::platform::wait::pump_for;
use crate::platform::window::{pid_of, process_name};
use crate::{keys, log};
use std::cell::Cell;
use std::collections::HashMap;
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GetWindowThreadProcessId, PostMessageW, GUITHREADINFO, WM_INPUTLANGCHANGEREQUEST};

pub type Hkl = HKL;

pub const LANG_ENGLISH: u16 = 0x09;
pub const LANG_HEBREW: u16 = 0x0D;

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

/// What the layouts of Windows mean for [`Mode::Lang`], for the user.
pub fn says_pair() -> String {
    let has = |l| installed().iter().any(|&h| lang(h) == l);
    let missing = match (has(LANG_ENGLISH), has(LANG_HEBREW)) {
        (true, true) => return "Both keyboards are in Windows. With more than one for a language, it's the one you used last.".into(),
        (true, false) => "Hebrew isn't",
        (false, true) => "English isn't",
        (false, false) => "Neither is",
    };
    format!("{missing} among the keyboards in Windows, so there's nothing to swap to. Add it in Windows Settings, under Language.")
}

// ----------------------------------------------- the wrong keyboard ----

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// Retype the text on the other language's layout, with Caps Lock off.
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

/// None for a layout that's neither English nor Hebrew, or if the other one
/// isn't installed.
pub fn destination(k: &Keyboard, mode: Mode) -> Option<Destination> {
    let to = match (mode, lang(k.source as Hkl)) {
        (Mode::Caps, _) => return Some(Destination { layout: k.source, caps: !k.caps }),
        // Caps Lock on the Hebrew layout types English letters.
        (Mode::Lang, _) if k.caps => LANG_HEBREW,
        (Mode::Lang, LANG_ENGLISH) => LANG_HEBREW,
        (Mode::Lang, LANG_HEBREW) => LANG_ENGLISH,
        _ => return None,
    };
    let layout = *k.others.iter().find(|&&h| lang(h as Hkl) == to)?;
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
    /// The Hebrew and the English layout that were last used.
    static LAST: Cell<[isize; 2]> = const { Cell::new([0; 2]) };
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
    let mut last = LAST.get();
    match lang(source) {
        LANG_HEBREW => last[0] = source as isize,
        LANG_ENGLISH => last[1] = source as isize,
        _ => {}
    }
    LAST.set(last);
    let all = installed().into_iter().map(|h| h as isize);
    let (mut others, rest): (Vec<isize>, Vec<isize>) = all.partition(|h| last.contains(h));
    others.extend(rest);
    Keyboard { source: source as isize, caps: caps_on(thread), others }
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
    let (follow, trouble) = retype_selection(c, &k, &to, mode, since)?;
    if !follow {
        return Ok(());
    }
    if k.caps != to.caps {
        keys::toggle_caps();
    }
    if to.layout != k.source {
        unsafe { PostMessageW(focus, WM_INPUTLANGCHANGEREQUEST, 0, to.layout) };
    }
    log!("{app}: done in {} ms", t0.elapsed().as_millis());
    trouble.map_or(Ok(()), Err)
}

/// Whether the keyboard should follow: the text is as it should be now. Once
/// it was pasted that's so, whatever happened after; that comes with it.
fn retype_selection(c: &Ctx, k: &Keyboard, to: &Destination, mode: Mode, since: Baseline) -> Result<(bool, Option<Problem>), Problem> {
    let mut got = selection::copy(c)?;
    if got.as_ref().is_none_or(|(text, line)| text.is_empty() || *line) {
        if !keys::select_line(c.target) {
            return Err("Could not select the line in the original window".into());
        }
        pump_for(30);
        got = selection::copy(c)?;
    }
    let Some((text, _)) = got.filter(|(t, _)| !t.is_empty()) else {
        return Ok((false, None));
    };
    let step = steps::find(mode.step()).ok_or("There's no such command")?;
    let context = StepContext { progress: &|_| {}, cancel: &Cancel::default(), keyboard: Some(k) };
    let Change::Changed(new) = (step.run)(&text, &context)? else {
        selection::require_target(c.target)?;
        return Ok((true, None));
    };
    let outcome = delivery::deliver(c.hwnd, Request {
        what: step.words.result,
        content: Content::plain(new, Origin::Unknown),
        to: To::Swap(c.into(), to.layout as u32 & 0xFFFF),
        since,
        history: Record::History,
    });
    match outcome {
        Outcome::Pasted { .. } => Ok((true, None)),
        other if other.pasted() => Ok((true, Some(other.notice("Retyped").0))),
        other => Err(other.notice("").0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(id: &str) -> Layout {
        let w = crate::platform::wide(id);
        let hkl = unsafe { LoadKeyboardLayoutW(w.as_ptr(), KLF_NOTELLSHELL) };
        assert!(!hkl.is_null());
        Layout::load(hkl)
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
        // With Caps Lock on, Latin letters came from either: Hebrew was meant.
        assert_eq!(destination(&on(EN, true), Mode::Lang), to(HE, false));
        assert_eq!(destination(&on(HE, true), Mode::Lang), to(HE, false));
        assert_eq!(destination(&on(GERMAN, false), Mode::Lang), None);
        assert_eq!(destination(&Keyboard { others: vec![EN], ..on(EN, false) }, Mode::Lang), None);
        for (source, caps) in [(EN, true), (HE, false), (GERMAN, false)] {
            assert_eq!(destination(&on(source, caps), Mode::Caps), to(source, !caps));
        }
        // The one used last is offered first.
        assert_eq!(destination(&Keyboard { others: vec![0x0C0D, HE], ..on(EN, false) }, Mode::Lang), to(0x0C0D, false));
    }

    /// Retypes what `selected` answers to each Ctrl+C, with Caps Lock flipped.
    fn flip(selected: impl Fn() + 'static) -> Result<(bool, Option<Problem>), Problem> {
        let en = unsafe { LoadKeyboardLayoutW(crate::platform::wide("00000409").as_ptr(), KLF_NOTELLSHELL) } as isize;
        let k = Keyboard { source: en, caps: true, others: vec![en] };
        fake::copies(OTHER, "mine");
        fake::answer_copy(selected);
        let c = Ctx { hwnd: TRAY, target: EDITOR, vk: 0 };
        retype_selection(&c, &k, &destination(&k, Mode::Caps).unwrap(), Mode::Caps, Baseline::now())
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
