//! Pictures of the window, to look at.

use super::{Converter, Function, Typed, LEAST, PRESETS, SIZE};
use crate::base::messages::{BatchNews, Converting};
use crate::convert::Format;
use crate::platform::shot::shot;
use crate::spotlight::watch::Form;
use gpui_kit::component::{Theme, ThemeMode};
use std::path::PathBuf;
use std::time::Duration;

/// In a window off the screen, that never gets the focus. SHOTS is where to;
/// FILES a folder with a.mp4, b.mov, c.wav, d.png, e.pdf and f.pdf.
/// Run: cargo test draws_converting -- --ignored
#[test]
#[ignore = "opens a window"]
fn draws_converting() {
    use gpui_kit::*; // here: it has a `test` macro of its own
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    const TITLE: &str = "Drawer shots";
    let dir = PathBuf::from(std::env::var("SHOTS").unwrap());
    let from = PathBuf::from(std::env::var("FILES").unwrap());
    let files = move |names: &[&str]| names.iter().map(|n| from.join(n)).collect::<Vec<_>>();
    application().with_assets(crate::icons::Assets).run(move |cx| {
        init(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(-3000.), px(100.)), size: size(px(SIZE.0), px(SIZE.1)) })),
            titlebar: Some(TitlebarOptions { title: Some(TITLE.into()), appears_transparent: true, traffic_light_position: None }),
            kind: WindowKind::PopUp,
            focus: false,
            show: false,
            ..Default::default()
        };
        let made = std::rc::Rc::new(std::cell::RefCell::new(None));
        let put = made.clone();
        open_window(options, cx, move |window, cx| {
            let c = cx.new(|cx| Converter::new(window, cx));
            *put.borrow_mut() = Some((c.clone(), window.window_handle()));
            c
        })
        .detach_and_log_err(cx);
        cx.spawn(async move |cx| {
            let ex = cx.background_executor().clone();
            let wait = |ms| ex.timer(Duration::from_millis(ms));
            wait(500).await;
            let (c, handle) = made.borrow().clone().unwrap();
            let h = crate::spotlight::find_titled(TITLE);
            let k = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(h) } as f32 / 96.;
            let place = |(w, height): (f32, f32)| {
                let size = ((w * k) as i32, (height * k) as i32);
                unsafe { SetWindowPos(h, std::ptr::null_mut(), -3000, 100, size.0, size.1, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOZORDER) };
                size
            };
            let act = |cx: &mut AsyncApp, f: &dyn Fn(&mut Converter, &mut Window, &mut Context<Converter>)| {
                handle.update(cx, |_, window, cx| c.update(cx, |c, cx| f(c, window, cx))).unwrap();
            };
            let drag = |cx: &mut AsyncApp, ev: FileDropEvent| {
                handle.update(cx, |_, window, cx| window.dispatch_event(PlatformInput::FileDrop(ev), cx)).unwrap();
            };
            let mut full = place(SIZE);
            for (mode, look) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
                handle.update(cx, |_, window, cx| Theme::change(mode, Some(window), cx)).unwrap();
                let to = |name: &str| dir.join(format!("{look}-{name}.png"));
                wait(800).await;
                shot(h, full, &to("1-empty"));

                let mixed = files(&["a.mp4", "b.mov", "c.wav", "d.png", "e.pdf", "f.pdf"]);
                act(cx, &|c, window, cx| c.add(mixed.clone(), window, cx));
                wait(3500).await;
                shot(h, full, &to("2-video"));
                act(cx, &|c, window, cx| c.use_preset(&PRESETS[0], window, cx));
                wait(500).await;
                shot(h, full, &to("3-whatsapp"));
                let least = place(LEAST);
                wait(500).await;
                shot(h, least, &to("3-whatsapp-least"));

                // Cropped, trimmed, and at a size of its own.
                act(cx, &|c, window, cx| {
                    c.use_preset(&PRESETS[2], window, cx);
                    c.watch.update(cx, |w, cx| {
                        w.set_form(Form::Ratio(1, 1), cx);
                        w.try_out(cx);
                    });
                    c.change(|c| c.resolution = super::functions::Resolution::Custom, cx);
                    c.input(Typed::Width).clone().update(cx, |s, cx| s.set_value("720", window, cx));
                    c.change(|c| c.width = "720".into(), cx);
                });
                let least = place(LEAST);
                wait(800).await;
                shot(h, least, &to("4-custom-least"));
                act(cx, &|c, _, cx| assert_eq!(c.watch.update(cx, |w, _| w.state()), (false, 3.)));
                full = place(SIZE);

                act(cx, &|c, _, cx| c.start(cx));
                act(cx, &|c, _, cx| {
                    let id = c.list.running()[0];
                    c.list.heard(&BatchNews { id, what: Converting::Made { file: 0, path: "a 2.mp4".into() } });
                    c.list.heard(&BatchNews { id, what: Converting::At { file: 1, percent: 43 } });
                    cx.notify();
                });
                // Other settings meanwhile, and a second batch with them.
                act(cx, &|c, window, cx| {
                    c.choose(Function::To(Format::Mp3), window, cx);
                    c.start(cx);
                    c.choose(Function::To(Format::H265), window, cx);
                });
                wait(500).await;
                shot(h, full, &to("5-running"));
                act(cx, &|c, _, cx| {
                    let id = c.list.running()[0];
                    c.list.heard(&BatchNews { id, what: Converting::Failed { file: 1, why: "It can't be made that small".into() } });
                    for id in c.list.running() {
                        c.list.heard(&BatchNews { id, what: Converting::Ended { canceled: false } });
                    }
                    cx.notify();
                });
                let middle = point(px(300.), px(300.));
                drag(cx, FileDropEvent::Entered { position: middle, paths: ExternalPaths(files(&["a.mp4"]).into()) });
                drag(cx, FileDropEvent::Pending { position: middle });
                wait(500).await;
                shot(h, full, &to("6-ended-dragging"));
                drag(cx, FileDropEvent::Exited);

                for (name, function, row) in [
                    ("7-prores", Function::To(Format::ProRes), 1),
                    ("8-mp3", Function::To(Format::Mp3), 2),
                    ("9-jpg", Function::To(Format::Jpg), 3),
                    ("10-combine", Function::Combine, 4),
                    ("11-split", Function::Split, 5),
                    ("12-replace", Function::Replace, 0),
                    ("13-trim", Function::Trim, 0),
                    ("14-gif", Function::To(Format::Gif), 0),
                ] {
                    act(cx, &|c, window, cx| {
                        c.choose(function, window, cx);
                        let path = c.list.files[row].path.clone();
                        c.select(&path, cx);
                    });
                    wait(1200).await;
                    shot(h, full, &to(name));
                }
                for (name, y) in [("15-functions", 340.), ("16-presets", 308.)] {
                    let position = point(px(780.), px(y));
                    for ev in [
                        PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }),
                        PlatformInput::MouseDown(MouseDownEvent { position, click_count: 1, ..Default::default() }),
                        PlatformInput::MouseUp(MouseUpEvent { position, click_count: 1, ..Default::default() }),
                    ] {
                        handle.update(cx, |_, window, cx| window.dispatch_event(ev, cx)).unwrap();
                    }
                    wait(600).await;
                    shot(h, full, &to(name));
                    handle.update(cx, |_, window, cx| window.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx)).unwrap();
                    wait(300).await;
                }
                act(cx, &|c, window, cx| {
                    c.choose(Function::To(Format::H264), window, cx);
                    c.memory = Default::default();
                    c.fill(window, cx);
                    c.clear(cx);
                    assert!(c.list.files.is_empty());
                });
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}
