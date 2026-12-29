//! The look the modes of the search window share: the frame, the header with
//! the query box, the rows, the footer, and the History's
//! list beside a preview. A mode fills these in; it doesn't style its own.

use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Sizable as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub const WIDTH: f32 = 780.;
pub const HEIGHT: f32 = 520.;
pub const HEADER_H: f32 = 56.;
pub const LIST_W: f32 = 372.;
pub const ROW_H: f32 = 48.;
pub const FOOTER_H: f32 = 36.;
/// Space around the list's rows.
pub const LIST_PAD: f32 = 6.;
/// Rows a Page Up or Page Down moves by.
pub const PAGE: usize = 7;

/// The whole window: everything goes inside. Windows cuts its corners and draws
/// its border (`super::one_outline`), so there's none here.
pub fn frame(cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .size_full()
        .bg(theme.popover)
        .text_color(theme.popover_foreground)
        .overflow_hidden()
}

/// The border, as Windows takes it: 0x00BBGGRR.
pub fn border(cx: &App) -> u32 {
    let theme = cx.theme();
    let c = Rgba::from(theme.popover.blend(theme.border));
    let part = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    part(c.b) << 16 | part(c.g) << 8 | part(c.r)
}

/// The query box under its mode's icon. `extras` go between the icon and the
/// box (what's being named, say).
pub fn header(icon: &'static str, input: &Entity<InputState>, extras: Vec<AnyElement>, cx: &App) -> Div {
    h_flex()
        .h(px(HEADER_H))
        .flex_shrink_0()
        .px_4()
        .gap_3()
        .items_center()
        .child(crate::icons::icon(icon).size(px(20.)).text_color(cx.theme().muted_foreground))
        .children(extras)
        .child(Input::new(input).appearance(false).large().flex_1())
}

/// A one-pixel line across the window.
pub fn line(cx: &App) -> Div {
    div().h(px(1.)).flex_shrink_0().bg(cx.theme().border)
}

/// The list beside the selected item's preview.
pub fn body(list: AnyElement, preview: Option<AnyElement>, cx: &App) -> Div {
    h_flex()
        .flex_1()
        .min_h_0()
        .items_start()
        .child(div().w(px(LIST_W)).h_full().flex_shrink_0().child(list))
        .child(div().w(px(1.)).h_full().flex_shrink_0().bg(cx.theme().border))
        .child(div().flex_1().h_full().min_w_0().children(preview))
}

/// The History has a fixed frame, with a strip of filters.
pub fn history(top: Div, filters: Div, list: AnyElement, preview: Option<AnyElement>, bottom: Div, cx: &App) -> Div {
    frame(cx)
        .child(top)
        .child(line(cx))
        .child(filters)
        .child(line(cx))
        .child(body(list, preview, cx))
        .child(line(cx))
        .child(bottom)
}

/// A row's box: rounded, the accent when selected, half of it on hover.
/// The caller adds its id, content and handlers.
pub fn row(selected: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let hover = theme.accent.opacity(0.5);
    h_flex()
        .h(px(ROW_H))
        .mx(px(LIST_PAD))
        .px_3()
        .gap_3()
        .items_center()
        .rounded(px(8.))
        .when(selected, |d| d.bg(theme.accent))
        .when(!selected, |d| d.hover(move |s| s.bg(hover)))
}

/// In place of the list: why it's empty, or a message about what happened.
pub fn message(icon: &'static str, text: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .h(px(ROW_H))
        .mx(px(LIST_PAD))
        .px_3()
        .gap_3()
        .items_center()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(crate::icons::icon(icon).size(px(18.)))
        .child(div().flex_1().min_w_0().line_clamp(2).child(text.into()))
}

/// The bottom line: what went wrong, else what the keys do.
pub fn footer(error: Option<&str>, hints: Vec<Div>, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex().h(px(FOOTER_H)).flex_shrink_0().px_4().gap_4().items_center().text_xs().text_color(theme.muted_foreground).map(|d| match error {
        Some(e) => d.child(crate::icons::icon("triangle-alert").size(px(14.))).child(div().flex_1().min_w_0().truncate().child(e.to_string())),
        None => d.children(hints),
    })
}

#[cfg(test)]
mod tests {
    /// The bar's edge as Windows shows it. SHOTS is where to.
    /// Run: cargo test draws_the_outline -- --ignored
    #[test]
    #[ignore = "opens a window"]
    fn draws_the_outline() {
        super::drawn::outline(std::env::var("SHOTS").unwrap().into());
    }
}

/// Not in `tests`: gpui-kit has a `test` macro of its own.
#[cfg(test)]
mod drawn {
    use super::{border, frame, header, line, message, HEADER_H};
    use gpui_kit::component::input::InputState;
    use gpui_kit::*;
    use std::time::Duration;
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// The bar's look, or without a box, what's behind it.
    struct Shown(Option<Entity<InputState>>);

    impl Render for Shown {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            match &self.0 {
                Some(input) => frame(cx).child(header("search", input, vec![], cx)).child(line(cx)).child(message("search", "The edge of the window", cx)).into_any_element(),
                None => div().size_full().bg(rgb(0x6E8FB5)).into_any_element(),
            }
        }
    }

    /// Over a plain window, for a moment, and without the focus.
    pub fn outline(to: std::path::PathBuf) {
        application().with_assets(crate::icons::Assets).run(move |cx| {
            init(cx);
            for title in ["Drawer backdrop", "Drawer outline"] {
                let options = WindowOptions {
                    titlebar: Some(TitlebarOptions { title: Some(title.into()), appears_transparent: true, traffic_light_position: None }),
                    kind: WindowKind::PopUp,
                    focus: false,
                    show: false,
                    window_background: WindowBackgroundAppearance::Transparent,
                    ..Default::default()
                };
                open_window(options, cx, move |window, cx| {
                    let input = (title == "Drawer outline").then(|| cx.new(|cx| InputState::new(window, cx).placeholder("Search")));
                    cx.new(|_| Shown(input))
                }).detach_and_log_err(cx);
            }
            cx.spawn(async move |cx| {
                let ex = cx.background_executor().clone();
                ex.timer(Duration::from_millis(500)).await;
                let [back, bar] = ["Drawer backdrop", "Drawer outline"].map(crate::spotlight::find_titled);
                let k = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(bar) } as f32 / 96.;
                let (w, h) = ((420. * k) as i32, ((HEADER_H + 80.) * k) as i32);
                crate::spotlight::one_outline(bar, cx.update(|cx| border(cx)));
                unsafe {
                    SetWindowPos(back, HWND_TOPMOST, 0, 0, w + 80, h + 80, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    SetWindowPos(bar, HWND_TOPMOST, 40, 40, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                }
                ex.timer(Duration::from_millis(400)).await;
                shot((w + 60, h + 60), &to.join("outline.png"));
                cx.update(|cx| cx.quit());
            }).detach();
        });
    }

    /// The screen's top left corner.
    fn shot((w, h): (i32, i32), to: &std::path::Path) {
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..std::mem::zeroed() };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            SelectObject(dc, bitmap);
            BitBlt(dc, 0, 0, w, h, screen, 0, 0, SRCCOPY | CAPTUREBLT);
            let px: Vec<u8> = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).chunks(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            let mut e = png::Encoder::new(std::fs::File::create(to).unwrap(), w as u32, h as u32);
            e.set_color(png::ColorType::Rgb);
            e.write_header().unwrap().write_image_data(&px).unwrap();
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
        }
    }
}
