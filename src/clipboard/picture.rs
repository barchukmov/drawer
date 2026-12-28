//! Copied images: from and to what programs put on the clipboard (PNG, or a
//! device-independent bitmap), and the small versions the window draws.

use std::io::Cursor;
use windows_sys::Win32::Graphics::Gdi::*;

/// More pixels than this aren't kept (256 MB unpacked).
const MAX_PIXELS: u64 = 64 << 20;

pub struct Picture {
    pub w: u32,
    pub h: u32,
    /// Four bytes a pixel, top row first.
    pub rgba: Vec<u8>,
}

/// Something copied, as it came off the clipboard.
pub enum Copied {
    Text { text: String, html: Option<Vec<u8>>, rtf: Option<Vec<u8>> },
    Files(Vec<String>),
    Image { png: Vec<u8>, picture: Picture },
}

fn small_enough(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w as u64 * h as u64 <= MAX_PIXELS
}

impl Picture {
    pub fn from_png(png: &[u8]) -> Option<Picture> {
        let mut d = png::Decoder::new_with_limits(Cursor::new(png), png::Limits { bytes: 512 << 20 });
        d.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
        let mut r = d.read_info().ok()?;
        let (w, h) = r.info().size();
        if !small_enough(w, h) {
            return None;
        }
        let mut buf = vec![0; r.output_buffer_size()?];
        let info = r.next_frame(&mut buf).ok()?;
        buf.truncate(info.buffer_size());
        let rgba = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::GrayscaleAlpha => buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            _ => return None,
        };
        (rgba.len() == w as usize * h as usize * 4).then_some(Picture { w, h, rgba })
    }

    /// From CF_DIB's bytes: a header, maybe colour masks or a palette, then
    /// the pixels. GDI unpacks them, whatever the bit depth. Opaque: what
    /// programs leave in the fourth byte of a pixel can't be trusted.
    pub fn from_dib(dib: &[u8]) -> Option<Picture> {
        const HEADER: usize = std::mem::size_of::<BITMAPINFOHEADER>();
        if dib.len() < HEADER {
            return None;
        }
        // The bytes come at any alignment, so the header is copied out.
        let hd: BITMAPINFOHEADER = unsafe { std::ptr::read_unaligned(dib.as_ptr().cast()) };
        let (w, h) = (u32::try_from(hd.biWidth).ok()?, hd.biHeight.unsigned_abs());
        if (hd.biSize as usize) < HEADER || !small_enough(w, h) || !matches!(hd.biCompression, BI_RGB | BI_BITFIELDS) {
            return None;
        }
        let bits = hd.biBitCount as usize;
        if !matches!(bits, 1 | 4 | 8 | 16 | 24 | 32) {
            return None;
        }
        let masks = if hd.biCompression == BI_BITFIELDS && hd.biSize as usize == HEADER { 12 } else { 0 };
        let colors = match hd.biClrUsed {
            0 if bits <= 8 => 1 << bits,
            n => n.min(256) as usize,
        };
        let start = (hd.biSize as usize).checked_add(masks + colors * 4)?;
        let size = (w as usize * bits).div_ceil(32) * 4 * h as usize;
        // GDI reads the palette and pixels through these, so all must be there.
        if dib.len() < start.checked_add(size)? {
            return None;
        }
        let mut info = dib[..start].to_vec();
        info.resize(start.max(HEADER + 256 * 4), 0);
        let mut want: BITMAPINFO = unsafe { std::mem::zeroed() };
        want.bmiHeader.biSize = HEADER as u32;
        want.bmiHeader.biWidth = w as i32;
        want.bmiHeader.biHeight = -(h as i32);
        want.bmiHeader.biPlanes = 1;
        want.bmiHeader.biBitCount = 32;
        let mut rgba = vec![0u8; w as usize * h as usize * 4];
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut px = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &want, DIB_RGB_COLORS, &mut px, std::ptr::null_mut(), 0);
            let mut drawn = 0;
            if !bmp.is_null() {
                let old = SelectObject(dc, bmp);
                let (wi, hi) = (w as i32, h as i32);
                drawn = StretchDIBits(dc, 0, 0, wi, hi, 0, 0, wi, hi, dib[start..].as_ptr().cast(), info.as_ptr().cast(), DIB_RGB_COLORS, SRCCOPY);
                GdiFlush();
                if drawn != 0 {
                    let n = rgba.len();
                    rgba.copy_from_slice(std::slice::from_raw_parts(px as *const u8, n));
                }
                SelectObject(dc, old);
                DeleteObject(bmp);
            }
            DeleteDC(dc);
            if drawn == 0 {
                return None;
            }
        }
        for p in rgba.chunks_exact_mut(4) {
            p.swap(0, 2);
            p[3] = 255;
        }
        Some(Picture { w, h, rgba })
    }

    pub fn to_png(&self) -> Option<Vec<u8>> {
        let opaque = self.rgba.chunks_exact(4).all(|p| p[3] == 255);
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, self.w, self.h);
        e.set_color(if opaque { png::ColorType::Rgb } else { png::ColorType::Rgba });
        e.set_depth(png::BitDepth::Eight);
        e.set_compression(png::Compression::Fast);
        let mut w = e.write_header().ok()?;
        if opaque {
            let rgb: Vec<u8> = self.rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            w.write_image_data(&rgb).ok()?;
        } else {
            w.write_image_data(&self.rgba).ok()?;
        }
        w.finish().ok()?;
        Some(out)
    }

    /// CF_DIB's bytes, for programs that don't take PNG. Transparent parts
    /// turn white.
    pub fn to_dib(&self) -> Vec<u8> {
        let stride = (self.w as usize * 3).div_ceil(4) * 4;
        let size = stride * self.h as usize;
        let mut out = Vec::with_capacity(40 + size);
        for v in [40u32, self.w, self.h, 1 | 24 << 16, BI_RGB, size as u32, 0, 0, 0, 0] {
            out.extend(v.to_le_bytes());
        }
        for row in self.rgba.chunks_exact(self.w as usize * 4).rev() {
            let from = out.len();
            for p in row.chunks_exact(4) {
                let a = p[3] as u32;
                let over = |c: u8| ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
                out.extend([over(p[2]), over(p[1]), over(p[0])]);
            }
            out.resize(from + stride, 0);
        }
        out
    }

    /// The part from (x, y) of size sw × sh, scaled to w × h: each pixel is
    /// the average of those it covers, so a big picture stays smooth.
    fn scaled(&self, (x, y, sw, sh): (u32, u32, u32, u32), w: u32, h: u32) -> Picture {
        let span = |i: u32, from: u32, to: u32| {
            let a = (i as u64 * from as u64 / to as u64) as u32;
            let b = ((i as u64 + 1) * from as u64).div_ceil(to as u64) as u32;
            a..b.max(a + 1).min(from)
        };
        let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
        for j in 0..h {
            for i in 0..w {
                let (mut sum, mut n) = ([0u64; 4], 0u64);
                for sy in span(j, sh, h) {
                    for sx in span(i, sw, w) {
                        let at = ((y + sy) as usize * self.w as usize + (x + sx) as usize) * 4;
                        let p = &self.rgba[at..at + 4];
                        let a = p[3] as u64;
                        for c in 0..3 {
                            sum[c] += p[c] as u64 * a;
                        }
                        sum[3] += a;
                        n += 1;
                    }
                }
                let a = sum[3].max(1);
                rgba.extend([(sum[0] / a) as u8, (sum[1] / a) as u8, (sum[2] / a) as u8, (sum[3] / n.max(1)) as u8]);
            }
        }
        Picture { w, h, rgba }
    }

    /// Whole, no larger than w × h; a small one stays as it is.
    pub fn fit(&self, w: u32, h: u32) -> Picture {
        let k = (w as f64 / self.w as f64).min(h as f64 / self.h as f64).min(1.);
        let to = |n: u32| ((n as f64 * k).round() as u32).max(1);
        self.scaled((0, 0, self.w, self.h), to(self.w), to(self.h))
    }

    /// The middle square, for an icon.
    pub fn square(&self, side: u32) -> Picture {
        let s = self.w.min(self.h);
        let to = side.min(s);
        self.scaled(((self.w - s) / 2, (self.h - s) / 2, s, s), to, to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Left half red, right half blue, the top left pixel see-through.
    fn sample(w: u32, h: u32) -> Picture {
        let mut rgba: Vec<u8> = (0..w * h).flat_map(|i| if i % w < w / 2 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
        rgba[3] = 0;
        Picture { w, h, rgba }
    }

    fn dib(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn png_and_back() {
        let p = sample(7, 5);
        let q = Picture::from_png(&p.to_png().unwrap()).unwrap();
        assert_eq!((q.w, q.h, &q.rgba), (7, 5, &p.rgba));
        assert!(Picture::from_png(b"not a png").is_none());
    }

    #[test]
    fn dib_and_back() {
        let p = sample(7, 5); // 7 * 3 bytes: rows are padded
        let q = Picture::from_dib(&p.to_dib()).unwrap();
        assert_eq!((q.w, q.h), (7, 5));
        assert_eq!(q.rgba[..4], [255, 255, 255, 255]); // was see-through
        assert_eq!(q.rgba[4..], p.rgba[4..]);
    }

    #[test]
    fn dibs_of_other_kinds() {
        // 32 bits with colour masks after the header, two rows, bottom first
        let masks = dib(&[40, 1, 2, 1 | 32 << 16, BI_BITFIELDS, 0, 0, 0, 0, 0, 0xFF0000, 0xFF00, 0xFF, 0x0000FF, 0xFF0000]);
        assert_eq!(Picture::from_dib(&masks).unwrap().rgba, [255, 0, 0, 255, 0, 0, 255, 255]);
        // one bit, with a palette
        let mut palette = dib(&[40, 2, 1, 1 | 1 << 16, BI_RGB, 0, 0, 0, 0, 0, 0x00FF00, 0x123456, 0x40]);
        assert_eq!(Picture::from_dib(&palette).unwrap().rgba, [0, 255, 0, 255, 0x12, 0x34, 0x56, 255]);
        // cut short, or nonsense
        palette.truncate(50);
        assert!(Picture::from_dib(&palette).is_none());
        assert!(Picture::from_dib(&[0; 64]).is_none());
        assert!(Picture::from_dib(&[0xFF; 64]).is_none());
    }

    #[test]
    fn small_versions() {
        let p = sample(400, 100);
        let f = p.fit(200, 200);
        assert_eq!((f.w, f.h), (200, 50));
        assert_eq!(f.rgba[4 * 10..4 * 10 + 4], [255, 0, 0, 255]);
        let s = p.square(64);
        assert_eq!((s.w, s.h, s.rgba.len()), (64, 64, 64 * 64 * 4));
        assert_eq!((s.rgba[0], s.rgba[63 * 4 + 2]), (255, 255)); // both halves in it
        assert_eq!((sample(5, 3).fit(200, 200).w, sample(5, 3).square(64).w), (5, 3));
    }
}
