//! Pictures of our own windows, for the tests that draw one.

use std::path::Path;

pub fn shot(h: windows_sys::Win32::Foundation::HWND, (w, height): (i32, i32), to: &Path) {
    use windows_sys::Win32::Graphics::Gdi::*;
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let dc = CreateCompatibleDC(screen);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -height, biPlanes: 1, biBitCount: 32, ..std::mem::zeroed() };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        SelectObject(dc, bitmap);
        windows_sys::Win32::Storage::Xps::PrintWindow(h, dc, 2); // with what the GPU drew
        let px: Vec<u8> = std::slice::from_raw_parts(bits as *const u8, (w * height * 4) as usize).chunks(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        let mut e = png::Encoder::new(std::fs::File::create(to).unwrap(), w as u32, height as u32);
        e.set_color(png::ColorType::Rgb);
        e.write_header().unwrap().write_image_data(&px).unwrap();
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(std::ptr::null_mut(), screen);
    }
}
