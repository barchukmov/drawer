//! Shell icons and thumbnails. Call on a background thread with COM initialized.

use super::{com::Com, wide};
use std::ffi::c_void;
use std::ptr::null_mut;
use windows_sys::core::GUID;

const IID_ISHELL_ITEM_IMAGE_FACTORY: GUID = GUID::from_u128(0xbcc18b79_ba16_442f_80c4_8a59c30c463b);
const SIIGBF_ICONONLY: i32 = 0x4;
const SIIGBF_THUMBNAILONLY: i32 = 0x8;

/// Use a shell item that the caller has already enumerated.
pub(crate) fn item_icon_png(item: &Com, px: u32) -> Option<Vec<u8>> {
    image(&item.qi(&IID_ISHELL_ITEM_IMAGE_FACTORY)?, px, SIIGBF_ICONONLY)
}

/// The Windows icon of anything the shell can name (a path, an AppsFolder
/// id), or the picture itself for an image, as PNG bytes at `px` square.
/// COM must be initialized on this thread.
pub(crate) fn icon_png(parsing: &str, px: u32) -> Option<Vec<u8>> {
    // Images show their picture; everything else its icon, not a thumbnail.
    let ext = std::path::Path::new(parsing).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let flags = if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "svg" | "heic") { 0 } else { SIIGBF_ICONONLY };
    image(&image_factory(parsing)?, px, flags)
}

/// A file's thumbnail, as Explorer shows it, as PNG bytes at most `px` wide
/// and high; none if Windows can't make one. COM as for [`icon_png`].
pub(crate) fn thumbnail_png(path: &str, px: u32) -> Option<Vec<u8>> {
    image(&image_factory(path)?, px, SIIGBF_THUMBNAILONLY)
}

fn image_factory(parsing: &str) -> Option<Com> {
    let w = wide(parsing);
    let mut p = null_mut();
    if unsafe { windows_sys::Win32::UI::Shell::SHCreateItemFromParsingName(w.as_ptr(), null_mut(), &IID_ISHELL_ITEM_IMAGE_FACTORY, &mut p) } < 0 {
        return None;
    }
    Com::new(p)
}

/// The icon size in device pixels for the system DPI.
pub(crate) fn icon_pixels(logical: u32) -> u32 {
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96);
    (logical * dpi).div_ceil(96)
}

/// IShellItemImageFactory::GetImage (slot 3) as PNG bytes.
fn image(factory: &Com, px: u32, flags: i32) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::SIZE;
    use windows_sys::Win32::Graphics::Gdi::HBITMAP;
    unsafe {
        let f: extern "system" fn(*mut c_void, SIZE, i32, *mut HBITMAP) -> i32 = std::mem::transmute(factory.slot(3));
        let mut hbm: HBITMAP = null_mut();
        if f(factory.0, SIZE { cx: px as i32, cy: px as i32 }, flags, &mut hbm) < 0 || hbm.is_null() {
            return None;
        }
        let rgba = bitmap_rgba(hbm);
        windows_sys::Win32::Graphics::Gdi::DeleteObject(hbm);
        let (w, h, rgba) = rgba?;
        encode_png(w, h, &rgba)
    }
}

/// A 32bpp bitmap's pixels as straight-alpha RGBA, top row first.
unsafe fn bitmap_rgba(hbm: windows_sys::Win32::Graphics::Gdi::HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Graphics::Gdi::*;
    let mut bm: BITMAP = std::mem::zeroed();
    if GetObjectW(hbm, std::mem::size_of::<BITMAP>() as i32, &mut bm as *mut BITMAP as *mut c_void) == 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
    if w <= 0 || h <= 0 || w > 1024 || h > 1024 {
        return None;
    }
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h, // top-down
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    let dc = GetDC(null_mut());
    let lines = GetDIBits(dc, hbm, 0, h as u32, px.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
    ReleaseDC(null_mut(), dc);
    if lines != h {
        return None;
    }
    bgra_premultiplied_to_rgba(&mut px);
    Some((w as u32, h as u32, px))
}

/// Shell bitmaps are BGRA with premultiplied alpha; bitmaps with no alpha
/// at all (every byte 0) are opaque.
fn bgra_premultiplied_to_rgba(px: &mut [u8]) {
    let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
    for p in px.chunks_exact_mut(4) {
        p.swap(0, 2);
        if !has_alpha {
            p[3] = 255;
        } else if p[3] != 0 && p[3] != 255 {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().ok()?;
    writer.write_image_data(rgba).ok()?;
    writer.finish().ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::com::ComApartment;

    #[test]
    fn icons_by_parsing_name() {
        let _com = ComApartment::enter();
        let is_png = |b: Option<Vec<u8>>| b.is_some_and(|b| b.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(is_png(icon_png(r"C:\Windows\notepad.exe", 48)), "exe");
        assert!(icon_png(r"C:\Windows\no such file.exe", 48).is_none());
        // an image gives its picture: a 2x2 red PNG
        let dir = std::env::temp_dir().join(format!("drawer-nick-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("red.png");
        std::fs::write(&file, encode_png(2, 2, &[255, 0, 0, 255].repeat(4)).unwrap()).unwrap();
        let png = icon_png(&file.to_string_lossy(), 48);
        let thumb = thumbnail_png(&file.to_string_lossy(), 96);
        let text = dir.join("not an image.png");
        std::fs::write(&text, "text").unwrap();
        let none = thumbnail_png(&text.to_string_lossy(), 96);
        std::fs::remove_dir_all(&dir).ok();
        assert!(is_png(png), "png");
        assert!(is_png(thumb) && none.is_none(), "thumbnail");
    }

    #[test]
    fn unpremultiplies() {
        let mut px = vec![0, 0, 128, 128, 10, 20, 30, 0];
        bgra_premultiplied_to_rgba(&mut px);
        assert_eq!(px, vec![255, 0, 0, 128, 30, 20, 10, 0]);
        let mut opaque = vec![1, 2, 3, 0];
        bgra_premultiplied_to_rgba(&mut opaque);
        assert_eq!(opaque, vec![3, 2, 1, 255]);
    }
}
