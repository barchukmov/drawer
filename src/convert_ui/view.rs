//! What the convert window looks like.

use super::functions::{cropped, fps_text, grouped, out_fps, pixels, rates, resolutions, summary, Choice, Control, Function, Preset, Resolution, AUDIO_RATES, GROUPS, PROFILES};
use super::list::{File, Known, State};
use super::{Converter, SaveTo, Typed};
use crate::convert::{facts, out_size, Format, Job, Kind};
use crate::converting::Request;
use crate::core::content::size_text;
use crate::icons::icon;
use crate::media::{self, clock};
use crate::settings_ui::title_bar::title_bar;
use crate::spotlight::views::file::sign;
use crate::spotlight::watch::Form;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;

const PAD: f32 = 16.;
/// Every control's height, and so every label's.
const CONTROL: f32 = 24.;
const LABEL: f32 = 96.;
/// A dropdown with a box beside it.
const SHORT: f32 = 124.;
/// The bars above and below the list and the settings.
const BARS: f32 = 32. + BOTTOM;
const BOTTOM: f32 = 52.;
/// What the most settings need.
const SETTINGS: f32 = 332.;
/// The preview's line to go anywhere in it, and the gap above.
const LINE: f32 = 36.;

const FORMS: [(Form, &str); 7] =
    [(Form::Whole, "Off"), (Form::Free, "Free"), (Form::Ratio(1, 1), "1:1"), (Form::Ratio(16, 9), "16:9"), (Form::Ratio(9, 16), "9:16"), (Form::Ratio(4, 3), "4:3"), (Form::Ratio(4, 5), "4:5")];

/// What's dragged to another place in the list.
#[derive(Clone)]
struct Moved {
    path: PathBuf,
    name: SharedString,
}

impl Render for Moved {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div().px_3().py_1().rounded(theme.radius).border_1().border_color(theme.ring).bg(theme.background).text_color(theme.foreground).text_sm().child(self.name.clone())
    }
}

/// An entry of a dropdown.
enum Entry<T> {
    Head(&'static str),
    Item(SharedString, bool, T),
}

/// A dropdown that shows what's chosen.
fn menu<T: Clone + 'static, F: Fn(&mut Converter, T, &mut Window, &mut Context<Converter>) + 'static>(
    id: &'static str,
    shown: SharedString,
    entries: Vec<Entry<T>>,
    disabled: bool,
    set: F,
    cx: &mut Context<Converter>,
) -> impl IntoElement + use<T, F> {
    let this = cx.weak_entity();
    let entries = std::rc::Rc::new(entries);
    let set = std::rc::Rc::new(set);
    Button::new(id).small().outline().w_full().label(shown).dropdown_caret(true).disabled(disabled).dropdown_menu(move |menu, _, _| {
        entries.iter().enumerate().fold(menu.min_w(px(200.)), |menu, (i, entry)| match entry {
            Entry::Head(name) => if i > 0 { menu.separator() } else { menu }.label(*name),
            Entry::Item(name, checked, value) => {
                let (this, set, value) = (this.clone(), set.clone(), value.clone());
                menu.item(PopupMenuItem::new(name.clone()).checked(*checked).on_click(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| set(this, value.clone(), window, cx));
                }))
            }
        })
    })
}

/// A setting: its name, its control, and maybe what that comes to.
fn setting(name: &'static str, control: impl IntoElement, note: Option<String>, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .w_full()
        .items_start()
        .gap_3()
        .child(div().w(px(LABEL)).h(px(CONTROL)).flex_shrink_0().flex().items_center().text_sm().text_color(muted).child(name))
        .child(v_flex().flex_1().min_w_0().gap_1().child(control).children(note.map(|n| div().text_xs().line_height(px(16.)).text_color(muted).child(n))))
}

/// A dropdown, and boxes beside it.
fn beside(menu: impl IntoElement) -> Div {
    h_flex().w_full().h(px(CONTROL)).items_center().gap_2().child(div().w(px(SHORT)).flex_shrink_0().child(menu))
}

fn plain(text: impl Into<SharedString>) -> Div {
    div().h(px(CONTROL)).flex().items_center().text_sm().child(text.into())
}

/// `a`, or `a → b` if something else comes of it.
fn becomes(a: String, b: String) -> String {
    if a == b { a } else { format!("{a} → {b}") }
}

impl Converter {
    fn number(&self, typed: Typed, width: f32, unit: &'static str, cx: &App) -> Div {
        let muted = cx.theme().muted_foreground;
        h_flex()
            .items_center()
            .gap_1p5()
            .child(Input::new(self.input(typed)).small().w(px(width)))
            .when(!unit.is_empty(), |d| d.child(div().text_sm().text_color(muted).child(unit)))
    }

    /// The two lines that say what a file is, and what comes of it: by what it was
    /// started with, else by what's chosen now.
    fn details(&self, f: &File, choice: &Choice, cx: &App) -> (String, String) {
        let sent = f.asked().map(|a| match (a.job(), &a.what) {
            (Some(job), _) => format!("→ {}", summary(a.function, job)),
            (_, Request::Separate(_, Some(pages))) => format!("→ {}, {pages}", a.function.name()),
            _ => format!("→ {}", a.function.name()),
        });
        let info = match &f.known {
            Known::Media(info) => info,
            Known::Pages(n) => return (format!("{n} page{}", if *n == 1 { "" } else { "s" }), sent.unwrap_or_default()),
            Known::Unreadable(why) => return (why.replace('\n', ". "), sent.unwrap_or_default()),
            Known::Not | Known::Reading => return (String::new(), sent.unwrap_or_default()),
        };
        let job: Option<Job> = match f.asked() {
            Some(asked) => asked.job().cloned(),
            None => {
                let edit = self.watch.read(cx).edit_of(&f.path);
                Some(self.function).filter(|function| function.takes(&f.path)).and_then(|function| choice.job(function, &f.path, edit.crop(), edit.trim).ok())
            }
        };
        let job = job.as_ref();
        let mut first = Vec::new();
        let moves = info.length > 0.;
        if let Some((v, (w, h))) = info.video.as_ref().zip(f.pixels()) {
            first.push(becomes(pixels((w, h)), pixels(job.map_or((w, h), |j| out_size(j.size, j.crop, w, h, j.format)))));
            if v.fps > 0. && moves {
                first.push(format!("{} fps", becomes(fps_text(v.fps), fps_text(job.map_or(v.fps, |j| out_fps(j, v.fps))))));
            }
        }
        if moves {
            first.push(becomes(clock(info.length), clock(job.and_then(|j| j.trim).map_or(info.length, |(a, b)| b - a))));
        }
        if let Some(sent) = sent {
            return (first.join(" · "), sent);
        }
        let mut second = Vec::new();
        let kbits = |rate: Option<u64>| rate.filter(|_| moves).map(|r| format!(" {} kbit/s", grouped(r.div_ceil(1000)))).unwrap_or_default();
        if let Some(v) = &info.video {
            second.push(format!("{}{}", v.codec, kbits(info.rates.video)));
        }
        if let Some(audio) = &info.audio {
            second.push(format!("{audio}{}", kbits(info.rates.audio)));
        }
        if info.rates.video.is_none() && info.video.is_some() && moves {
            second.extend(info.rates.total.map(|t| format!("{} kbit/s total", grouped(t.div_ceil(1000)))));
        }
        (first.join(" · "), second.join(" · "))
    }

    fn row(&self, ix: usize, choice: &Choice, cx: &mut Context<Self>) -> AnyElement {
        let f = &self.list.files[ix];
        let theme = cx.theme();
        let (muted, danger, primary, soft, mark) = (theme.muted_foreground, theme.danger, theme.primary, theme.muted, theme.ring);
        let selected = self.list.index() == Some(ix);
        let (hover, active, radius) = (theme.list_hover, theme.list_active, theme.radius);
        // What was started is so whatever is chosen now.
        let skipped = f.state == State::Ready && !self.function.takes(&f.path);
        let (first, mut second) = self.details(f, choice, cx);
        let mut second_color = muted;
        let state = match &f.state {
            State::Failed(why) => {
                (second, second_color) = (why.replace('\n', ". "), danger);
                div().text_color(danger).child("Failed")
            }
            State::Ready if skipped => div().child("Skipped"),
            State::Ready if self.function == Function::Trim && self.watch.read(cx).edit_of(&f.path).trim.is_none() => div().child("No trim"),
            State::Ready => div().child("Ready"),
            State::Running(None) => div().child("Queued"),
            State::Running(Some(p)) => div().text_color(primary).child(format!("{p}%")),
            State::Done(_) => div().text_color(theme.success).child("Done"),
        };
        let state = state.id(("state", ix)).when(skipped, |d| {
            let why: SharedString = self.function.why_not(&f.path).into();
            d.tooltip(move |window, cx| Tooltip::new(why.clone()).build(window, cx))
        });
        let made = if let State::Done(made) = &f.state { Some(made.clone()) } else { None };
        let reveal = made.clone().map(|made| {
            Button::new(("reveal", ix)).xsmall().ghost().icon(icon("folder")).tooltip("Show in folder").on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.reveal(made.clone());
            }))
        });
        let bar = if let State::Running(Some(p)) = f.state { Some(p) } else { None };
        let line = |text: String, color: Hsla| div().text_xs().line_height(px(16.)).text_color(color).truncate().child(text);
        let name: SharedString = f.name().into();
        let (path, over) = (f.path.clone(), f.path.clone());
        let base = div()
            .id(("file", ix))
            .relative()
            .flex_shrink_0()
            .h(px(62.))
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .rounded(radius)
            .when(selected, |d| d.bg(active))
            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
            .on_drag(Moved { path: f.path.clone(), name: name.clone() }, |m, _, _, cx| cx.new(|_| m.clone()))
            // Drawn over the row, so nothing shifts while dragging.
            .drag_over::<Moved>(move |s, _, _, _| s.bg(mark.opacity(0.15)))
            .on_drop(cx.listener(move |this, m: &Moved, _, cx| {
                this.list.move_to(&m.path, &over);
                cx.notify();
            }))
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                this.select(&path, cx);
                if let Some(made) = made.clone().filter(|_| ev.click_count() == 2) {
                    this.reveal(made);
                }
            }));
        base.child(
            h_flex()
                .size_full()
                .min_w_0()
                .gap_3()
                .items_center()
                .when(skipped, |d| d.opacity(0.5))
                .child(div().w(px(32.)).flex_shrink_0().flex().justify_center().child(sign(&f.path, false, f.modified, cx)))
                .child(v_flex().flex_1().min_w_0().child(div().text_sm().line_height(px(20.)).truncate().child(name)).child(line(first, muted)).when(!second.is_empty(), |d| d.child(line(second, second_color))))
                .child(
                    v_flex()
                        .flex_shrink_0()
                        .items_end()
                        .text_xs()
                        .text_color(muted)
                        .child(div().h(px(20.)).flex().items_center().child(size_text(f.size)))
                        .child(h_flex().h(px(20.)).gap_1().items_center().children(reveal).child(state)),
                ),
        )
        .children(bar.map(|p| div().absolute().bottom(px(2.)).left_3().right_3().h(px(2.)).rounded_full().bg(soft).child(div().h_full().rounded_full().bg(primary).w(relative(p as f32 / 100.)))))
        .into_any_element()
    }

    fn files(&self, choice: &Choice, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows: Vec<AnyElement> = (0..self.list.files.len()).map(|ix| self.row(ix, choice, cx)).collect();
        let empty = rows.is_empty();
        let stuck = self.list.files.iter().all(File::is_running);
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let count = match rows.len() {
            0 => String::new(),
            1 => "1 file".into(),
            n => format!("{n} files"),
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(40.))
                    .px_4()
                    .gap_2()
                    .items_center()
                    .child(Button::new("add").small().outline().icon(icon("plus")).label("Add files").on_click(cx.listener(|this, _, window, cx| this.pick_files(window, cx))))
                    .child(Button::new("clear").small().ghost().label("Clear").disabled(stuck).on_click(cx.listener(|this, _, _, cx| this.clear(cx))))
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(muted).child(count)),
            )
            .when(!empty, |d| {
                d.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(v_flex().id("files").size_full().px_2().overflow_y_scroll().track_scroll(&self.rows).children(rows))
                        .vertical_scrollbar(&self.rows),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .mx_4()
                    .mt_2()
                    .mb_4()
                    .h(px(56.))
                    .when(empty, |d| d.flex_1())
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_dashed()
                    .border_color(border)
                    .text_sm()
                    .text_color(muted)
                    .child("Drop files or folders anywhere here"),
            )
    }

    // -------------------------------------------------------- the settings ----

    fn preset_row(&self, choice: &Choice, cx: &mut Context<Self>) -> Option<Div> {
        let all: Vec<&'static Preset> = self.presets().collect();
        if all.is_empty() {
            return None;
        }
        let now = Preset::of(self.function, choice).filter(|p| all.iter().any(|q| q.label == p.label));
        let entries = all.into_iter().map(|p| Entry::Item(p.label.into(), now.is_some_and(|n| n.label == p.label), p)).collect();
        let menu = menu("preset", now.map_or("Custom", |p| p.label).into(), entries, false, |this, p, window, cx| this.use_preset(p, window, cx), cx);
        Some(setting("Preset", menu, None, cx))
    }

    fn function_row(&self, cx: &mut Context<Self>) -> Div {
        let entries = GROUPS.iter().flat_map(|(name, all)| std::iter::once(Entry::Head(name)).chain(all.iter().map(|f| Entry::Item(f.label().into(), *f == self.function, *f)))).collect();
        setting("Convert to", menu("function", self.function.label().into(), entries, false, |this, f, window, cx| this.choose(f, window, cx), cx), None, cx)
    }

    /// CRF, a bitrate or a file size.
    fn control_row(&self, choice: &Choice, comes_to: Option<String>, cx: &mut Context<Self>) -> Option<Div> {
        let controls = self.function.controls();
        if controls.is_empty() {
            return None;
        }
        let image = self.function.format().is_some_and(|f| f.makes() == Kind::Image);
        let name = |c| match c {
            Control::Level if image => "Quality",
            Control::Level => "CRF",
            Control::Rate => "Bitrate",
            Control::Bytes => "File size",
        };
        let entries = controls.iter().map(|c| Entry::Item(name(*c).into(), *c == choice.control, *c)).collect();
        let how = menu("control", name(choice.control).into(), entries, false, |this, to, _, cx| this.change(|c| c.control = to, cx), cx);
        let row = beside(how);
        let sound = self.function.format().is_some_and(|f| f.makes() == Kind::Sound);
        let row = match choice.control {
            Control::Level => row.child(self.number(Typed::Level, 64., "", cx)),
            Control::Rate if sound => {
                let entries = AUDIO_RATES.map(|k| Entry::Item(format!("{k} kbit/s").into(), choice.rate == k.to_string(), k)).into();
                row.child(div().flex_1().min_w_0().child(menu("rate", format!("{} kbit/s", choice.rate).into(), entries, false, |this, k, _, cx| this.change(|c| c.rate = k.to_string(), cx), cx)))
            }
            Control::Rate => row.child(self.number(Typed::Rate, 84., "kbit/s", cx)),
            Control::Bytes => row.child(self.number(Typed::Mb, 84., "MB", cx)),
        };
        let note = match (choice.control, self.function.format().and_then(Format::levels)) {
            (Control::Level, Some((range, _))) => Some(format!("{}-{}, {} = larger file", range.start(), range.end(), if image { "higher" } else { "lower" })),
            _ => comes_to,
        };
        Some(setting("Rate control", row, note, cx))
    }

    fn resolution_row(&self, format: Format, choice: &Choice, crop: Option<[f32; 4]>, cx: &mut Context<Self>) -> Div {
        let size = self.list.selected().filter(|f| self.function.takes(&f.path)).and_then(File::pixels);
        let custom = choice.resolution == Resolution::Custom;
        // What's chosen may be larger than this file: then it's the source's size.
        let out = size.map(|s| choice.out(self.function, s, crop));
        let mut entries: Vec<(SharedString, bool, Resolution)> = match size {
            Some(s) => resolutions(format, s, crop).into_iter().map(|p| (p.label().into(), !custom && Some(p.size) == out, p.is)).collect(),
            None => {
                let short = |n: u32| (SharedString::from(format!("{n} px, shorter side")), choice.resolution == Resolution::Short(n), Resolution::Short(n));
                let source = if format == Format::Gif { "Source, max 640 px wide" } else { "Source" };
                std::iter::once((source.into(), choice.resolution == Resolution::Source, Resolution::Source)).chain([2160, 1440, 1080, 720].map(short)).collect()
            }
        };
        entries.push(("Custom".into(), custom, Resolution::Custom));
        let shown = entries.iter().find(|e| e.1).map(|e| e.0.clone()).unwrap_or_default();
        let entries = entries.into_iter().map(|(name, on, is)| Entry::Item(name, on, is)).collect();
        let how = menu("resolution", shown, entries, false, |this, to, _, cx| this.change(|c| c.resolution = to, cx), cx);
        if !custom {
            return setting("Resolution", how, None, cx);
        }
        let boxes = beside(how).child(self.number(Typed::Width, 50., "", cx)).child(div().text_sm().text_color(cx.theme().muted_foreground).child("×")).child(self.number(Typed::Height, 50., "", cx));
        setting("Resolution", boxes, out.map(|o| format!("= {}", pixels(o))), cx)
    }

    fn fps_row(&self, choice: &Choice, cx: &mut Context<Self>) -> Div {
        let source = self.list.selected().filter(|f| self.function.takes(&f.path)).and_then(File::fps);
        let all = rates(self.function, source);
        let shown = all.iter().find(|r| r.0 == choice.fps).map(|r| r.1.clone()).unwrap_or_default();
        let entries = all.into_iter().map(|(fps, name)| Entry::Item(name.into(), fps == choice.fps, fps)).collect();
        setting("Frame rate", menu("fps", shown.into(), entries, false, |this, fps, _, cx| this.change(|c| c.fps = fps, cx), cx), None, cx)
    }

    fn audio_row(&self, format: Format, choice: &Choice, cx: &mut Context<Self>) -> Div {
        let name = |k: u32| match format {
            Format::ProRes => "PCM".to_string(),
            Format::WebM => format!("Opus, {k} kbit/s"),
            _ => format!("AAC, {k} kbit/s"),
        };
        let rates = if format == Format::ProRes { &[192][..] } else { &AUDIO_RATES[..] };
        let mut entries: Vec<Entry<Option<u32>>> = rates.iter().map(|k| Entry::Item(name(*k).into(), choice.audio == Some(*k), Some(*k))).collect();
        entries.push(Entry::Item("Remove".into(), choice.audio.is_none(), None));
        let shown = choice.audio.map_or("Remove".into(), name);
        setting("Audio", menu("audio", shown.into(), entries, false, |this, to, _, cx| this.change(|c| c.audio = to, cx), cx), None, cx)
    }

    fn crop_row(&self, cx: &mut Context<Self>) -> Div {
        let watch = self.watch.read(cx);
        let (form, there) = (watch.edit().form, watch.size().is_some());
        let crop = watch.edit().crop();
        let cut = self.list.selected().and_then(File::pixels).filter(|_| crop.is_some()).map(|s| pixels(cropped(s, crop)));
        let shown = FORMS.iter().find(|f| f.0 == form).map_or("Free", |f| f.1);
        let entries = FORMS.iter().map(|(f, name)| Entry::Item((*name).into(), *f == form, *f)).collect();
        let how = menu("crop", shown.into(), entries, !there, |this, form, _, cx| this.watch.update(cx, |w, cx| w.set_form(form, cx)), cx);
        setting("Crop", beside(how).children(cut.map(plain)), None, cx)
    }

    fn own_rows(&self, choice: &Choice, cx: &mut Context<Self>) -> Vec<Div> {
        let mut all = Vec::new();
        let selected = self.list.selected().filter(|f| self.function.takes(&f.path));
        let edit = self.watch.read(cx).edit();
        let comes_to = selected.and_then(File::info).and_then(|i| choice.comes_to(self.function, i, edit.trim));
        if self.function == Function::To(Format::Wav) {
            all.extend(comes_to.clone().map(|c| setting("File size", plain(c), None, cx)));
        }
        all.extend(self.control_row(choice, comes_to, cx));
        if self.function == Function::To(Format::ProRes) {
            let entries = PROFILES.iter().enumerate().map(|(n, p)| Entry::Item((*p).into(), choice.level == n.to_string(), n)).collect();
            let shown = choice.level.parse::<usize>().ok().and_then(|n| PROFILES.get(n)).copied().unwrap_or_default();
            all.push(setting("Profile", menu("profile", shown.into(), entries, false, |this, n, _, cx| this.change(|c| c.level = n.to_string(), cx), cx), None, cx));
        }
        if let Some(format) = self.function.format().filter(|_| self.function.draws()) {
            all.push(self.resolution_row(format, choice, edit.crop(), cx));
            if self.function.has_fps() {
                all.push(self.fps_row(choice, cx));
            }
            if self.function.has_audio() {
                all.push(self.audio_row(format, choice, cx));
            }
            all.push(self.crop_row(cx));
        }
        match self.function {
            Function::Trim => {
                let shown = edit.trim.map_or("Not set".into(), |(a, b)| format!("{} – {}", media::precise(a), media::precise(b)));
                all.push(setting("Trim", plain(shown), None, cx));
            }
            Function::Replace => {
                let name = choice.sound.as_ref().and_then(|f| f.file_name()).map_or("Choose file…".into(), |n| n.to_string_lossy().into_owned());
                let pick = Button::new("sound").small().outline().max_w_full().label(name).on_click(cx.listener(|this, _, window, cx| this.pick_sound(window, cx)));
                all.push(setting("New audio", h_flex().w_full().child(pick), None, cx));
            }
            Function::Split => {
                let name = |ranges| if ranges { "Ranges" } else { "Every page" };
                let entries = [false, true].map(|r| Entry::Item(name(r).into(), choice.ranges == r, r)).into();
                let how = menu("pages", name(choice.ranges).into(), entries, false, |this, to, _, cx| this.change(|c| c.ranges = to, cx), cx);
                all.push(setting("Pages", beside(how).when(choice.ranges, |d| d.child(div().flex_1().min_w_0().child(Input::new(self.input(Typed::Pages)).small().w_full()))), None, cx));
            }
            _ => {}
        }
        all
    }

    fn panel(&self, choice: &Choice, preview: f32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = self.preset_row(choice, cx).into_iter().chain([self.function_row(cx)]).collect::<Vec<_>>();
        let own = self.own_rows(choice, cx);
        let muted = cx.theme().muted_foreground;
        let facts = self.function.format().map(|f| div().pl(px(LABEL + 12.)).pt_1().text_xs().text_color(muted).child(facts(f)));
        v_flex()
            .size_full()
            .child(
                div().flex_shrink_0().h(px(preview)).px(px(PAD)).pt(px(PAD)).when(self.list.selected().is_some(), |d| d.child(self.watch.clone())),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(v_flex().id("settings").size_full().overflow_y_scroll().track_scroll(&self.settings).px(px(PAD)).py_2().gap_2().children(rows).children(own).children(facts))
                    .vertical_scrollbar(&self.settings),
            )
    }

    // ------------------------------------------------------------ the rest ----

    /// What's to say in one line, and whether it's bad.
    fn status(&self, wrong: Option<String>) -> (String, bool) {
        let mut said = None;
        if self.list.is_running() {
            let left = self.list.files.iter().filter(|f| f.is_running()).count();
            said = Some(format!("{} of {}", self.sent.saturating_sub(left), self.sent));
        }
        let more = self.note.clone().or(wrong.filter(|w| !w.is_empty()).map(|w| (w, false)));
        if let Some((more, bad)) = more {
            return (said.into_iter().chain([more]).collect::<Vec<_>>().join(" · "), bad);
        }
        if let Some(said) = said {
            return (said, false);
        }
        match self.list.ends() {
            (0, 0) => Default::default(),
            (n, 0) => (format!("{n} done"), false),
            (0, n) => (format!("{n} failed"), true),
            (done, failed) => (format!("{done} done, {failed} failed"), true),
        }
    }

    fn bottom(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let running = self.list.is_running();
        let (files, wrong) = match self.plan(cx) {
            Ok(plan) => (plan.files(), None),
            Err(why) => (0, Some(why)),
        };
        let save = &self.memory.save;
        let mut entries = vec![(SharedString::from("Same folder as each file"), SaveTo::Beside), ("Downloads".into(), SaveTo::Downloads)];
        if let SaveTo::Folder(f) = save {
            entries.push((f.display().to_string().into(), save.clone()));
        }
        let shown = entries.iter().find(|e| e.1 == *save).map(|e| e.0.clone()).unwrap_or_default();
        let entries = entries.into_iter().map(|(name, to)| Entry::Item(name, to == *save, Some(to))).chain([Entry::Item("Choose folder…".into(), false, None)]).collect();
        let to = menu("save", shown, entries, false, |this, to, window, cx| match to {
            Some(to) => this.save_to(to, cx),
            None => this.pick_folder(window, cx),
        }, cx);
        let (status, bad) = self.status(wrong);
        let (border, muted, danger) = (cx.theme().border, cx.theme().muted_foreground, cx.theme().danger);
        let label = match files {
            0 => "Start".into(),
            1 => "Start 1 file".into(),
            n => format!("Start {n} files"),
        };
        let start = Button::new("start").primary().small().min_w(px(110.)).label(label).disabled(files == 0).on_click(cx.listener(|this, _, _, cx| this.start(cx)));
        let cancel = running.then(|| Button::new("cancel").outline().small().min_w(px(76.)).label("Cancel").disabled(!self.list.can_stop()).on_click(cx.listener(|this, _, _, cx| this.cancel(cx))));
        h_flex()
            .flex_shrink_0()
            .h(px(BOTTOM))
            .px_4()
            .gap_3()
            .items_center()
            .border_t_1()
            .border_color(border)
            .child(div().flex_shrink_0().text_sm().text_color(muted).child("Save to"))
            .child(div().w(px(230.)).flex_shrink_0().child(to))
            .child(div().flex_1().min_w_0().text_sm().text_right().truncate().text_color(if bad { danger } else { muted }).child(status))
            .children(cancel)
            .child(start)
    }
}

impl Render for Converter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.dropping &= cx.has_active_drag(); // they may have left the window
        let view = window.viewport_size();
        let right = (f32::from(view.width) * 0.5).clamp(412., 560.);
        let preview = (f32::from(view.height) - BARS - SETTINGS).clamp(130., 440.);
        let crops = self.function.draws();
        self.watch.update(cx, |w, cx| w.set_place((right - 2. * PAD, preview - PAD - LINE), crops, cx));
        let choice = self.choice();
        let theme = cx.theme();
        let (background, foreground, border, primary) = (theme.background, theme.foreground, theme.border, theme.primary);
        v_flex()
            .id("convert")
            .relative()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(&ev.keystroke, window, cx)))
            .on_drag_move(cx.listener(|this, _: &DragMoveEvent<ExternalPaths>, _, cx| {
                if !std::mem::replace(&mut this.dropping, true) {
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(|this, files: &ExternalPaths, window, cx| {
                this.dropping = false;
                this.add(files.paths().to_vec(), window, cx);
                cx.notify();
            }))
            .child(title_bar("Convert", window, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.files(&choice, cx))
                    .child(div().w(px(right)).h_full().flex_shrink_0().border_l_1().border_color(border).child(self.panel(&choice, preview, cx))),
            )
            .child(self.bottom(cx))
            .when(self.dropping, |d| d.child(div().absolute().inset_0().border_2().border_color(primary).bg(primary.opacity(0.08))))
    }
}
