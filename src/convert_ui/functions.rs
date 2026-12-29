//! What can be made of files, with which settings, and the jobs that come of
//! them. No window here.

use crate::convert::{out_size, Format, Goal, Job, Kind, Size, Sound};
use crate::core::content::size_text;
use crate::media::{self, Info};
use std::path::{Path, PathBuf};

/// Those ffmpeg reads.
const IMAGES: &[&str] = &["png", "jpg", "jpeg", "jfif", "webp", "bmp", "tif", "tiff", "heic", "avif", "psd"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum What {
    Video,
    /// It moves, but has no sound, and its frames can't be copied.
    Gif,
    Sound,
    Image,
    Pdf,
}

pub fn what(path: &Path) -> Option<What> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    Some(match ext.as_str() {
        "pdf" => What::Pdf,
        "gif" => What::Gif,
        e if IMAGES.contains(&e) => What::Image,
        e if media::is_video(e) => What::Video,
        e if media::is_sound(e) => What::Sound,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Function {
    To(Format),
    /// The kept part, as it is.
    Trim,
    /// The picture as it is, with another file's sound.
    Replace,
    Combine,
    Split,
}

use Format::*;
use Function::*;

pub const GROUPS: [(&str, &[Function]); 5] = [
    ("Video", &[To(H264), To(H265), To(WebM), To(ProRes), To(Gif)]),
    ("Audio", &[To(Mp3), To(M4a), To(Wav)]),
    ("Image", &[To(Jpg), To(Png), To(WebP)]),
    ("No re-encode", &[Trim, Replace]),
    ("PDF", &[Combine, Split]),
];

impl Function {
    pub fn label(self) -> &'static str {
        match self {
            To(H264) => "H.264 (.mp4)",
            To(H265) => "H.265 (.mp4)",
            To(WebM) => "VP9 (.webm)",
            To(ProRes) => "ProRes (.mov)",
            To(M4a) => "AAC (.m4a)",
            To(f) => f.title(),
            Trim => "Trim, stream copy",
            Replace => "Replace audio, stream copy",
            Combine => "Combine PDFs",
            Split => "Split PDF",
        }
    }

    pub fn takes(self, file: &Path) -> bool {
        let Some(is) = what(file) else { return false };
        match self {
            To(f) => match is {
                What::Video => Format::of(Kind::Video).contains(&f),
                What::Gif => Format::of(Kind::Video).contains(&f) && f.makes() == Kind::Video,
                What::Sound => Format::of(Kind::Sound).contains(&f),
                What::Image => Format::of(Kind::Image).contains(&f),
                What::Pdf => false,
            },
            Trim => matches!(is, What::Video | What::Sound),
            Replace => is == What::Video,
            Combine | Split => is == What::Pdf,
        }
    }

    /// Without what the file is called.
    pub fn name(self) -> &'static str {
        let label = self.label();
        label.split_once(" (").map_or(label, |l| l.0)
    }

    /// Why a file that isn't for it is skipped.
    pub fn why_not(self, file: &Path) -> String {
        let is = match what(file) {
            Some(What::Video) => "a video",
            Some(What::Gif) => "a GIF",
            Some(What::Sound) => "an audio file",
            Some(What::Image) => "an image",
            Some(What::Pdf) => "a PDF",
            None => "this file",
        };
        match self {
            To(_) => format!("{} can't be made from {is}", self.name()),
            Trim => "Only videos and audio files can be trimmed".into(),
            Replace => "Only a video's audio can be replaced".into(),
            Combine => "Only PDFs can be combined".into(),
            Split => "Only PDFs can be split".into(),
        }
    }

    /// Of a job for the converter. None: PDFs, which it doesn't do.
    pub fn format(self) -> Option<Format> {
        match self {
            To(f) => Some(f),
            Trim | Replace => Some(Cut),
            Combine | Split => None,
        }
    }

    /// Whether it makes a new picture: only then it can be cropped and resized.
    pub fn draws(self) -> bool {
        matches!(self, To(f) if f.makes() != Kind::Sound)
    }

    pub fn has_fps(self) -> bool {
        matches!(self, To(f) if f.makes() == Kind::Video)
    }

    /// Whether a video's sound can be kept or left out.
    pub fn has_audio(self) -> bool {
        self.has_fps() && self != To(Gif)
    }

    /// How the size is decided, as far as there's a choice.
    pub fn controls(self) -> &'static [Control] {
        match self {
            To(H264 | H265 | WebM) => &[Control::Level, Control::Rate, Control::Bytes],
            To(Mp3 | M4a) => &[Control::Rate, Control::Bytes],
            To(Jpg | WebP) => &[Control::Level, Control::Bytes],
            _ => &[],
        }
    }

    /// For the first files in the list.
    pub fn first_for(files: &[PathBuf]) -> Option<Function> {
        let first = files.iter().find(|f| what(f).is_some())?;
        let jpg = first.extension().is_some_and(|e| ["jpg", "jpeg", "jfif"].iter().any(|j| e.eq_ignore_ascii_case(j)));
        Some(match what(first)? {
            What::Video | What::Gif => To(H264),
            What::Sound => To(Mp3),
            What::Image => To(if jpg { WebP } else { Jpg }),
            What::Pdf => if files.iter().filter(|f| what(f) == Some(What::Pdf)).count() > 1 { Combine } else { Split },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// CRF, or an image's quality.
    Level,
    Rate,
    Bytes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    Source,
    /// The shorter side.
    Short(u32),
    Custom,
}

/// A function's settings. Numbers are as they were typed.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub control: Control,
    /// CRF, quality, or ProRes' profile.
    pub level: String,
    /// kbit/s.
    pub rate: String,
    pub mb: String,
    pub resolution: Resolution,
    pub width: String,
    pub height: String,
    /// None: the source's.
    pub fps: Option<f64>,
    /// kbit/s of a video's sound. None: no sound.
    pub audio: Option<u32>,
    pub sound: Option<PathBuf>,
    /// Ranges of pages, else each page.
    pub ranges: bool,
    pub pages: String,
}

pub const AUDIO_RATES: [u32; 6] = [96, 128, 160, 192, 256, 320];
pub const PROFILES: [&str; 6] = ["422 Proxy", "422 LT", "422", "422 HQ", "4444", "4444 XQ"];

/// 23.976 and the like are these.
const NTSC: f64 = 1000. / 1001.;
const RATES: [f64; 8] = [24. * NTSC, 24., 25., 30. * NTSC, 30., 50., 60. * NTSC, 60.];
/// A GIF's frames last whole hundredths of a second.
const GIF_RATES: [f64; 4] = [10., 20., 25., 50.];
/// The most a GIF gets if nothing else is chosen.
const GIF_FPS: f64 = 15.;

pub fn fps_text(fps: f64) -> String {
    format!("{}", (fps * 1000.).round() / 1000.)
}

fn whole(text: &str) -> Option<u32> {
    text.trim().replace([',', ' '], "").parse().ok()
}

/// 1080 as "1,080".
pub fn grouped(n: u64) -> String {
    let s = n.to_string();
    let first = s.len() % 3;
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && i % 3 == first {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn pixels((w, h): (u32, u32)) -> String {
    format!("{w} × {h}")
}

impl Choice {
    pub fn new(function: Function) -> Choice {
        let level = function.format().and_then(Format::levels).map_or(0, |l| l.1);
        let rate = match function {
            To(Mp3) => 320,
            To(M4a) => 256,
            _ => 12_000,
        };
        let mb = match function {
            To(Jpg | WebP) => "1",
            To(Mp3 | M4a) => "10",
            _ => "100",
        };
        Choice {
            control: function.controls().first().copied().unwrap_or(Control::Level),
            level: level.to_string(),
            rate: rate.to_string(),
            mb: mb.into(),
            resolution: Resolution::Source,
            width: String::new(),
            height: String::new(),
            fps: None,
            audio: Some(192),
            sound: None,
            ranges: false,
            pages: String::new(),
        }
    }

    fn bytes(&self) -> Option<u64> {
        let mb: f64 = self.mb.trim().replace(',', ".").parse().ok()?;
        (mb > 0. && mb < 1e7).then_some((mb * 1e6) as u64).filter(|b| *b > 0)
    }

    fn kbits(&self) -> Option<u32> {
        whole(&self.rate).filter(|k| (1..=1_000_000).contains(k))
    }

    fn goal(&self, function: Function) -> Result<Goal, String> {
        let level = |what: &str| -> Result<Goal, String> {
            let Some((range, _)) = function.format().and_then(Format::levels) else { return Ok(Goal::Level(0)) };
            whole(&self.level).filter(|n| range.contains(n)).map(Goal::Level).ok_or_else(|| format!("{what}: {}-{}", range.start(), range.end()))
        };
        if function.controls().is_empty() {
            return level("Profile");
        }
        match self.control {
            Control::Level => level(if function.has_fps() { "CRF" } else { "Quality" }),
            Control::Rate => self.kbits().map(Goal::Rate).ok_or_else(|| "Bitrate: 1-1,000,000 kbit/s".into()),
            Control::Bytes => self.bytes().map(Goal::Bytes).ok_or_else(|| "File size: a number of MB".into()),
        }
    }

    pub fn size(&self, function: Function) -> Result<Size, String> {
        Ok(match self.resolution {
            _ if !function.draws() => Size::Same,
            Resolution::Source => Size::Same,
            Resolution::Short(n) => Size::Short(n),
            Resolution::Custom => {
                let side = |s: &str| if s.trim().is_empty() { Some(0) } else { whole(s).filter(|n| (1..=16383).contains(n)) };
                match (side(&self.width), side(&self.height)) {
                    (Some(0), Some(0)) => Size::Same,
                    (Some(w), Some(h)) => Size::Exact(w, h),
                    _ => return Err("Width and height: 1-16383".into()),
                }
            }
        })
    }

    /// What the converter is asked for one file.
    pub fn job(&self, function: Function, file: &Path, crop: Option<[f32; 4]>, trim: Option<(f64, f64)>) -> Result<Job, String> {
        let format = function.format().ok_or("Not for the converter")?;
        let sound = match function {
            Replace => Sound::From(self.sound.clone().ok_or("No audio file chosen")?),
            f if f.has_audio() && self.audio.is_none() => Sound::Remove,
            _ => Sound::Keep,
        };
        Ok(Job {
            file: file.into(),
            format,
            goal: self.goal(function)?,
            size: self.size(function)?,
            crop: crop.filter(|_| function.draws()),
            trim: trim.filter(|_| function != Replace && format.makes() != Kind::Image),
            fps: self.fps.filter(|_| function.has_fps()),
            sound,
            audio_rate: self.audio.filter(|_| function.has_audio() && function != To(ProRes)),
        })
    }

    /// The pixels of what's made of a picture of these.
    pub fn out(&self, function: Function, (w, h): (u32, u32), crop: Option<[f32; 4]>) -> (u32, u32) {
        match (function, self.size(function)) {
            (To(f), Ok(size)) if function.draws() => out_size(size, crop, w, h, f),
            _ => (w, h),
        }
    }

    /// kbit/s of the sound in what's made.
    fn sound_rate(&self, info: &Info) -> u64 {
        if info.audio.is_some() { self.audio.unwrap_or(0) as u64 } else { 0 }
    }

    /// What the settings come to for this file, as far as that's plain
    /// arithmetic: "+ 192 kbit/s audio = 12,192 kbit/s, 63 MB".
    pub fn comes_to(&self, function: Function, info: &Info, trim: Option<(f64, f64)>) -> Option<String> {
        let seconds = trim.map_or(info.length, |t| t.1 - t.0);
        if seconds <= 0. {
            return None;
        }
        let mb = |kbits: f64| size_text((kbits * 1000. / 8. * seconds) as u64);
        match (function, self.control) {
            (To(Wav), _) => {
                let bits = if info.deep_audio { 24 } else { 16 };
                let kbits = info.rates.samples? as f64 * info.rates.channels? as f64 * bits as f64 / 1000.;
                Some(format!("= {}", mb(kbits)))
            }
            (To(Mp3 | M4a), Control::Rate) => Some(format!("= {}", mb(self.kbits()? as f64))),
            (To(Mp3 | M4a), Control::Bytes) => Some(format!("max {} kbit/s", grouped(((self.bytes()? as f64 * 8. / seconds / 1000.) as u64).min(320)))),
            (To(H264 | H265 | WebM), Control::Rate) => {
                let (video, audio) = (self.kbits()? as u64, self.sound_rate(info));
                let size = mb((video + audio) as f64);
                Some(if audio == 0 { format!("= {size}") } else { format!("+ {audio} kbit/s audio = {} kbit/s, {size}", grouped(video + audio)) })
            }
            (To(H264 | H265 | WebM), Control::Bytes) => {
                let total = self.bytes()? as f64 * 8. / seconds / 1000.;
                let crf = function.format().and_then(Format::levels)?.1;
                Some(format!("CRF {crf}. If over {} MB: 2-pass, max {} kbit/s", self.mb.trim(), grouped((total as u64).saturating_sub(self.sound_rate(info)))))
            }
            _ => None,
        }
    }

    /// Whether the same comes of both: a number that isn't asked for doesn't count.
    pub fn is_like(&self, function: Function, other: &Choice) -> bool {
        let of = |c: &Choice| c.job(function, Path::new(""), None, None).ok();
        of(self).is_some_and(|job| Some(job) == of(other))
    }
}

/// The frames a second of what a job makes of a video of `fps`.
pub fn out_fps(job: &Job, fps: f64) -> f64 {
    job.fps.unwrap_or(if job.format == Gif { fps.min(GIF_FPS) } else { fps })
}

/// A job's settings in one line: "H.264, CRF 18, AAC 192 kbit/s".
pub fn summary(function: Function, job: &Job) -> String {
    let mut all = vec![function.name().to_string()];
    all.extend(match job.goal {
        Goal::Level(n) => match job.format {
            H264 | H265 | WebM => Some(format!("CRF {n}")),
            ProRes => PROFILES.get(n as usize).map(|p| p.to_string()),
            Jpg | WebP => Some(format!("quality {n}")),
            _ => None,
        },
        Goal::Rate(k) => Some(format!("{} kbit/s", grouped(k as u64))),
        Goal::Bytes(n) => Some(format!("max {} MB", n as f64 / 1e6)),
    });
    all.extend(match (&job.sound, job.audio_rate) {
        (Sound::Remove, _) => Some("no audio".to_string()),
        (_, Some(k)) => Some(format!("{} {k} kbit/s", if job.format == WebM { "Opus" } else { "AAC" })),
        _ => None,
    });
    all.join(", ")
}

/// A resolution to choose, and what it is for the file that shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Pixels {
    pub is: Resolution,
    pub size: (u32, u32),
    pub is_source: bool,
}

impl Pixels {
    pub fn label(&self) -> String {
        format!("{}{}", pixels(self.size), if self.is_source { " (source)" } else { "" })
    }
}

/// What a crop leaves of a picture of these pixels.
pub fn cropped((w, h): (u32, u32), crop: Option<[f32; 4]>) -> (u32, u32) {
    out_size(Size::Same, crop, w, h, Png)
}

/// The resolutions for a picture of these pixels, the largest first.
pub fn resolutions(format: Format, source: (u32, u32), crop: Option<[f32; 4]>) -> Vec<Pixels> {
    let of = |is, size| Pixels { is, size: out_size(size, crop, source.0, source.1, format), is_source: false };
    let shorts: &[u32] = if format == Gif { &[1080, 720, 480] } else { &[2160, 1440, 1080, 720] };
    // What's left of the source, whatever the format makes of that by itself.
    let whole = cropped(source, crop);
    let mut all = vec![of(Resolution::Source, Size::Same)];
    all.extend(shorts.iter().map(|n| of(Resolution::Short(*n), Size::Short(*n))));
    let mut seen = Vec::new();
    all.retain(|p| !seen.contains(&p.size) && {
        seen.push(p.size);
        true
    });
    for p in &mut all {
        p.is_source = p.size.0.abs_diff(whole.0) < 2 && p.size.1.abs_diff(whole.1) < 2;
    }
    all.sort_by_key(|p| std::cmp::Reverse(p.size.0 as u64 * p.size.1 as u64));
    all
}

/// The frame rates to choose, with what each is called.
pub fn rates(function: Function, source: Option<f64>) -> Vec<(Option<f64>, String)> {
    let gif = function == To(Gif);
    let same = match source.filter(|f| *f > 0.) {
        Some(f) if gif && f > GIF_FPS => fps_text(GIF_FPS),
        Some(f) => format!("{} (source)", fps_text(f)),
        None if gif => format!("Source, max {GIF_FPS}"),
        None => "Source".into(),
    };
    let others = if gif { &GIF_RATES[..] } else { &RATES[..] };
    std::iter::once((None, same)).chain(others.iter().map(|f| (Some(*f), fps_text(*f)))).collect()
}

pub struct Preset {
    pub label: &'static str,
    pub function: Function,
    control: Control,
    value: &'static str,
    audio: u32,
}

pub const PRESETS: [Preset; 4] = [
    Preset { label: "WhatsApp: H.264, max 170 MB", function: To(H264), control: Control::Bytes, value: "170", audio: 128 },
    Preset { label: "Audio from video: MP3, 320 kbit/s", function: To(Mp3), control: Control::Rate, value: "320", audio: 192 },
    Preset { label: "H.264, 12,000 kbit/s", function: To(H264), control: Control::Rate, value: "12000", audio: 192 },
    Preset { label: "H.264, 5,000 kbit/s", function: To(H264), control: Control::Rate, value: "5000", audio: 192 },
];

impl Preset {
    pub fn choice(&self) -> Choice {
        let mut c = Choice { control: self.control, audio: Some(self.audio), ..Choice::new(self.function) };
        *(if self.control == Control::Bytes { &mut c.mb } else { &mut c.rate }) = self.value.into();
        c
    }

    /// They're for videos, and one for sounds.
    pub fn fits<'a>(&self, mut files: impl Iterator<Item = &'a PathBuf>) -> bool {
        files.any(|f| matches!(what(f), Some(What::Video | What::Sound)) && self.function.takes(f))
    }

    pub fn of(function: Function, choice: &Choice) -> Option<&'static Preset> {
        PRESETS.iter().find(|p| p.function == function && p.choice().is_like(function, choice))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> impl Iterator<Item = Function> {
        GROUPS.iter().flat_map(|g| g.1).copied()
    }

    fn info(length: f64, audio: bool) -> Info {
        let rates = media::Rates { samples: Some(48_000), channels: Some(2), ..Default::default() };
        Info { length, video: None, audio: audio.then(|| "AAC".into()), deep_audio: false, cover: None, tiles: false, rates }
    }

    #[test]
    fn each_function_takes_its_kinds() {
        let labels = |file: &str| all().filter(|f| f.takes(Path::new(file))).map(Function::label).collect::<Vec<_>>();
        let video = ["H.264 (.mp4)", "H.265 (.mp4)", "VP9 (.webm)", "ProRes (.mov)", "GIF"];
        let sound = ["MP3", "AAC (.m4a)", "WAV"];
        assert_eq!(labels("a.MOV"), [&video[..], &sound, &["Trim, stream copy", "Replace audio, stream copy"]].concat());
        assert_eq!(labels("a.gif"), video);
        assert_eq!(labels("a.wav"), [&sound[..], &["Trim, stream copy"]].concat());
        assert_eq!(labels("a.png"), ["JPG", "PNG", "WebP"]);
        assert_eq!(labels("a.pdf"), ["Combine PDFs", "Split PDF"]);
        assert!(labels("a.txt").is_empty() && labels("pdf").is_empty());
    }

    #[test]
    fn the_first_files_say_what_to_make() {
        let of = |files: &[&str]| Function::first_for(&files.iter().map(PathBuf::from).collect::<Vec<_>>());
        for (files, function) in [
            (&["a.mov", "b.pdf"][..], Some(To(H264))),
            (&["a.wav"], Some(To(Mp3))),
            (&["a.png"], Some(To(Jpg))),
            (&["a.JPG"], Some(To(WebP))),
            (&["a.pdf"], Some(Split)),
            (&["a.pdf", "b.pdf"], Some(Combine)),
            (&["a.txt"], None),
        ] {
            assert_eq!(of(files), function, "{files:?}");
        }
    }

    /// The tray takes only what `Job::from_json` does.
    #[test]
    fn every_function_makes_a_job_the_converter_takes() {
        let file = Path::new(r"C:\a.mov");
        for f in all().filter(|f| f.format().is_some()) {
            for control in f.controls().iter().copied().chain([Choice::new(f).control]) {
                let c = Choice { control, resolution: Resolution::Custom, width: "640".into(), fps: Some(RATES[0]), sound: Some(r"C:\b.wav".into()), ..Choice::new(f) };
                let job = c.job(f, file, Some([0., 0., 0.5, 1.]), Some((1., 2.))).unwrap();
                assert_eq!(Job::from_json(&job.to_json()).as_ref(), Some(&job), "{f:?} {control:?}");
                assert_eq!((job.size, job.crop.is_some()), if f.draws() { (Size::Exact(640, 0), true) } else { (Size::Same, false) }, "{f:?}");
                assert_eq!(job.fps.is_some(), f.has_fps());
            }
        }
        let job = |f, c: Choice| c.job(f, file, None, Some((1., 2.))).unwrap();
        assert_eq!(job(Replace, Choice { sound: Some(r"C:\b.wav".into()), ..Choice::new(Replace) }).sound, Sound::From(r"C:\b.wav".into()));
        assert_eq!(job(To(H264), Choice { audio: None, ..Choice::new(To(H264)) }).sound, Sound::Remove);
        assert_eq!(job(To(ProRes), Choice::new(To(ProRes))).goal, Goal::Level(3));
        assert_eq!(job(To(Jpg), Choice::new(To(Jpg))).trim, None);
    }

    #[test]
    fn a_number_out_of_range_is_said() {
        let of = |c: Choice| c.job(To(H264), Path::new(r"C:\a.mov"), None, None).map(|j| j.goal);
        let new = || Choice::new(To(H264));
        assert_eq!(of(new()), Ok(Goal::Level(18)));
        assert_eq!(of(Choice { level: "52".into(), ..new() }), Err("CRF: 0-51".into()));
        assert_eq!(of(Choice { control: Control::Rate, rate: "12,000".into(), ..new() }), Ok(Goal::Rate(12_000)));
        assert!(of(Choice { control: Control::Rate, rate: String::new(), ..new() }).is_err());
        assert_eq!(of(Choice { control: Control::Bytes, mb: "9,5".into(), ..new() }), Ok(Goal::Bytes(9_500_000)));
        assert!(of(Choice { control: Control::Bytes, mb: "0".into(), ..new() }).is_err());
        assert!(of(Choice { resolution: Resolution::Custom, width: "x".into(), ..new() }).is_err());
        assert!(Choice::new(Replace).job(Replace, Path::new(r"C:\a.mov"), None, None).is_err());
    }

    #[test]
    fn resolutions_are_the_pixels_that_come_out() {
        let labels = |f, size, crop| resolutions(f, size, crop).iter().map(Pixels::label).collect::<Vec<_>>();
        assert_eq!(labels(H264, (3840, 2160), None), ["3840 × 2160 (source)", "2560 × 1440", "1920 × 1080", "1280 × 720"]);
        assert_eq!(labels(H264, (1080, 1920), None), ["1080 × 1920 (source)", "720 × 1280"]);
        assert_eq!(labels(H264, (640, 480), None), ["640 × 480 (source)"]);
        assert_eq!(labels(H264, (1920, 1080), Some([0., 0., 0.5, 1.])), ["960 × 1080 (source)", "720 × 810"]);
        assert_eq!(labels(Gif, (1920, 1080), None), ["1920 × 1080 (source)", "1280 × 720", "853 × 480", "640 × 360"]);
    }

    #[test]
    fn rates_have_the_source_first() {
        let first = |f, fps| rates(f, fps)[0].1.clone();
        assert_eq!(first(To(H264), Some(30. * NTSC)), "29.97 (source)");
        assert_eq!((first(To(H264), None), first(To(Gif), Some(25.)), first(To(Gif), Some(12.))), ("Source".into(), "15".into(), "12 (source)".into()));
        assert_eq!(rates(To(H264), None)[1..].iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), ["23.976", "24", "25", "29.97", "30", "50", "59.94", "60"]);
    }

    #[test]
    fn settings_come_to_a_rate_and_a_size() {
        let of = |f, c: Choice, sound| c.comes_to(f, &info(100., sound), None);
        let new = Choice::new;
        assert_eq!(of(To(H264), new(To(H264)), true), None); // CRF: nobody knows
        let rate = PRESETS[2].choice();
        assert_eq!(of(To(H264), rate.clone(), true).unwrap(), "+ 192 kbit/s audio = 12,192 kbit/s, 145 MB");
        assert_eq!(of(To(H264), rate.clone(), false).unwrap(), "= 143 MB");
        assert_eq!(rate.comes_to(To(H264), &info(100., true), Some((0., 10.))).unwrap(), "+ 192 kbit/s audio = 12,192 kbit/s, 15 MB");
        assert_eq!(of(To(H264), PRESETS[0].choice(), true).unwrap(), "CRF 18. If over 170 MB: 2-pass, max 13,472 kbit/s");
        assert_eq!(of(To(Mp3), new(To(Mp3)), true).unwrap(), "= 3.8 MB");
        assert_eq!(of(To(Wav), new(To(Wav)), true).unwrap(), "= 18 MB");
        assert_eq!(rate.comes_to(To(H264), &info(0., true), None), None);
    }

    #[test]
    fn a_line_says_what_a_file_was_sent_with() {
        let of = |f, c: Choice| summary(f, &c.job(f, Path::new(r"C:\a.mov"), None, None).unwrap());
        assert_eq!(of(To(H264), Choice::new(To(H264))), "H.264, CRF 18, AAC 192 kbit/s");
        assert_eq!(of(To(H264), PRESETS[0].choice()), "H.264, max 170 MB, AAC 128 kbit/s");
        assert_eq!(of(To(WebM), Choice { audio: None, ..Choice::new(To(WebM)) }), "VP9, CRF 24, no audio");
        assert_eq!(of(To(ProRes), Choice::new(To(ProRes))), "ProRes, 422 HQ");
        assert_eq!(of(To(Mp3), Choice::new(To(Mp3))), "MP3, 320 kbit/s");
        assert_eq!((of(To(Png), Choice::new(To(Png))), of(Trim, Choice::new(Trim))), ("PNG".into(), "Trim, stream copy".into()));
        assert_eq!(To(H264).why_not(Path::new("a.pdf")), "H.264 can't be made from a PDF");
    }

    #[test]
    fn a_preset_is_one_until_it_is_edited() {
        let of = |f, c: &Choice| Preset::of(f, c).map(|p| p.label);
        for p in &PRESETS {
            assert_eq!(of(p.function, &p.choice()), Some(p.label));
        }
        let mut c = PRESETS[0].choice();
        c.rate = "1".into(); // not what's asked for
        assert_eq!(of(To(H264), &c), Some(PRESETS[0].label));
        c.mb = "16".into();
        assert_eq!(of(To(H264), &c), None);
        assert_eq!(of(To(H265), &PRESETS[2].choice()), None);

        let fit = |file: &str| PRESETS.iter().map(|p| p.fits([PathBuf::from(file)].iter())).collect::<Vec<_>>();
        assert_eq!((fit("a.mp4"), fit("a.wav"), fit("a.png")), (vec![true; 4], vec![false, true, false, false], vec![false; 4]));
    }
}
