use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::core::GUID;
use windows_sys::Win32::Graphics::Gdi::HBITMAP;
use windows_sys::Win32::Graphics::GdiPlus::{GdipCreateBitmapFromHBITMAP, GdipDisposeImage, GdipSaveImageToFile, GdiplusStartup, GdiplusStartupInput, GpBitmap, GpImage};

/// GDI+ PNG encoder.
const PNG_CLSID: GUID = GUID::from_u128(0x557CF406_1A04_11D3_9A73_0000F81EF32E);

static GDIPLUS: AtomicUsize = AtomicUsize::new(0);

fn gdiplus() {
    if GDIPLUS.load(Ordering::SeqCst) != 0 {
        return;
    }
    let mut token = 0usize;
    let input = GdiplusStartupInput { GdiplusVersion: 1, DebugEventCallback: 0, SuppressBackgroundThread: 0, SuppressExternalCodecs: 0 };
    unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
    GDIPLUS.store(token.max(1), Ordering::SeqCst);
}

/// Encodes a GDI bitmap as PNG bytes (through a temp file; GDI+ has no
/// simpler flat API for in-memory output without COM streams).
pub fn hbitmap_to_png(hbm: HBITMAP) -> Result<Vec<u8>, String> {
    gdiplus();
    let path = std::env::temp_dir().join(format!("drawer-snip-{}.png", std::process::id()));
    let wpath = super::wide(&path);
    unsafe {
        let mut bmp: *mut GpBitmap = std::ptr::null_mut();
        let st = GdipCreateBitmapFromHBITMAP(hbm, std::ptr::null_mut(), &mut bmp);
        if st != 0 || bmp.is_null() {
            return Err(format!("Could not read the snipped image (GDI+ status {st})"));
        }
        let st = GdipSaveImageToFile(bmp as *mut GpImage, wpath.as_ptr(), &PNG_CLSID, std::ptr::null());
        GdipDisposeImage(bmp as *mut GpImage);
        if st != 0 {
            return Err(format!("Could not encode PNG (GDI+ status {st})"));
        }
    }
    let data = std::fs::read(&path).map_err(|e| format!("Could not read PNG: {e}"));
    let _ = std::fs::remove_file(&path);
    data
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::*;

    /// A bitmap with some text drawn on it, like a snip.
    pub(crate) fn sample_bitmap() -> HBITMAP {
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, 300, 60);
            let old = SelectObject(dc, bmp);
            let rc = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 300, bottom: 60 };
            FillRect(dc, &rc, GetStockObject(WHITE_BRUSH) as HBRUSH);
            let text: Vec<u16> = "Hello שלום 123".encode_utf16().collect();
            TextOutW(dc, 10, 20, text.as_ptr(), text.len() as i32);
            SelectObject(dc, old);
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
            bmp
        }
    }

    #[test]
    fn png_encoding() {
        let png = hbitmap_to_png(sample_bitmap()).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
}
