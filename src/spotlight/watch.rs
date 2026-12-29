//! A picture, video or sound beside a list. A video or sound plays when it's
//! clicked, with a line to go anywhere in it. For converting, it's also where
//! the part to keep is chosen: a frame on the picture, two ends on the line.

use crate::media::{self, Info};
use crate::player::{Event, Player, Source};
use futures::channel::mpsc;
use futures::StreamExt as _;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most a frame is drawn at, in logical pixels: the panel's inside.
const AREA: (f32, f32) = (405., 330.);
/// How near the mouse takes hold of an edge.
const REACH: f32 = 9.;
/// The smallest part of a picture, and of a sound in seconds.
const LEAST: f32 = 0.02;
const LEAST_TIME: f64 = 0.1;

/// The newest of each kind, for the window to pick up: one that's behind
/// skips frames, it doesn't pile them up.
#[derive(Default)]
struct News {
    frame: Option<(u32, u32, Vec<u8>)>,
    end: Option<Result<(), String>>,
}

/// The form of the part to keep.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Form {
    #[default]
    Whole,
    Free,
    Ratio(u32, u32),
}

/// What of a file to keep.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    pub form: Form,
    /// Left, top, width, height, as parts of the picture.
    crop: Option<[f32; 4]>,
    /// From and to, in seconds.
    pub trim: Option<(f64, f64)>,
}

impl Edit {
    pub fn crop(&self) -> Option<[f32; 4]> {
        self.crop.filter(|c| c[2] < 0.998 || c[3] < 0.998)
    }
}

/// The edges the mouse has hold of. None of them: the whole frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Edges {
    left: bool,
    top: bool,
    right: bool,
    bottom: bool,
}

#[derive(Clone, Copy)]
enum Hold {
    Crop { edges: Edges, was: [f32; 4], from: (f32, f32) },
    From,
    To,
    Seek,
}

/// What GPUI carries while the mouse drags; it draws nothing.
struct Drag;
impl Render for Drag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The largest frame of a form, in the middle. `ratio` is in parts of the
/// picture: 1 has the picture's own proportions.
fn largest(ratio: f32) -> [f32; 4] {
    let (w, h) = (ratio.min(1.), (1. / ratio).min(1.));
    [(1. - w) / 2., (1. - h) / 2., w, h]
}

/// A frame whose `edges` were dragged by `d`. A form is kept by the corner
/// across from the one that's dragged.
fn dragged([x, y, w, h]: [f32; 4], edges: Edges, d: (f32, f32), ratio: Option<f32>) -> [f32; 4] {
    if edges == Edges::default() {
        return [(x + d.0).clamp(0., 1. - w), (y + d.1).clamp(0., 1. - h), w, h];
    }
    // One side: where it's held, and where the other end went.
    let side = |at: f32, size: f32, low: bool, high: bool, d: f32| match (low, high) {
        (true, _) => (at + size, (at + d).clamp(0., 1.)),
        (_, true) => (at, (at + size + d).clamp(0., 1.)),
        _ => (at, at + size),
    };
    let (hx, tx) = side(x, w, edges.left, edges.right, d.0);
    let (hy, ty) = side(y, h, edges.top, edges.bottom, d.1);
    let (left, up) = (tx < hx, ty < hy);
    let (mut w, mut h) = ((tx - hx).abs().max(LEAST), (ty - hy).abs().max(LEAST));
    let room = (if left { hx } else { 1. - hx }, if up { hy } else { 1. - hy });
    if let Some(r) = ratio {
        w = w.max(h * r).min(room.0).min(room.1 * r).max(LEAST);
        h = w / r;
    }
    let place = |hold: f32, size: f32, back: bool| (if back { hold - size } else { hold }).clamp(0., (1. - size).max(0.));
    [place(hx, w, left), place(hy, h, up), w.min(1.), h.min(1.)]
}

/// What the mouse takes hold of at `p`, in pixels of a picture of `size`.
fn edges_at([x, y, w, h]: [f32; 4], size: (f32, f32), p: (f32, f32), corners_only: bool) -> Option<Edges> {
    let (l, t, r, b) = (x * size.0, y * size.1, (x + w) * size.0, (y + h) * size.1);
    if p.0 < l - REACH || p.0 > r + REACH || p.1 < t - REACH || p.1 > b + REACH {
        return None;
    }
    let near = |a: f32, b: f32| (a - b).abs() <= REACH;
    let (left, top) = (near(p.0, l), near(p.1, t));
    let e = Edges { left, top, right: !left && near(p.0, r), bottom: !top && near(p.1, b) };
    let corner = (e.left || e.right) && (e.top || e.bottom);
    Some(if corners_only && !corner { Edges::default() } else { e })
}

pub struct Watch {
    file: Option<PathBuf>,
    /// The file's own picture, till it plays.
    still: Option<Arc<RenderImage>>,
    /// What ffprobe says; none yet, or an error.
    info: Option<Result<Info, String>>,
    /// Where ffmpeg is, looked up on a worker thread as the file is probed.
    ffmpeg: Option<PathBuf>,
    player: Option<Player>,
    frame: Option<Arc<RenderImage>>,
    /// Where it stopped, to go on from.
    at: f64,
    /// Whether a part can be chosen.
    edits: Option<HashMap<PathBuf, Edit>>,
    /// Whether that's a part of the picture too, not only of the time.
    crops: bool,
    /// The picture's place: said by the window, so that where the mouse is on the
    /// picture is plain arithmetic.
    area: (f32, f32),
    hold: Option<Hold>,
    /// Where the line and the picture are in the window.
    line: Rc<Cell<Bounds<Pixels>>>,
    picture: Rc<Cell<Bounds<Pixels>>>,
    _probe: Option<Task<()>>,
    _news: Option<Task<()>>,
    _seek: Option<Task<()>>,
    /// Counts the seeks, also those that were called off.
    seek_generation: u64,
}

impl Watch {
    pub fn new(edits: bool) -> Self {
        Watch {
            file: None,
            still: None,
            info: None,
            ffmpeg: None,
            player: None,
            frame: None,
            at: 0.,
            edits: edits.then(HashMap::new),
            crops: true,
            area: AREA,
            hold: None,
            line: Rc::default(),
            picture: Rc::default(),
            _probe: None,
            _news: None,
            _seek: None,
            seek_generation: 0,
        }
    }

    /// Shows a file, not playing. The one shown already goes on as it is.
    /// `plays`: it's a video or sound, not a picture.
    pub fn show(&mut self, file: PathBuf, still: Option<Arc<RenderImage>>, plays: bool, cx: &mut Context<Self>) {
        if self.file.as_ref() == Some(&file) {
            if let Some(new) = still.filter(|_| self.still.is_none()) {
                self.still = Some(new);
                cx.notify();
            }
            return;
        }
        self.clear(cx);
        self.still = still;
        self.file = Some(file.clone());
        if !plays {
            return;
        }
        self._probe = Some(cx.spawn(async move |this, cx| {
            // This task goes when another file shows, and ffprobe with it.
            let locate = cx.background_executor().spawn(async { crate::programs::FFMPEG.locate().ok() });
            let info = media::probe_apart(file.clone()).await.unwrap_or_else(|_| Err("Could not start ffprobe".into()));
            let ffmpeg = locate.await;
            let _ = this.update(cx, |this, cx| {
                if this.file() != Some(&file) {
                    return;
                }
                this.ffmpeg = ffmpeg;
                this.info = Some(info.map_err(|e| crate::base::redact::text(&e.to_string())));
                this.at = this.edit().trim.map_or(0., |t| t.0);
                cx.notify();
            });
        }));
    }

    /// Stops, and lets go of the file.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.cancel_seek();
        self.ffmpeg = None;
        (self._probe, self._news, self.player) = (None, None, None);
        (self.file, self.info, self.at, self.hold) = (None, None, 0., None);
        for old in [self.still.take(), self.frame.take()].into_iter().flatten() {
            cx.drop_image(old, None);
        }
        cx.notify();
    }

    pub fn file(&self) -> Option<&PathBuf> {
        self.file.as_ref()
    }

    pub fn info(&self) -> Option<&Info> {
        self.info.as_ref()?.as_ref().ok()
    }

    /// The chosen part of the file that shows.
    pub fn edit(&self) -> Edit {
        self.file.as_ref().map_or_else(Edit::default, |f| self.edit_of(f))
    }

    pub fn edit_of(&self, file: &PathBuf) -> Edit {
        self.edits.as_ref().and_then(|e| e.get(file)).cloned().unwrap_or_default()
    }

    /// The file is done with, or comes anew.
    pub fn forget_edit(&mut self, file: &PathBuf) {
        if let Some(e) = &mut self.edits {
            e.remove(file);
        }
    }

    /// How large the picture can be, and whether a part of it can be chosen.
    pub fn set_place(&mut self, area: (f32, f32), crops: bool, cx: &mut Context<Self>) {
        if (self.area, self.crops) != (area, crops) {
            (self.area, self.crops) = (area, crops);
            cx.notify();
        }
    }

    fn change(&mut self, f: impl FnOnce(&mut Edit)) {
        if let (Some(edits), Some(file)) = (&mut self.edits, &self.file) {
            f(edits.entry(file.clone()).or_default());
        }
    }

    pub fn set_form(&mut self, form: Form, cx: &mut Context<Self>) {
        let ratio = self.ratio(form);
        self.change(|e| {
            e.form = form;
            e.crop = match (form, ratio) {
                (Form::Whole, _) => None,
                (_, Some(r)) => Some(largest(r)),
                // Something to take hold of.
                _ => Some(e.crop.unwrap_or([0.1, 0.1, 0.8, 0.8])),
            };
        });
        cx.notify();
    }

    /// A form's ratio, in parts of this picture.
    fn ratio(&self, form: Form) -> Option<f32> {
        let (w, h) = self.size()?;
        match form {
            Form::Ratio(a, b) => Some(a as f32 / b as f32 * h / w),
            _ => None,
        }
    }

    /// The picture's own size, or one of its proportions.
    pub fn size(&self) -> Option<(f32, f32)> {
        if let Some(v) = self.info().and_then(|i| i.video.as_ref()) {
            return Some((v.width as f32, v.height as f32));
        }
        let s = self.still.as_ref()?.size(0);
        Some((s.width.0 as f32, s.height.0 as f32))
    }

    fn playing(&self) -> bool {
        self.player.as_ref().is_some_and(|p| !p.paused())
    }

    /// The part that plays.
    fn range(&self) -> (f64, f64) {
        self.edit().trim.unwrap_or((0., self.info().map_or(0., |i| i.length)))
    }

    /// Plays, or pauses.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.stop_seek() {
            cx.notify();
            return; // it played
        }
        let (from, to) = self.range();
        let outside = self.at < from - 0.05 || to > 0. && self.at >= to - 0.05;
        match &self.player {
            Some(p) if !p.paused() => p.pause(true),
            Some(p) if !outside => p.pause(false),
            _ => self.play(if outside { from } else { self.at }, cx),
        }
        cx.notify();
    }

    pub fn pause(&mut self, cx: &mut Context<Self>) {
        self.stop_seek();
        if let Some(p) = &self.player {
            p.pause(true);
        }
        cx.notify();
    }

    fn play(&mut self, from: f64, cx: &mut Context<Self>) {
        let (Some(file), Some(info), Some(ffmpeg)) = (self.file.as_ref(), self.info(), self.ffmpeg.as_ref()) else { return };
        let k = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96) as f32 / 96.;
        let source = Source { video: info.video.as_ref().map(|v| (v.width, v.height)), fps: info.video.as_ref().map_or(0., |v| v.fps), audio: info.audio.is_some(), length: info.length };
        let news = Arc::new(Mutex::new(News::default()));
        let (tx, mut rx) = mpsc::channel::<()>(1);
        let put = news.clone();
        self.at = from;
        self.player = Some(Player::play(ffmpeg, file, source, from, ((self.area.0 * k) as u32, (self.area.1 * k) as u32), move |e| {
            let mut n = put.lock().unwrap_or_else(|p| p.into_inner());
            match e {
                Event::Frame { width, height, bgra } => n.frame = Some((width, height, bgra)),
                Event::At(_) => {}
                Event::End => n.end = Some(Ok(())),
                Event::Failed(why) => n.end = Some(Err(why)),
            }
            // Full: it's been told already.
            let _ = tx.clone().try_send(());
        }));
        self._news = Some(cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                let n = std::mem::take(&mut *news.lock().unwrap_or_else(|p| p.into_inner()));
                if this.update(cx, |this, cx| this.heard(n, cx)).is_err() {
                    return;
                }
            }
        }));
    }

    fn heard(&mut self, news: News, cx: &mut Context<Self>) {
        // GPUI's pictures are BGRA too, whatever the type says.
        let frame = news.frame.and_then(|(w, h, bgra)| image::RgbaImage::from_raw(w, h, bgra)).map(|i| Arc::new(RenderImage::new(vec![image::Frame::new(i)])));
        if let Some(old) = frame.and_then(|f| self.frame.replace(f)) {
            cx.drop_image(old, None);
        }
        if let Some(p) = &self.player {
            // While the line is dragged, it says where; so does a click on it.
            if self._seek.is_none() {
                self.at = p.at();
            }
            let (_, to) = self.range();
            if self.edit().trim.is_some() && !p.paused() && self.at >= to {
                p.pause(true);
                self.at = to;
            }
        }
        if let Some(end) = news.end {
            // From the start again next time. This may be its own task: it
            // ends by itself.
            (self.player, self.at) = (None, self.range().0);
            if let Err(e) = end {
                super::edits::log("media playback failed");
                self.info = Some(Err(crate::base::redact::text(&e)));
            }
        }
        cx.notify();
    }

    /// Whether there was one to come.
    fn cancel_seek(&mut self) -> bool {
        self.seek_generation = self.seek_generation.wrapping_add(1);
        self._seek.take().is_some()
    }

    /// Calls off a seek to come, but keeps its place to play from next time: the
    /// player is still at the one before, so it goes. Whether that one played.
    fn stop_seek(&mut self) -> bool {
        if !self.cancel_seek() {
            return false;
        }
        let played = self.playing();
        (self.player, self._news) = (None, None);
        played
    }

    /// Whether a seek in this file is still the last one.
    fn current_seek(&self, file: &PathBuf, generation: u64) -> bool {
        self.file() == Some(file) && self.seek_generation == generation
    }

    /// Goes to `at` once the mouse rests, playing on if it played.
    fn seek(&mut self, at: f64, cx: &mut Context<Self>) {
        let Some(file) = self.file.clone() else { return };
        self.cancel_seek();
        let generation = self.seek_generation;
        self.at = at;
        let playing = self.playing();
        self._seek = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(70)).await;
            let _ = this.update(cx, |this, cx| {
                if !this.current_seek(&file, generation) {
                    return;
                }
                let at = this.at;
                this.play(at, cx);
                if let Some(p) = this.player.as_ref().filter(|_| !playing) {
                    p.pause(true); // its picture comes all the same
                }
                if let Some(t) = this._seek.take() {
                    t.detach(); // this one, at its end
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    #[cfg(test)]
    pub fn state(&self) -> (bool, f64) {
        (self.playing(), (self.at * 10.).round() / 10.)
    }

    /// Keeps 1 s to 4 s, and goes to 3 s, as the mouse would.
    #[cfg(test)]
    pub fn try_out(&mut self, cx: &mut Context<Self>) {
        let line = self.line.get();
        let x = |t: f64| line.origin.x + line.size.width * (t / self.info().unwrap().length) as f32;
        let (start, one, four, end, three) = (x(0.), x(1.), x(4.), x(99.), x(3.));
        let end = end.min(line.origin.x + line.size.width);
        for (from, to) in [(start, one), (end, four), (three, three)] {
            self.line_pressed(from, cx);
            self.line_dragged(to, cx);
        }
    }

    /// The time at `x` in the window, on the line.
    fn time_at(&self, x: Pixels) -> f64 {
        let line = self.line.get();
        let part = ((x - line.origin.x) / line.size.width.max(px(1.))).clamp(0., 1.);
        f64::from(part) * self.info().map_or(0., |i| i.length)
    }

    fn line_pressed(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let length = self.info().map_or(0., |i| i.length);
        let line = self.line.get();
        let place = |t: f64| line.origin.x + line.size.width * (t / length.max(0.001)) as f32;
        let (from, to) = self.range();
        let (a, b) = (f32::from(x - place(from)).abs(), f32::from(x - place(to)).abs());
        self.hold = Some(match () {
            _ if self.edits.is_none() || a.min(b) > REACH => Hold::Seek,
            // Both at one place: the one that has somewhere to go.
            _ if a < b || a == b && from > 0. => Hold::From,
            _ => Hold::To,
        });
        if matches!(self.hold, Some(Hold::Seek)) {
            self.seek(self.time_at(x), cx);
        }
    }

    fn line_dragged(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let (at, (from, to), length) = (self.time_at(x), self.range(), self.info().map_or(0., |i| i.length));
        let (from, to, show) = match self.hold {
            Some(Hold::Seek) => return self.seek(at, cx),
            Some(Hold::From) => {
                let from = at.min(to - LEAST_TIME).max(0.);
                (from, to, from)
            }
            Some(Hold::To) => {
                let to = at.max(from + LEAST_TIME).min(length);
                (from, to, to)
            }
            _ => return,
        };
        let whole = from <= 0.01 && to >= length - 0.01;
        self.change(|e| e.trim = (!whole).then_some((from, to)));
        self.pause(cx);
        self.seek(show.min(length - 0.05).max(0.), cx);
    }

    /// The mouse, in parts of the picture.
    fn on_picture(&self, p: Point<Pixels>) -> (f32, f32) {
        let b = self.picture.get();
        ((p.x - b.origin.x) / b.size.width.max(px(1.)), (p.y - b.origin.y) / b.size.height.max(px(1.)))
    }

    fn picture_pressed(&mut self, p: Point<Pixels>, cx: &mut Context<Self>) {
        let e = self.edit();
        let Some(crop) = e.crop.filter(|_| e.form != Form::Whole) else { return };
        let (at, b) = (self.on_picture(p), self.picture.get());
        let size = (f32::from(b.size.width), f32::from(b.size.height));
        self.hold = Some(match edges_at(crop, size, (at.0 * size.0, at.1 * size.1), e.form != Form::Free) {
            Some(edges) => Hold::Crop { edges, was: crop, from: at },
            // Outside it: a new one.
            None => Hold::Crop { edges: Edges { right: true, bottom: true, ..Default::default() }, was: [at.0, at.1, 0., 0.], from: at },
        });
        cx.notify();
    }

    fn picture_dragged(&mut self, p: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(Hold::Crop { edges, was, from }) = self.hold else { return };
        let at = self.on_picture(p);
        let ratio = self.ratio(self.edit().form);
        self.change(|e| e.crop = Some(dragged(was, edges, (at.0 - from.0, at.1 - from.1), ratio)));
        cx.notify();
    }

    /// The picture with the frame on it.
    fn framed(&self, picture: Arc<RenderImage>, size: (f32, f32), crop: Option<[f32; 4]>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let k = (self.area.0 / size.0).min(self.area.1 / size.1).min(1.);
        let place = self.picture.clone();
        let shade = |l: f32, t: f32, w: f32, h: f32| div().absolute().left(relative(l)).top(relative(t)).w(relative(w)).h(relative(h)).bg(black().opacity(0.6));
        let primary = cx.theme().primary;
        let marks = crop.map(|[x, y, w, h]| {
            let (r, b) = (x + w, y + h);
            let corner = |cx: f32, cy: f32| div().absolute().left(relative(cx)).top(relative(cy)).size(px(10.)).ml(px(-5.)).mt(px(-5.)).rounded(px(2.)).bg(white()).border_1().border_color(primary);
            div()
                .absolute()
                .inset_0()
                .child(shade(0., 0., 1., y))
                .child(shade(0., b, 1., 1. - b))
                .child(shade(0., y, x, h))
                .child(shade(r, y, 1. - r, h))
                .child(div().absolute().left(relative(x)).top(relative(y)).w(relative(w)).h(relative(h)).border_1().border_color(white()))
                .children([corner(x, y), corner(r, y), corner(x, b), corner(r, b)])
        });
        div()
            .id("framed")
            .shadow_sm() // a white page on white
            .relative()
            .w(px((size.0 * k).max(1.)))
            .h(px((size.1 * k).max(1.)))
            .child(img(picture).size_full().object_fit(ObjectFit::Fill))
            .child(canvas(move |b, _, _| place.set(b), |_, _, _, _| {}).absolute().size_full())
            .children(marks)
            .when(crop.is_some(), |d| {
                d.cursor(CursorStyle::Crosshair)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| this.picture_pressed(ev.position, cx)))
                    .on_drag(Drag, |_, _, _, cx| cx.new(|_| Drag))
                    .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<Drag>, _, cx| this.picture_dragged(ev.event.position, cx)))
            })
    }
}

impl Render for Watch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, primary, soft) = (theme.muted_foreground, theme.primary, theme.muted);
        let icon = crate::icons::icon;
        let playing = self.playing();
        let ext = self.file.as_ref().and_then(|f| f.extension()).map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let sign = match ext.as_str() {
            "pdf" => "file-text",
            e if media::is_sound(e) => "file-music",
            e if media::is_video(e) => "file-video-camera",
            _ => "file-image",
        };
        let ready = matches!(self.info, Some(Ok(_)));
        let edit = self.edit();
        let cropping = edit.crop.filter(|_| self.crops && edit.form != Form::Whole);
        let picture = match (self.frame.clone().or_else(|| self.still.clone()), self.size()) {
            (Some(p), Some(size)) if self.edits.is_some() => self.framed(p, size, cropping, cx).into_any_element(),
            (Some(p), _) => img(p).max_w_full().max_h_full().object_fit(ObjectFit::ScaleDown).into_any_element(),
            // The button to play is there then.
            _ if ready && !playing => div().into_any_element(),
            _ => icon(sign).size(px(48.)).text_color(muted).into_any_element(),
        };
        let button = div().size(px(48.)).rounded_full().bg(black().opacity(0.6)).flex().items_center().justify_center().child(icon("play").size(px(22.)).text_color(white()));
        // Over a frame being chosen, the mouse is for the frame.
        let clicks = ready && cropping.is_none();
        let area = div()
            .id("picture")
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .child(picture)
            .when(clicks && !playing, |d| d.child(div().absolute().inset_0().flex().items_center().justify_center().child(button)))
            .when(clicks, |d| d.cursor_pointer().on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle(cx))));
        let length = self.info().map_or(0., |i| i.length);
        let part = |t: f64| if length > 0. { (t / length).clamp(0., 1.) as f32 } else { 0. };
        let (from, to) = self.range();
        let line = self.line.clone();
        let track = div().relative().w_full().h(px(4.)).rounded_full().bg(soft);
        let track = if self.edits.is_some() {
            let end = |t: f64| div().absolute().left(relative(part(t))).top(px(-6.)).ml(px(-3.)).w(px(6.)).h(px(16.)).rounded(px(2.)).bg(primary);
            track
                .child(div().absolute().left(relative(part(from))).w(relative(part(to) - part(from))).h_full().bg(primary.opacity(0.5)))
                .child(div().absolute().left(relative(part(self.at))).top(px(-4.)).ml(px(-1.)).w(px(2.)).h(px(12.)).bg(cx.theme().foreground))
                .child(end(from))
                .child(end(to))
        } else {
            track.child(div().h_full().rounded_full().bg(primary).w(relative(part(self.at))))
        };
        let times = match edit.trim {
            Some((a, b)) => format!("{} – {}", media::precise(a), media::precise(b)),
            None => media::clock(length),
        };
        let bar = h_flex()
            .gap_2()
            .items_center()
            .text_xs()
            .text_color(muted)
            .child(
                div()
                    .id("play")
                    .p_1()
                    .rounded(px(6.))
                    .hover(|s| s.bg(primary.opacity(0.12)))
                    .child(icon(if playing { "pause" } else { "play" }).size(px(16.)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle(cx))),
            )
            .child(media::clock(self.at))
            .child(
                // Taller than it looks, to be easy to hit.
                div()
                    .id("line")
                    .relative()
                    .flex_1()
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(canvas(move |b, _, _| line.set(b), |_, _, _, _| {}).absolute().size_full())
                    .child(track)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| this.line_pressed(ev.position.x, cx)))
                    .on_drag(Drag, |_, _, _, cx| cx.new(|_| Drag))
                    .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<Drag>, _, cx| this.line_dragged(ev.event.position.x, cx))),
            )
            .child(times);
        let failed = self.info.as_ref().and_then(|i| i.as_ref().err()).map(|e| div().text_xs().text_color(muted).child(e.replace('\n', ". ")));
        v_flex().size_full().gap_2().child(area).when(ready && length > 0., |d| d.child(bar)).children(failed)
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{dragged, edges_at, largest, Edges};

    fn near(a: [f32; 4], b: [f32; 4]) {
        assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4), "{a:?} {b:?}");
    }

    const NONE: Edges = Edges { left: false, top: false, right: false, bottom: false };

    #[test]
    fn a_delayed_seek_only_plays_the_current_file_and_position() {
        let mut watch = super::Watch::new(true);
        let first = std::path::PathBuf::from("first.mp4");
        watch.file = Some(first.clone());
        let generation = watch.seek_generation;
        assert!(watch.current_seek(&first, generation));
        watch.cancel_seek();
        assert!(!watch.current_seek(&first, generation));
        watch.file = Some("second.mp4".into());
        assert!(!watch.current_seek(&first, watch.seek_generation));
    }

    #[test]
    fn a_seek_that_is_called_off_leaves_its_place() {
        let mut watch = super::Watch::new(true);
        assert!(!watch.stop_seek());
        (watch.at, watch._seek) = (7., Some(gpui_kit::Task::ready(())));
        let generation = watch.seek_generation;
        assert!(!watch.stop_seek()); // nothing played
        assert_eq!((watch.at, watch._seek.is_none(), watch.player.is_none()), (7., true, true));
        assert_ne!(watch.seek_generation, generation);
    }

    #[test]
    fn frames_are_dragged_within_the_picture() {
        let c = [0.2, 0.2, 0.4, 0.4];
        near(dragged(c, NONE, (0.9, -0.9), None), [0.6, 0., 0.4, 0.4]);
        near(dragged(c, Edges { left: true, ..NONE }, (0.1, 0.5), None), [0.3, 0.2, 0.3, 0.4]);
        near(dragged(c, Edges { right: true, bottom: true, ..NONE }, (0.1, 9.), None), [0.2, 0.2, 0.5, 0.8]);
        // pulled past the other side, it turns over
        near(dragged(c, Edges { right: true, ..NONE }, (-0.5, 0.), None), [0.1, 0.2, 0.1, 0.4]);
        // never of no size, nor outside
        let tiny = dragged([1., 1., 0., 0.], Edges { right: true, bottom: true, ..NONE }, (0.5, 0.5), None);
        assert!(tiny[0] + tiny[2] <= 1.0001 && tiny[2] > 0.01, "{tiny:?}");
    }

    #[test]
    fn a_form_is_kept() {
        for (edges, d) in [(Edges { right: true, bottom: true, ..NONE }, (0.9, 0.1)), (Edges { left: true, top: true, ..NONE }, (-0.9, -0.05)), (Edges { left: true, bottom: true, ..NONE }, (0.7, 0.3))] {
            let [x, y, w, h] = dragged([0.3, 0.3, 0.3, 0.2], edges, d, Some(1.5));
            assert!((w / h - 1.5).abs() < 1e-3 && x >= 0. && y >= 0. && x + w <= 1.0001 && y + h <= 1.0001, "{x} {y} {w} {h}");
        }
        near(largest(0.5), [0.25, 0., 0.5, 1.]);
        near(largest(2.), [0., 0.25, 1., 0.5]);
    }

    #[test]
    fn takes_hold_of_the_nearest_edge() {
        let at = |p, corners| edges_at([0.25, 0.25, 0.5, 0.5], (200., 100.), p, corners);
        assert_eq!(at((50., 25.), false), Some(Edges { left: true, top: true, ..NONE }));
        assert_eq!(at((150., 50.), false), Some(Edges { right: true, ..NONE }));
        assert_eq!(at((150., 50.), true), Some(NONE)); // a form: moved by its sides
        assert_eq!(at((100., 50.), false), Some(NONE));
        assert_eq!(at((10., 50.), false), None);
    }
}
