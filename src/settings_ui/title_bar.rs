//! The window's title bar, built the way Zed builds its Windows one
//! (zed: crates/platform_title_bar): the system caption is hidden
//! (`appears_transparent`), and every part we draw is tagged with a
//! `WindowControlArea`, so Windows itself still drags, double-click maximizes,
//! snaps, shows the system menu on right click, and pops Snap Layouts over
//! the maximize button. The buttons use Windows' own icon font.

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{h_flex, ActiveTheme as _};
use gpui_kit::*;

const LOGO: Pixels = px(16.);

/// The same logo as the tray and exe icon, drawn at the screen's pixels: a
/// larger one scaled down has ragged edges.
fn logo(window: &Window) -> std::sync::Arc<Image> {
    static DRAWN: std::sync::Mutex<Option<(i32, std::sync::Arc<Image>)>> = std::sync::Mutex::new(None);
    let size = (f32::from(LOGO) * window.scale_factor()).round() as i32;
    let mut drawn = DRAWN.lock().unwrap_or_else(|p| p.into_inner());
    match &*drawn {
        Some((s, image)) if *s == size => image.clone(),
        _ => {
            let image = std::sync::Arc::new(Image::from_bytes(ImageFormat::Png, crate::ui::logo_png(size)));
            *drawn = Some((size, image.clone()));
            image
        }
    }
}

/// Zed's Windows title bar height.
const TITLE_BAR_HEIGHT: Pixels = px(32.);

/// Segoe Fluent Icons on Windows 11 (build 22000+), Segoe MDL2 Assets on 10.
fn caption_font() -> &'static str {
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
    }
    static FONT: std::sync::OnceLock<&str> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        let mut v: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
        v.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
        let ok = unsafe { RtlGetVersion(&mut v) } == 0;
        if ok && v.dwBuildNumber >= 22000 { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" }
    })
}

#[derive(Clone, Copy)]
enum Caption {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl Caption {
    fn render(self, cx: &App) -> impl IntoElement {
        let (id, glyph, area) = match self {
            Self::Minimize => ("minimize", "\u{e921}", WindowControlArea::Min),
            Self::Maximize => ("maximize", "\u{e922}", WindowControlArea::Max),
            Self::Restore => ("restore", "\u{e923}", WindowControlArea::Max),
            Self::Close => ("close", "\u{e8bb}", WindowControlArea::Close),
        };
        let (hover_bg, hover_fg, active_bg, active_fg) = match self {
            Self::Close => {
                // Windows' own close red.
                let red: Hsla = rgb(0xE81120).into();
                (red, white(), red.opacity(0.8), white().opacity(0.8))
            }
            _ => (cx.theme().secondary_hover, cx.theme().foreground, cx.theme().secondary_active, cx.theme().foreground),
        };
        h_flex()
            .id(id)
            .justify_center()
            .items_center()
            .occlude()
            .w(px(36.))
            .h_full()
            .text_size(px(10.))
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .active(move |s| s.bg(active_bg).text_color(active_fg))
            .window_control_area(area)
            .child(glyph)
    }
}

/// `of`: which of Drawer's windows.
pub fn title_bar(of: &'static str, window: &Window, cx: &App) -> impl IntoElement {
    let fg = if window.is_window_active() { cx.theme().foreground } else { cx.theme().muted_foreground };
    h_flex()
        .id("title-bar")
        .window_control_area(WindowControlArea::Drag)
        .flex_shrink_0()
        .w_full()
        .h(TITLE_BAR_HEIGHT)
        .justify_between()
        .items_center()
        // Same colour as the window and no rule under it, so the bar reads as
        // part of the page rather than a strip on top of it.
        .bg(cx.theme().background)
        .text_color(fg)
        .child(
            h_flex()
                .pl_3()
                .gap_2()
                .items_center()
                .child(img(logo(window)).size(LOGO))
                .child(div().text_xs().font_semibold().child("Drawer"))
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(of)),
        )
        .child(
            h_flex()
                .h_full()
                .font_family(caption_font())
                .child(Caption::Minimize.render(cx))
                .child(if window.is_maximized() { Caption::Restore } else { Caption::Maximize }.render(cx))
                .child(Caption::Close.render(cx)),
        )
}
