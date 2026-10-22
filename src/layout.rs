//! Layout tables are read from Windows itself: for every physical key we ask
//! ToUnicodeEx what the layout produces in the four states
//! plain / shift / caps / caps+shift. Nothing is hardcoded.

use std::collections::HashMap;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn load(id: &str) -> Layout {
        let w: Vec<u16> = id.encode_utf16().chain([0]).collect();
        let hkl = unsafe { LoadKeyboardLayoutW(w.as_ptr(), KLF_NOTELLSHELL) };
        assert!(!hkl.is_null());
        Layout::load(hkl)
    }

    const EN_PLAIN: &str = "`1234567890-=qwertyuiop[]\\asdfghjkl;'zxcvbnm,./";
    const EN_SHIFT: &str = "~!@#$%^&*()_+QWERTYUIOP{}|ASDFGHJKL:\"ZXCVBNM<>?";
    const HE_PLAIN: &str = ";1234567890-=/'קראטוןםפ][\\שדגכעיחלךף,זסבהנמצתץ.";
    const HE_SHIFT: &str = "~!@#$%^&*)(_+QWERTYUIOP}{|ASDFGHJKL:\"ZXCVBNM><?";

    #[test]
    fn os_tables_match_reference() {
        let en = load("00000409");
        let he = load("0002040D");
        assert_eq!(en.row(false, false), EN_PLAIN);
        assert_eq!(en.row(true, false), EN_SHIFT);
        assert_eq!(he.row(false, false), HE_PLAIN);
        assert_eq!(he.row(true, false), HE_SHIFT);
    }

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
}
