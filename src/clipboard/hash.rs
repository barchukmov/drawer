//! What tells that something was copied before. It's kept in the list, so it
//! has to come out the same in every build. Rust's `DefaultHasher`, which the
//! first builds used, promises no such thing: this is what it was then, bit for
//! bit, so what they saved still counts.

use super::picture::Copied;

/// SipHash-1-3 without a key, of what `Copied::feed` gives it. Another way
/// to do it needs another number here, and a new row then says so (`hash_v`).
pub(super) const VERSION: u64 = 1;

/// Only those of one version can be the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Hash {
    pub version: u64,
    pub value: u64,
}

impl Copied {
    /// Of the text alone, whatever formatting it had; of the files, in their
    /// order; of the image's own file.
    pub(super) fn hash(&self) -> Hash {
        let mut h = Sip::new();
        match self {
            Copied::Text { text, .. } => {
                h.write(&0u32.to_le_bytes());
                h.text(text);
            }
            Copied::Files(files) => {
                h.write(&1u32.to_le_bytes());
                h.write(&(files.len() as u64).to_le_bytes());
                files.iter().for_each(|f| h.text(f));
            }
            Copied::Image { png, .. } => {
                h.write(&2u32.to_le_bytes());
                h.write(&(png.len() as u64).to_le_bytes());
                h.write(png);
            }
        }
        Hash { version: VERSION, value: h.finish() }
    }
}

struct Sip {
    v: [u64; 4],
    len: u64,
    /// The bytes that don't make eight yet, and how many bits they are.
    tail: u64,
    bits: u32,
}

impl Sip {
    fn new() -> Sip {
        Sip { v: [0x736f6d6570736575, 0x646f72616e646f6d, 0x6c7967656e657261, 0x7465646279746573], len: 0, tail: 0, bits: 0 }
    }

    /// In a text there's no such byte, so it ends there.
    fn text(&mut self, text: &str) {
        self.write(text.as_bytes());
        self.write(&[0xff]);
    }

    fn write(&mut self, bytes: &[u8]) {
        self.len = self.len.wrapping_add(bytes.len() as u64);
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            let word = u64::from_le_bytes(*word);
            self.word(self.tail | word << self.bits);
            self.tail = if self.bits == 0 { 0 } else { word >> (64 - self.bits) };
        }
        for &byte in rest {
            self.tail |= u64::from(byte) << self.bits;
            self.bits += 8;
            if self.bits == 64 {
                self.word(self.tail);
                (self.tail, self.bits) = (0, 0);
            }
        }
    }

    fn word(&mut self, word: u64) {
        self.v[3] ^= word;
        self.round();
        self.v[0] ^= word;
    }

    fn round(&mut self) {
        let [a, b, c, d] = &mut self.v;
        *a = a.wrapping_add(*b);
        *c = c.wrapping_add(*d);
        *b = b.rotate_left(13) ^ *a;
        *d = d.rotate_left(16) ^ *c;
        *a = a.rotate_left(32);
        *c = c.wrapping_add(*b);
        *a = a.wrapping_add(*d);
        *b = b.rotate_left(17) ^ *c;
        *d = d.rotate_left(21) ^ *a;
        *c = c.rotate_left(32);
    }

    fn finish(mut self) -> u64 {
        self.word(self.len << 56 | self.tail);
        self.v[2] ^= 0xff;
        (0..3).for_each(|_| self.round());
        self.v.iter().fold(0, |all, v| all ^ v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made by the builds that used `DefaultHasher`.
    #[test]
    fn as_the_first_builds_had_it() {
        let text = |t: &str| Copied::Text { text: t.into(), html: None, rtf: None };
        let picture = super::super::picture::Picture { w: 1, h: 1, rgba: vec![0; 4] };
        for (copied, value) in [
            (text("one\nשתיים"), 11234392961424404143),
            (text(""), 7905721452564903634),
            (Copied::Files(vec![r"C:\a b\ג.mov".into(), "D:\\".into()]), 5978343757922866711),
            (Copied::Image { png: (0..100).collect(), picture }, 17731986793182553164),
        ] {
            assert_eq!(copied.hash(), Hash { version: 1, value });
        }
    }

    #[test]
    fn of_the_content_and_not_its_formatting() {
        let text = |t: &str, html: Option<&str>| Copied::Text { text: t.into(), html: html.map(|h| h.into()), rtf: None }.hash();
        let files = |f: &[&str]| Copied::Files(f.iter().map(|f| f.to_string()).collect()).hash();
        assert_eq!(text("a", None), text("a", Some("<b>a</b>")));
        let all = [text("a", None), text("a ", None), text("A", None), files(&["a"]), files(&["a", "b"]), files(&["b", "a"]), files(&["ab"]), files(&[])];
        assert_eq!(all.iter().collect::<std::collections::HashSet<_>>().len(), all.len());
    }
}
