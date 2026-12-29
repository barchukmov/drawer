//! Makes another kind of file of an image, video or sound, with ffmpeg.

use crate::platform::process::{Helper, HelperError, Stream};
use crate::platform::wide_path;
use crate::media::{self, Info, Video};
use serde_json::{json, Value};
use std::cell::Cell;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read as _};
use std::ops::{ControlFlow, RangeInclusive};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    Video,
    Sound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    H264,
    H265,
    WebM,
    ProRes,
    Gif,
    Mp3,
    M4a,
    Wav,
    Jpg,
    Png,
    WebP,
    /// The source's own kind, copied and not encoded anew.
    Cut,
}

use Format::*;

impl Format {
    pub const ALL: [Format; 12] = [H264, H265, WebM, ProRes, Gif, Mp3, M4a, Wav, Jpg, Png, WebP, Cut];

    pub fn id(self) -> &'static str {
        match self {
            H264 => "h264",
            H265 => "h265",
            WebM => "webm",
            ProRes => "prores",
            Gif => "gif",
            Mp3 => "mp3",
            M4a => "m4a",
            Wav => "wav",
            Jpg => "jpg",
            Png => "png",
            WebP => "webp",
            Cut => "cut",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.id() == id)
    }

    pub fn title(self) -> &'static str {
        match self {
            H264 => "MP4 (H.264)",
            H265 => "MP4 (H.265)",
            WebM => "WebM",
            ProRes => "MOV (ProRes)",
            Gif => "GIF",
            Mp3 => "MP3",
            M4a => "M4A",
            Wav => "WAV",
            Jpg => "JPG",
            Png => "PNG",
            WebP => "WebP",
            Cut => "Same as the original",
        }
    }

    /// Empty for `Cut`: that has its source's.
    pub fn ext(self) -> &'static str {
        match self {
            Cut => "",
            H264 | H265 => "mp4",
            ProRes => "mov",
            f => f.id(),
        }
    }

    /// `Cut` makes a sound of a sound, too.
    pub fn makes(self) -> Kind {
        match self {
            H264 | H265 | WebM | ProRes | Gif | Cut => Kind::Video,
            Mp3 | M4a | Wav => Kind::Sound,
            Jpg | Png | WebP => Kind::Image,
        }
    }

    /// What a file of this kind can become, beside `Cut`.
    pub fn of(from: Kind) -> &'static [Format] {
        match from {
            Kind::Video => &[H264, H265, WebM, ProRes, Gif, Mp3, M4a, Wav],
            Kind::Sound => &[Mp3, M4a, Wav],
            Kind::Image => &[Jpg, Png, WebP],
        }
    }

    /// Whether it takes a goal; the others are as big as they are.
    pub fn lossy(self) -> bool {
        !matches!(self, ProRes | Gif | Wav | Png | Cut)
    }

    /// What [`Goal::Level`] can be, and the usual one. None for those that have
    /// no such number.
    pub fn levels(self) -> Option<(RangeInclusive<u32>, u32)> {
        Some(match self {
            H264 => (0..=51, 18),
            H265 => (0..=51, 20),
            WebM => (0..=63, 24),
            ProRes => (0..=5, 3),
            Jpg | WebP => (1..=100, 92),
            Gif | Mp3 | M4a | Wav | Png | Cut => return None,
        })
    }
}

// Both in `facts` and in what ffmpeg gets, so they're macros: `concat!` takes no constants.
macro_rules! x26_preset {
    () => {
        "medium"
    };
}
macro_rules! vp9_speed {
    () => {
        "2"
    };
}
macro_rules! gif_fps {
    () => {
        15
    };
}
macro_rules! gif_width {
    () => {
        640
    };
}
/// JPG's quality from which its colours are whole.
macro_rules! full_from {
    () => {
        90
    };
}

/// What the encoder is told beside the choices of a [`Job`].
// The window's to show.
#[allow(dead_code)]
pub fn facts(format: Format) -> &'static str {
    match format {
        H264 => concat!("libx264, preset ", x26_preset!(), ", yuv420p, AAC"),
        H265 => concat!("libx265, preset ", x26_preset!(), ", yuv420p, 10-bit if the source is, AAC"),
        WebM => concat!("libvpx-vp9, good, cpu-used ", vp9_speed!(), ", yuv420p, alpha if the source has it, Opus"),
        ProRes => "prores_ks, yuv422p10le, yuv444p10le from 4444, at least 4444 if the source has alpha, PCM 16-bit, 24-bit if the source is",
        Gif => concat!("gif, 256 colors, sierra2_4a dither, max ", gif_fps!(), " fps and ", gif_width!(), " px wide unless set"),
        Mp3 => "libmp3lame, CBR, ABR for a file size",
        M4a => "aac, AAC-LC",
        Wav => "PCM 16-bit, 24-bit if the source is",
        Jpg => concat!("mjpeg, yuvj444p from quality ", full_from!(), ", yuvj420p below"),
        Png => "png, compression level 9, lossless",
        WebP => "libwebp, lossy, compression level 4, yuv420p",
        Cut => "stream copy, cut at keyframes",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    /// The encoder's own number, see [`Format::levels`].
    Level(u32),
    High,
    Medium,
    Small,
    /// The file's size at most.
    Bytes(u64),
    /// kbit/s: a video's with its sound, or a sound's. Not for images.
    Rate(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Same,
    /// The shorter side at most; never made bigger.
    Short(u32),
    /// Just this, stretched if need be. Video is rounded to even. A side of 0
    /// comes from the other, in proportion; both 0 is the same size.
    Exact(u32, u32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub file: PathBuf,
    pub format: Format,
    pub goal: Goal,
    pub size: Size,
    /// x, y, width and height as parts of the picture as shown, before resizing.
    pub crop: Option<[f32; 4]>,
    /// Seconds, from and to.
    pub trim: Option<(f64, f64)>,
    /// A video's frames a second. None: as it is.
    pub fps: Option<f64>,
    /// Of a video.
    pub sound: Sound,
    /// kbit/s of a video's sound. Of a goal for the whole, the picture gets the rest.
    pub audio_rate: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Sound {
    #[default]
    Keep,
    Remove,
    /// With this file's, from its start.
    From(PathBuf),
}

/// WebP's limit; the others' are above it.
const WIDEST: u32 = 16383;

impl Job {
    pub fn to_json(&self) -> Value {
        json!({
            "file": self.file.to_string_lossy(),
            "format": self.format.id(),
            "goal": match self.goal {
                Goal::High => json!("high"),
                Goal::Medium => json!("medium"),
                Goal::Small => json!("small"),
                Goal::Level(n) => json!({ "level": n }),
                Goal::Bytes(n) => json!({ "bytes": n }),
                Goal::Rate(k) => json!({ "rate": k }),
            },
            "size": match self.size {
                Size::Same => json!("same"),
                Size::Short(n) => json!({ "short": n }),
                Size::Exact(w, h) => json!({ "exact": [w, h] }),
            },
            "crop": self.crop,
            "trim": self.trim.map(|t| [t.0, t.1]),
            "fps": self.fps,
            "sound": match &self.sound {
                Sound::Keep => json!("keep"),
                Sound::Remove => json!("remove"),
                Sound::From(file) => json!({ "from": file.to_string_lossy() }),
            },
            "audio_rate": self.audio_rate,
        })
    }

    /// None if anything is missing, unknown or out of range.
    pub fn from_json(j: &Value) -> Option<Job> {
        let keys = j.as_object()?;
        if keys.len() != 9 {
            return None;
        }
        let one = |v: &Value, key: &str| v.as_object().filter(|o| o.len() == 1)?.get(key).cloned();
        let side = |v: &Value, least: u64| v.as_u64().filter(|n| (least..=WIDEST as u64).contains(n)).map(|n| n as u32);
        let numbers = |v: &Value, n: usize| -> Option<Vec<f64>> { v.as_array().filter(|a| a.len() == n)?.iter().map(Value::as_f64).collect() };
        let format = Format::from_id(keys.get("format")?.as_str()?)?;
        let goal = keys.get("goal")?;
        let goal = match goal.as_str() {
            Some("high") => Goal::High,
            Some("medium") => Goal::Medium,
            Some("small") => Goal::Small,
            Some(_) => return None,
            None => match (one(goal, "bytes"), one(goal, "rate"), one(goal, "level")) {
                (Some(n), ..) => Goal::Bytes(n.as_u64().filter(|n| *n > 0)?),
                // Those that have nothing to choose take any, and don't use it.
                (.., Some(n)) => Goal::Level(n.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| format.levels().map_or(!format.lossy(), |(all, _)| all.contains(n)))?),
                (_, Some(k), _) if format.makes() != Kind::Image => Goal::Rate(k.as_u64().filter(|k| (1..=1_000_000).contains(k))? as u32),
                _ => return None,
            },
        };
        let size = keys.get("size")?;
        let size = match size.as_str() {
            Some("same") => Size::Same,
            Some(_) => return None,
            None => match (one(size, "short"), one(size, "exact")) {
                (Some(n), _) => Size::Short(side(&n, 1)?),
                (_, Some(v)) if v.as_array()?.len() == 2 => Size::Exact(side(&v[0], 0)?, side(&v[1], 0)?),
                _ => return None,
            },
        };
        let crop = match keys.get("crop")? {
            Value::Null => None,
            v => {
                let n = numbers(v, 4)?;
                Some([n[0] as f32, n[1] as f32, n[2] as f32, n[3] as f32]).filter(inside).map(Some)?
            }
        };
        let trim = match keys.get("trim")? {
            Value::Null => None,
            v => numbers(v, 2).map(|n| (n[0], n[1])).filter(forward).map(Some)?,
        };
        let fps = match keys.get("fps")? {
            Value::Null => None,
            v => v.as_f64().filter(|f| (1. ..=240.).contains(f)).map(Some)?,
        };
        let path = |v: &Value| v.as_str().map(PathBuf::from).filter(|p| p.is_absolute());
        let sound = keys.get("sound")?;
        let sound = match sound.as_str() {
            Some("keep") => Sound::Keep,
            Some("remove") => Sound::Remove,
            Some(_) => return None,
            None => Sound::From(path(&one(sound, "from")?)?),
        };
        let audio_rate = match keys.get("audio_rate")? {
            Value::Null => None,
            v => v.as_u64().filter(|k| (32..=512).contains(k)).map(|k| Some(k as u32))?,
        };
        Some(Job { file: path(keys.get("file")?)?, format, goal, size, crop, trim, fps, sound, audio_rate })
    }
}

/// Whether a crop is a part of the picture, give or take a rounding.
fn inside(c: &[f32; 4]) -> bool {
    let [x, y, w, h] = *c;
    x >= 0. && y >= 0. && w > 0. && h > 0. && x + w <= 1.0001 && y + h <= 1.0001
}

fn forward(t: &(f64, f64)) -> bool {
    t.0 >= 0. && t.1 > t.0 && t.1.is_finite()
}

const TOO_SMALL: &str = "It can't be made that small";
const NOTHING: &str = "There's nothing in that part";
const CANCELED: &str = "Canceled";
const NO_PICTURE: &str = "There's no picture in it";
const SOUND_ALONE: &str = "The audio alone takes more than that";

/// Converts into `folder`, or beside the source, under a name of its own. Once
/// `canceled` says so, ffmpeg is ended and nothing is left; it's asked until
/// the file gets its name. `spawned` gets each ffmpeg as it starts. `progress`
/// is in percent.
pub fn convert(ffmpeg: &Path, info: &Info, job: &Job, folder: Option<&Path>, canceled: &dyn Fn() -> bool, spawned: &dyn Fn(&Child), progress: &mut dyn FnMut(u32)) -> Result<PathBuf, String> {
    // ffmpeg runs in another folder, and a full path can't look like an option.
    let file = std::path::absolute(&job.file).map_err(|e| e.to_string())?;
    if !file.is_file() {
        return Err("The file isn't there any more".into());
    }
    if job.crop.as_ref().is_some_and(|c| !inside(c)) {
        return Err("The crop is outside the picture".into());
    }
    if job.trim.as_ref().is_some_and(|t| !forward(t) || info.length > 0. && t.0 >= info.length) {
        return Err(NOTHING.into());
    }
    let kind = if job.format == Cut && info.video.is_none() && job.sound == Sound::Keep { Kind::Sound } else { job.format.makes() };
    if kind == Kind::Sound && info.audio.is_none() {
        return Err("There's no audio in it".into());
    }
    if kind != Kind::Sound && info.video.is_none() {
        return Err(NO_PICTURE.into());
    }
    if job.format == Cut && job.crop.is_some() {
        return Err("It can't be cropped without converting it".into());
    }
    if kind != Kind::Sound && info.tiles {
        return Err("This HEIC is in tiles, which ffmpeg can't join yet".into());
    }
    let job = &match job.size {
        Size::Exact(0, 0) => Job { size: Size::Same, ..job.clone() },
        _ => job.clone(),
    };
    let other = match &job.sound {
        Sound::From(other) if kind == Kind::Video && job.format != Gif => Some(other_sound(other, canceled)?),
        _ => None,
    };
    let ffmpeg = std::path::absolute(ffmpeg).map_err(|e| e.to_string())?;
    let dir = match folder {
        Some(dir) => std::path::absolute(dir).map_err(|e| e.to_string())?,
        None => file.parent().unwrap_or(&file).to_path_buf(),
    };
    let files = Files::new(&dir)?;
    let mut work = Work { ffmpeg: &ffmpeg, info, job, file: &file, other, files: &files, canceled, spawned, meter: Meter::new(progress), length: 0., tone: false };
    work.length = work.seconds()?;
    work.tone = work.tones()?;
    match kind {
        _ if job.format == Cut => work.cut()?,
        Kind::Sound => work.sound()?,
        Kind::Image => work.image()?,
        Kind::Video => work.video()?,
    }
    let ext = if job.format == Cut { file.extension().unwrap_or_default().to_string_lossy() } else { job.format.ext().into() };
    let made = publish(&files.out, &dir.join(file.file_name().unwrap_or_default()), &ext, canceled)?;
    work.meter.done();
    Ok(made)
}

/// The file whose sound a video gets.
fn other_sound(file: &Path, canceled: &dyn Fn() -> bool) -> Result<(PathBuf, Info), String> {
    let file = std::path::absolute(file).map_err(|e| e.to_string())?;
    if !file.is_file() {
        return Err("The audio file isn't there any more".into());
    }
    let info = media::probe(&file, canceled).map_err(|e| if canceled() { CANCELED.into() } else { format!("The audio file: {}", e.text) })?;
    if info.audio.is_none() {
        return Err("There's no audio in the audio file".into());
    }
    Ok((file, info))
}

/// Why nothing can be made in a folder.
pub fn no_place(e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => "The folder can't be written to".into(),
        ErrorKind::StorageFull => "The disk is full".into(),
        ErrorKind::NotFound | ErrorKind::NotADirectory => "The folder isn't there any more".into(),
        _ => format!("Could not write to the folder: {e}"),
    }
}

/// Moves the finished file, on the drive it's on already, to the first free name
/// like that of `source`, which needn't be there. Windows itself refuses a
/// name that is taken, so one that appears meanwhile is safe too.
fn publish(from: &Path, source: &Path, ext: &str, canceled: &dyn Fn() -> bool) -> Result<PathBuf, String> {
    let stem = source.file_stem().unwrap_or_default();
    let (mut n, mut tries) = (1, 0);
    loop {
        if canceled() {
            return Err(CANCELED.into());
        }
        let mut name = stem.to_os_string();
        name.push(if n == 1 { format!(".{ext}") } else { format!(" {n}.{ext}") });
        let to = source.with_file_name(name);
        if fs::symlink_metadata(&to).is_ok() {
            n += 1;
            continue;
        }
        let Err(e) = move_new(from, &to) else { return Ok(to) };
        match e.raw_os_error() {
            Some(80 | 183) => n += 1,
            // An antivirus may be looking at it.
            Some(5 | 32) if tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => return Err(format!("Could not name the new file: {e}")),
        }
    }
}

/// Never replaces anything.
fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
    if unsafe { MoveFileExW(wide_path(from).as_ptr(), wide_path(to).as_ptr(), 0) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// The files used on the way, gone when this is. It's made only once they are,
/// so it never removes one that isn't its own.
struct Files {
    /// What ffmpeg writes.
    out: PathBuf,
    /// The best so far, while looking for a better one.
    best: PathBuf,
    /// Whether that one is there.
    kept: Cell<bool>,
    /// For what the first of two passes leaves; ffmpeg runs in it.
    dir: PathBuf,
}

impl Files {
    /// In the new file's folder, so that it only has to be renamed.
    fn new(to: &Path) -> Result<Files, String> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        Files::named(to, &format!("convert-{}-{}-{now:x}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)))
    }

    fn named(to: &Path, id: &str) -> Result<Files, String> {
        let (out, best, dir) = (to.join(format!("{id}.part")), to.join(format!("{id}.best.part")), std::env::temp_dir().join(id));
        fs::create_dir(&dir).map_err(|e| format!("Could not make a temporary folder: {e}"))?;
        // Asked now, so that a folder that can't be written to says so at once.
        if let Err(e) = fs::File::create_new(&out) {
            let _ = fs::remove_dir(&dir);
            return Err(no_place(&e));
        }
        Ok(Files { out, best, kept: Cell::new(false), dir })
    }

    fn keep(&self) -> Result<(), String> {
        // Only one of its own is replaced.
        let moved = if self.kept.get() { fs::rename(&self.out, &self.best) } else { move_new(&self.out, &self.best) };
        moved.map_err(|e| e.to_string())?;
        self.kept.set(true);
        Ok(())
    }

    fn take(&self) -> Result<(), String> {
        fs::rename(&self.best, &self.out).map_err(|e| e.to_string())?;
        self.kept.set(false);
        Ok(())
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        gone(|| fs::remove_file(&self.out));
        if self.kept.get() {
            gone(|| fs::remove_file(&self.best));
        }
        gone(|| fs::remove_dir_all(&self.dir));
    }
}

/// How long a file that has to go may be held. Nobody waits for this but the
/// task that ends, and what it leaves is beside the user's own file. Tests share
/// a busy PC.
const HELD: Duration = Duration::from_secs(if cfg!(test) { 120 } else { 10 });

/// Again for a while: an antivirus may hold it for a moment, and on a busy PC so
/// may an ffmpeg that was just ended.
fn gone(remove: impl Fn() -> std::io::Result<()>) {
    let end = Instant::now() + HELD;
    while remove().is_err_and(|e| e.kind() != ErrorKind::NotFound) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Percents over all the passes. How many there will be isn't known, so each
/// takes a share of what's left.
struct Meter<'a> {
    tell: &'a mut dyn FnMut(u32),
    said: Option<u32>,
    at: f64,
}

impl<'a> Meter<'a> {
    fn new(tell: &'a mut dyn FnMut(u32)) -> Self {
        let mut m = Meter { tell, said: None, at: 0. };
        m.say(0.);
        m
    }

    fn say(&mut self, percent: f64) {
        let p = percent.clamp(0., 100.) as u32;
        if self.said.is_none_or(|s| p > s) {
            self.said = Some(p);
            (self.tell)(p);
        }
    }

    fn done(&mut self) {
        self.say(100.);
    }
}

/// What a run of ffmpeg said.
#[derive(Default)]
struct Ran {
    /// How far it got, in seconds.
    seconds: f64,
    frames: Option<u64>,
    /// Stopped, as the file got bigger than asked.
    over: bool,
}

/// How hard to press a video.
#[derive(Clone, Copy)]
enum Press {
    /// The encoder's own number.
    Level(u32),
    /// kbit/s of the picture and the sound, in two passes.
    Rate(f64, f64),
}

/// Looks for the rate that gives a size: encoders keep to one only roughly.
struct Hunt {
    aim: f64,
    /// Rates that came out too low and too high, with their sizes.
    low: Option<(f64, f64)>,
    high: Option<(f64, f64)>,
}

impl Hunt {
    /// The next rate to try, after this one gave this size.
    fn next(&mut self, rate: f64, size: f64, fits: bool) -> f64 {
        let size = size.max(1.);
        *(if fits { &mut self.low } else { &mut self.high }) = Some((rate, size));
        match (self.low, self.high) {
            (Some((r0, s0)), Some((r1, s1))) if r1 > r0 && s1 > s0 => {
                let part = ((self.aim / s0).ln() / (s1 / s0).ln()).clamp(0.1, 0.9);
                r0 * (r1 / r0).powf(part)
            }
            (_, Some(_)) if !fits => rate * (self.aim / size).min(0.95),
            _ => rate * (self.aim / size).clamp(1.02, 2.5),
        }
    }
}

/// The size to give the picture.
#[derive(Clone, Copy, PartialEq)]
enum Fit {
    Asked,
    /// So much of its own size, to get the file small.
    Part(f64),
}

struct Work<'a> {
    ffmpeg: &'a Path,
    info: &'a Info,
    job: &'a Job,
    file: &'a Path,
    /// Where a video's new sound comes from.
    other: Option<(PathBuf, Info)>,
    files: &'a Files,
    canceled: &'a dyn Fn() -> bool,
    spawned: &'a dyn Fn(&Child),
    meter: Meter<'a>,
    /// Of the result, in seconds; 0 if not known.
    length: f64,
    /// HDR has to become plain, and this ffmpeg can.
    tone: bool,
}

/// Adds arguments, of any kind of text.
macro_rules! args {
    ($to:expr, $($a:expr),+ $(,)?) => {{ $($to.push(OsString::from($a));)+ }};
}

impl Work<'_> {
    /// Runs ffmpeg once. `share` is the part of what's left on the meter that
    /// it takes; past `most` bytes it's stopped.
    fn run(&mut self, args: &[OsString], share: f64, most: Option<u64>) -> Result<Ran, String> {
        let mut run = Command::new(self.ffmpeg);
        run.args(["-nostdin", "-y", "-v", "error", "-progress", "pipe:1", "-stats_period", "0.2"]).args(args).current_dir(&self.files.dir);
        let (from, span) = (self.meter.at, (99. - self.meter.at) * share);
        let (length, meter) = (self.length, &mut self.meter);
        let mut ran = Ran::default();
        let step = |line: &str| {
            let Some((key, value)) = line.trim().split_once('=') else { return ControlFlow::Continue(()) };
            match (key, value.trim().parse::<i64>()) {
                ("out_time_us", Ok(t)) => {
                    ran.seconds = ran.seconds.max(t as f64 / 1e6);
                    if length > 0. {
                        meter.say(from + span * (ran.seconds / length).min(1.));
                    }
                }
                ("frame", Ok(n)) => ran.frames = Some(n.max(0) as u64),
                ("total_size", Ok(n)) if most.is_some_and(|m| n > m as i64) => {
                    ran.over = true;
                    return ControlFlow::Break(());
                }
                _ => {}
            }
            ControlFlow::Continue(())
        };
        match Helper::from_command(run).on_spawn(self.spawned).on_line(Stream::Stdout, step).run(self.canceled) {
            Ok(out) if !out.status.success() => {
                let errors = String::from_utf8_lossy(&out.stderr);
                // Windows' own codes for a crash.
                let crashed = out.status.code().is_some_and(|c| c as u32 >= 0xc000_0000);
                return Err(if crashed && errors.trim().is_empty() { "ffmpeg crashed".into() } else { why(&errors) });
            }
            // Too big is an answer, too: the next run may be smaller.
            Ok(_) | Err(HelperError::Stopped) => {}
            Err(e) => return Err(media::unfinished(e, "ffmpeg")),
        }
        // Stopped early, it took only so much.
        let part = if ran.over && self.length > 0. { (ran.seconds / self.length).min(1.) } else { 1. };
        self.meter.at = from + span * part;
        self.meter.say(self.meter.at);
        Ok(ran)
    }

    /// How long the result will be. Some files don't say (a browser's
    /// recordings), so they're read through.
    fn seconds(&mut self) -> Result<f64, String> {
        if self.job.format.makes() == Kind::Image {
            return Ok(0.);
        }
        let mut whole = self.info.length;
        if whole <= 0. {
            let mut a = Vec::new();
            args!(a, "-i", self.file, "-map", "0:V:0?", "-map", "0:a:0?", "-c", "copy", "-f", "null", "-");
            whole = self.run(&a, 0., None)?.seconds;
        }
        let Some((from, to)) = self.job.trim else { return Ok(whole) };
        if whole > 0. && from >= whole {
            return Err(NOTHING.into());
        }
        Ok(if whole > 0. { to.min(whole) } else { to } - from)
    }

    /// Whether to make HDR plain, for what can't hold it.
    fn tones(&mut self) -> Result<bool, String> {
        let hdr = self.info.video.as_ref().is_some_and(|v| v.hdr);
        if !hdr || matches!(self.job.format, H265 | ProRes | Cut) || self.job.format.makes() == Kind::Sound {
            return Ok(false);
        }
        let out = Helper::new(self.ffmpeg).args(["-v", "error", "-filters"]).timeout(media::PROBE_TIME).on_spawn(self.spawned).run(self.canceled).map_err(|e| media::unfinished(e, "ffmpeg"))?;
        let all = String::from_utf8_lossy(&out.stdout);
        Ok([" zscale ", " tonemap "].iter().all(|f| all.contains(f)))
    }

    /// The source, from where it's trimmed. Every frame is decoded anew, so the
    /// cut is exact.
    fn source(&self, picture: bool) -> Vec<OsString> {
        let mut a = Vec::new();
        let trim = (self.job.format.makes() != Kind::Image).then_some(self.job.trim).flatten();
        let lead = self.lead();
        let cut = |a: &mut Vec<OsString>| {
            if let Some((from, to)) = trim {
                args!(a, "-ss", format!("{:.6}", from - lead), "-t", format!("{:.6}", to - from + lead));
            }
        };
        let seeks = self.info.video.is_some();
        if seeks {
            cut(&mut a);
        }
        if let (true, Some(v)) = (picture, &self.info.video) {
            // ffmpeg's own decoders leave the transparency out.
            match v.id.as_str() {
                "vp9" if v.alpha => args!(a, "-c:v", "libvpx-vp9"),
                "vp8" if v.alpha => args!(a, "-c:v", "libvpx"),
                _ => {}
            }
        }
        for s in media::plain_name(self.file) {
            args!(a, *s);
        }
        args!(a, "-i", self.file);
        // Sound alone is read from its start: jumping into some (AAC) is a guess.
        if !seeks {
            cut(&mut a);
        }
        a
    }

    /// How much earlier than asked the source is read, to be cut off after
    /// decoding. These have no list of their key frames: ffmpeg jumps between
    /// two, and shows nothing until the next.
    fn lead(&self) -> f64 {
        match self.job.trim {
            Some((from, _)) if self.job.format != Cut && self.blind() => from.min(20.),
            _ => 0.,
        }
    }

    fn blind(&self) -> bool {
        self.info.video.is_some() && matches!(ext_of(self.file).as_str(), "ts" | "mts" | "m2ts" | "m2t" | "mpg" | "mpeg" | "vob" | "mod" | "tod" | "flv")
    }

    /// Whether the result will have any.
    fn has_sound(&self) -> bool {
        match self.job.sound {
            Sound::Keep => self.info.audio.is_some(),
            Sound::Remove => false,
            Sound::From(_) => true,
        }
    }

    /// The filters that cut the lead off; empty if there's none.
    fn cut_lead(&self, sound: bool) -> Option<String> {
        let (lead, a) = (self.lead(), if sound { "a" } else { "" });
        (lead > 0.).then(|| format!("{a}trim=start={lead:.6},{a}setpts=PTS-{lead:.6}/TB"))
    }

    /// Holes in the sound become silence, and so does a late start: some
    /// players don't mind the times, and would shift it.
    fn steady(&self) -> String {
        self.cut_lead(true).into_iter().chain(["aresample=async=1:first_pts=0".into()]).collect::<Vec<_>>().join(",")
    }

    fn size(&self) -> Result<u64, String> {
        fs::metadata(&self.files.out).map(|m| m.len()).map_err(|e| e.to_string())
    }

    // Sound

    fn sound(&mut self) -> Result<(), String> {
        let format = self.job.format;
        let Goal::Bytes(most) = self.job.goal else {
            self.sound_run(None, 1.)?;
            return Ok(());
        };
        if !format.lossy() {
            self.sound_run(None, 1.)?;
            return Ok(());
        }
        if self.length <= 0. {
            return Err(NOTHING.into());
        }
        let (least, top) = (8., 320.);
        let wanted = (most as f64 * 0.97 - 1000.) * 8. / self.length / 1000.;
        let mut rate = wanted.clamp(least, top);
        let mut hunt = Hunt { aim: most as f64 * 0.96, low: None, high: None };
        let mut kept: Option<u64> = None;
        for _ in 0..7 {
            self.sound_run(Some(rate), 0.6)?;
            let size = self.size()?;
            let fits = size <= most;
            if !fits && rate <= least {
                break;
            }
            // More bits may change nothing.
            let grew = kept.is_none_or(|k| size as f64 > k as f64 * 1.03) || hunt.high.is_some();
            if fits && kept.is_none_or(|k| size > k) {
                self.files.keep()?;
                kept = Some(size);
            }
            if fits && (size as f64 >= most as f64 * 0.93 || rate >= top || !grew) {
                break;
            }
            rate = hunt.next(rate, size as f64, fits).clamp(least, top);
        }
        kept.ok_or(TOO_SMALL)?;
        self.files.take()
    }

    fn sound_run(&mut self, rate: Option<f64>, share: f64) -> Result<Ran, String> {
        let (format, goal) = (self.job.format, self.job.goal);
        let mut a = self.source(false);
        args!(a, "-map", "0:a:0");
        // A cover has no place in a size to keep to.
        let cover = self.info.cover.filter(|_| rate.is_none() && format != Wav);
        match cover {
            Some(i) => args!(a, "-map", format!("0:{i}"), "-c:v", "copy", "-disposition:v", "attached_pic"),
            None => args!(a, "-vn"),
        }
        args!(a, "-sn", "-dn");
        if self.info.video.is_some() {
            args!(a, "-af", self.steady());
        }
        let rate = rate.or(match goal {
            Goal::Rate(k) => Some(k as f64),
            _ => None,
        });
        match (format, rate) {
            (Wav, _) => args!(a, "-c:a", if self.info.deep_audio { "pcm_s24le" } else { "pcm_s16le" }, "-rf64", "auto", "-f", "wav"),
            (Mp3, None) => args!(a, "-c:a", "libmp3lame", "-q:a", ["0", "2", "5"][step(goal)]),
            (_, None) => args!(a, "-c:a", "aac", "-b:a", ["256k", "160k", "96k"][step(goal)]),
            (_, Some(k)) => sound_rate(&mut a, format, k, matches!(goal, Goal::Bytes(_))),
        }
        match format {
            Mp3 => args!(a, "-id3v2_version", "3", "-f", "mp3"),
            M4a => args!(a, "-movflags", "+faststart", "-f", "ipod"),
            _ => {}
        }
        args!(a, &self.files.out);
        let ran = self.run(&a, share, None)?;
        // With a cover, ffmpeg doesn't say how far it is.
        if ran.seconds <= 0. && cover.is_none() {
            return Err(NOTHING.into());
        }
        Ok(ran)
    }

    // Images

    fn image(&mut self) -> Result<(), String> {
        let v = self.info.video.as_ref().expect("checked");
        let format = self.job.format;
        if format == WebP && self.job.size == Size::Same && self.job.crop.is_none() && v.width.max(v.height) > WIDEST {
            return Err(format!("WebP can be {WIDEST} pixels wide at most"));
        }
        // ffmpeg writes no EXIF. Between JPGs it can be carried over as it is.
        let exif = if format == Jpg && v.id == "mjpeg" { exif(self.file) } else { None };
        let Goal::Bytes(most) = self.job.goal else {
            let quality = level(format, self.job.goal);
            self.image_run(quality as f64, quality >= full_from!(), Fit::Asked, 1.)?;
            return self.add_exif(exif);
        };
        if !format.lossy() {
            self.image_run(100., true, Fit::Asked, 1.)?;
            return self.add_exif(exif);
        }
        // Not when it would take most of what there is.
        let exif = exif.filter(|e| (e.len() as u64) < most / 5);
        let most = most - exif.as_ref().map_or(0, |e| e.len() as u64);
        let same = self.job.size == Size::Same;
        // Rather smaller than worse than this.
        let least = if same { 20. } else { 1. };
        let mut part = 1.;
        for _ in 0..12 {
            let fit = if part < 1. { Fit::Part(part) } else { Fit::Asked };
            if self.quality(most, least, fit)? {
                self.files.take()?;
                return self.add_exif(exif);
            }
            let (w, h) = self.dims(fit);
            if !same || w.min(h) <= 16. {
                break;
            }
            part *= ((most as f64 / self.size()?.max(1) as f64).sqrt() * 0.9).clamp(0.25, 0.9);
        }
        Err(TOO_SMALL.into())
    }

    /// Finds the best quality that fits, and keeps it. If none does, the last
    /// file is the lowest's.
    fn quality(&mut self, most: u64, least: f64, fit: Fit) -> Result<bool, String> {
        let jpg = self.job.format == Jpg;
        let fits = |w: &mut Self, q: f64, full: bool| -> Result<Option<u64>, String> {
            w.image_run(q, full, fit, 0.15)?;
            let size = w.size()?;
            if size > most {
                return Ok(None);
            }
            w.files.keep()?;
            Ok(Some(size))
        };
        // It's the most, not a size to fill.
        let usual = level(self.job.format, self.job.goal) as f64;
        if fits(self, usual, true)?.is_some() {
            return Ok(true);
        }
        // JPG has full colour only where there's room for it, so that the size
        // still goes up with the quality.
        let whole = full_from!() as f64;
        let full = jpg && fits(self, whole, true)?.is_some();
        let (mut low, mut high) = if full { (whole, usual) } else { (least, if jpg { usual + 1. } else { usual }) };
        if !full && fits(self, least, false)?.is_none() {
            return Ok(false);
        }
        // WebP takes parts of a step.
        let step = if jpg { 1. } else { 0.5 };
        while high - low > step {
            let mut q = (low + high) / 2.;
            if jpg {
                q = q.floor();
            }
            match fits(self, q, full)? {
                Some(size) if size as f64 >= most as f64 * 0.96 => break,
                Some(_) => low = q,
                None => high = q,
            }
        }
        Ok(true)
    }

    fn image_run(&mut self, quality: f64, full: bool, fit: Fit, share: f64) -> Result<(), String> {
        let v = self.info.video.as_ref().expect("checked");
        let format = self.job.format;
        let mut a = self.source(true);
        let mut filters = self.filters(v, fit);
        filters.push(match format {
            Jpg if full => "format=yuvj444p".into(),
            Jpg => "format=yuvj420p".into(),
            WebP => "format=bgra".into(),
            _ => "null".into(),
        });
        args!(a, "-map", "0:V:0", "-an", "-sn", "-dn", "-vf", filters.join(","));
        let moves = format == WebP && matches!(v.id.as_str(), "gif" | "apng");
        if !moves {
            args!(a, "-frames:v", "1");
        }
        match format {
            Jpg => {
                let (luma, chroma) = tables(quality as u32);
                // At 8 the encoder takes the tables as they are.
                args!(a, "-c:v", "mjpeg", "-qmin", "1", "-q:v", "8", "-intra_matrix", luma, "-chroma_intra_matrix", chroma);
            }
            Png => args!(a, "-c:v", "png", "-compression_level", "9", "-pred", "mixed"),
            _ => args!(a, "-c:v", if moves { "libwebp_anim" } else { "libwebp" }, "-quality", quality.to_string(), "-compression_level", "4"),
        }
        match moves {
            true => args!(a, "-fps_mode", "vfr", "-loop", "0", "-f", "webp"),
            // Or "%d" in the folder's name would be a number to count.
            false => args!(a, "-f", "image2", "-update", "1"),
        }
        args!(a, &self.files.out);
        if self.run(&a, share, None)?.frames == Some(0) {
            return Err(NO_PICTURE.into());
        }
        Ok(())
    }

    fn add_exif(&self, exif: Option<Vec<u8>>) -> Result<(), String> {
        let Some(exif) = exif else { return Ok(()) };
        let mut b = fs::read(&self.files.out).map_err(|e| e.to_string())?;
        if b.starts_with(&[0xff, 0xd8]) {
            b.splice(2..2, exif);
            fs::write(&self.files.out, b).map_err(|e| if e.kind() == ErrorKind::StorageFull { "The disk is full".into() } else { e.to_string() })?;
        }
        Ok(())
    }

    // Video

    fn video(&mut self) -> Result<(), String> {
        let press = match self.job.goal {
            _ if self.job.format == Gif => return self.gif(),
            g if !self.job.format.lossy() => Press::Level(level(self.job.format, g)),
            Goal::Bytes(n) => return self.video_to(n),
            Goal::Rate(k) => {
                let (v, a) = self.shares(k as f64);
                if a >= k as f64 {
                    return Err(SOUND_ALONE.into());
                }
                Press::Rate(v, a)
            }
            g => Press::Level(level(self.job.format, g)),
        };
        if let Press::Rate(..) = press {
            self.video_run(press, 1, Fit::Asked, 0.4, None)?;
        }
        self.video_run(press, 2, Fit::Asked, 1., None)?;
        // Short ones can miss it by a lot.
        if let (Goal::Rate(k), Press::Rate(v, a)) = (self.job.goal, press) {
            let over = self.size()? as f64 * 8. / self.length.max(0.001) / 1000. / k as f64;
            if self.length > 0. && over > 1.08 {
                self.video_run(Press::Rate((v / over).max(1.), a), 2, Fit::Asked, 1., None)?;
            }
        }
        Ok(())
    }

    /// Two passes at the rate that gives the size, and again until it does.
    fn video_to(&mut self, most: u64) -> Result<(), String> {
        let v = self.info.video.as_ref().expect("checked");
        let format = self.job.format;
        if self.length <= 0. {
            return Err(NOTHING.into());
        }
        let sound = self.has_sound();
        if self.job.audio_rate.is_some_and(|k| sound && k as f64 * 125. * self.length >= most as f64) {
            return Err(SOUND_ALONE.into());
        }
        let fps = self.job.fps.unwrap_or(if v.fps > 0. { v.fps.min(240.) } else { 30. });
        // What the file has beside picture and sound: some for every frame.
        let beside = 1500. + self.length * (fps * 14. + if sound { 380. } else { 0. });
        let aim = most as f64 * 0.96;
        let mut total = ((aim - beside).max(aim * 0.3) * 8. / self.length / 1000.).max(2.);
        let (w, h) = self.dims(Fit::Asked);
        let dense = w * h * fps;
        // It's the most, not a size to fill: what the usual quality gives is
        // enough if it fits. Otherwise this ends as soon as it's past the size.
        let ran = self.video_run(Press::Level(level(format, self.job.goal)), 2, Fit::Asked, 0.4, Some(most))?;
        if !ran.over && self.size()? <= most {
            return Ok(());
        }
        let same = self.job.size == Size::Same;
        let bits = if format == H264 { 0.03 } else { 0.018 };
        let (mut shrink, mut read, mut kept, mut overs) = (1., None, None::<u64>, 0);
        let mut hunt = Hunt { aim, low: None, high: None };
        for _ in 0..8 {
            let (video, audio) = self.shares(total);
            let mut part = 1.;
            if same {
                part = f64::min(1., (video * 1000. / (dense * bits)).sqrt()) * shrink;
                // Not below what still shows something, nor for a few pixels.
                part = part.max(32. / w.min(h)).min(1.);
                part = if part > 0.93 { 1. } else { (part * 20.).ceil() / 20. };
            }
            let fit = if part < 1. { Fit::Part(part) } else { Fit::Asked };
            let press = Press::Rate(video, audio);
            if read != Some(part) {
                self.video_run(press, 1, fit, 0.3, None)?;
                read = Some(part);
            }
            self.video_run(press, 2, fit, 0.7, None)?;
            let size = self.size()?;
            let fits = size <= most;
            let grew = kept.is_none_or(|k| size as f64 > k as f64 * 1.03) || hunt.high.is_some();
            if fits && kept.is_none_or(|k| size > k) {
                self.files.keep()?;
                kept = Some(size);
            }
            if fits && (size as f64 >= most as f64 * 0.9 || !grew) {
                break;
            }
            let next = hunt.next(total, size as f64, fits).max(2.);
            if !fits && kept.is_none() {
                overs += 1;
                // The encoder is at its worst already: fewer pixels, then.
                if overs > 1 || size as f64 > most as f64 * 1.3 {
                    if total <= 2. && (!same || part * w.min(h) <= 33.) {
                        break;
                    }
                    if same {
                        shrink *= 0.7;
                        hunt.high = None;
                    }
                }
            }
            total = next;
        }
        kept.ok_or(TOO_SMALL)?;
        self.files.take()
    }

    fn video_run(&mut self, press: Press, pass: u32, fit: Fit, share: f64, most: Option<u64>) -> Result<Ran, String> {
        let v = self.info.video.as_ref().expect("checked");
        let format = self.job.format;
        let mut a = self.source(true);
        if let Some((file, _)) = &self.other {
            args!(a, "-i", file);
        }
        args!(a, "-map", "0:V:0", "-vf", self.filters(v, fit).join(","), "-sn", "-dn");
        // Frames keep their own times.
        args!(a, "-fps_mode", "vfr");
        let two = matches!(press, Press::Rate(..));
        let crf = match press {
            Press::Level(n) => n.to_string(),
            Press::Rate(..) => String::new(),
        };
        match format {
            H264 => {
                args!(a, "-c:v", "libx264", "-preset", x26_preset!());
                if !two {
                    args!(a, "-crf", crf);
                }
            }
            H265 => {
                args!(a, "-c:v", "libx265", "-preset", x26_preset!(), "-tag:v", "hvc1");
                // It takes its passes here only. The name has no folder: a ":" would end it.
                let passes = if two { format!(":pass={pass}:stats=passes") } else { String::new() };
                // On a narrow picture this part of x265 4.1 crashes about every third time.
                let (w, h) = self.dims(fit);
                let tree = if w.min(h) < 80. { ":cutree=0" } else { "" };
                args!(a, "-x265-params", format!("log-level=error{tree}{passes}"));
                if !two {
                    args!(a, "-crf", crf);
                }
            }
            WebM => {
                args!(a, "-c:v", "libvpx-vp9", "-deadline", "good", "-row-mt", "1", "-tile-columns", "2", "-cpu-used", vp9_speed!());
                if v.alpha && !self.tone {
                    args!(a, "-auto-alt-ref", "0");
                }
                if !two {
                    args!(a, "-crf", crf, "-b:v", "0");
                }
            }
            _ => {
                args!(a, "-c:v", "prores_ks", "-vendor", "apl0", "-profile:v", self.profile(v).to_string());
                if v.alpha {
                    args!(a, "-alpha_bits", "16");
                }
            }
        }
        if let Press::Rate(k, _) = press {
            args!(a, "-b:v", format!("{:.0}", k * 1000.));
            if format != H265 {
                args!(a, "-pass", pass.to_string(), "-passlogfile", "passes");
            }
        }
        if two && pass == 1 {
            args!(a, "-an", "-f", "null", "-");
        } else {
            if self.has_sound() {
                let (from, info, mut filters) = match &self.other {
                    // Silence goes on after it, until the picture ends.
                    Some((_, info)) => ("1:a:0", info, "aresample=async=1:first_pts=0,apad".to_string()),
                    None => ("0:a:0", self.info, self.steady()),
                };
                let rate = match (press, self.job.audio_rate) {
                    (Press::Rate(_, k), _) => k,
                    (_, Some(k)) => k as f64,
                    _ if format == WebM => 160.,
                    _ => 192.,
                };
                if format == WebM {
                    filters += if rate > 256. { WIDE_LAYOUTS } else { LAYOUTS };
                }
                args!(a, "-map", from, "-af", filters);
                match format {
                    ProRes => args!(a, "-c:a", if info.deep_audio { "pcm_s24le" } else { "pcm_s16le" }),
                    _ => sound_rate(&mut a, format, rate, true),
                }
                if self.other.is_some() {
                    args!(a, "-shortest");
                    // Of a part, that alone lets some more sound through.
                    if self.job.trim.is_some() && self.length > 0. {
                        args!(a, "-t", format!("{:.6}", self.length));
                    }
                }
            }
            match format {
                WebM => args!(a, "-f", "webm"),
                ProRes => args!(a, "-f", "mov"),
                _ => args!(a, "-movflags", "+faststart", "-f", "mp4"),
            }
            args!(a, &self.files.out);
        }
        let ran = self.run(&a, share, most)?;
        // VP9's first pass counts none.
        if ran.frames == Some(0) && !ran.over && !(two && pass == 1) {
            return Err(NOTHING.into());
        }
        Ok(ran)
    }

    /// The source is read twice, once for its colours: split instead, all its
    /// frames would wait in memory.
    fn gif(&mut self) -> Result<(), String> {
        let v = self.info.video.as_ref().expect("checked");
        let mut a = self.source(true);
        a.extend(self.source(true));
        let mut filters = self.filters(v, Fit::Asked);
        if self.job.fps.is_none() && (v.fps <= 0. || v.fps > gif_fps!() as f64) {
            filters.insert(self.cut_lead(false).iter().count(), concat!("fps=", gif_fps!()).into());
        }
        let f = filters.join(",");
        args!(a, "-filter_complex", format!("[0:V:0]{f},palettegen=stats_mode=full[p];[1:V:0]{f}[v];[v][p]paletteuse=dither=sierra2_4a:diff_mode=rectangle[out]"));
        args!(a, "-map", "[out]", "-an", "-f", "gif", &self.files.out);
        if self.run(&a, 1., None)?.frames == Some(0) {
            return Err(NOTHING.into());
        }
        Ok(())
    }

    // As it is

    /// Copies the streams, but for a new sound that the file's kind can't hold.
    fn cut(&mut self) -> Result<(), String> {
        let ext = ext_of(self.file);
        let Some(kind) = container(&ext) else { return Err("This kind of file can't be cut without converting it".into()) };
        let trims = self.job.trim.is_some();
        let mut a = self.source(false);
        if let Some((_, to)) = self.job.trim.filter(|_| self.blind()) {
            // Into one that knows its key frames, to jump to the one before.
            let mut whole = Vec::new();
            args!(whole, "-fflags", "+genpts", "-i", self.file, "-t", format!("{to:.6}"), "-map", "0:v", "-map", "0:a?", "-map", "0:s?", "-dn", "-c", "copy", "-f", "nut", &self.files.out);
            self.run(&whole, 0.4, None)?;
            self.files.keep()?;
            // The input is last, as there's a picture.
            *a.last_mut().expect("has an input") = (&self.files.best).into();
        }
        let mut rest = kind.output(&ext);
        rest.push((&self.files.out).into());
        if self.info.video.is_none() {
            args!(a, "-map", "0:a:0", "-sn", "-dn", "-c", "copy");
            if let Some(i) = self.info.cover.filter(|_| kind.covers) {
                args!(a, "-map", format!("0:{i}"), "-disposition:v", "attached_pic");
            }
            // A copy would still say how long it was. Made anew it loses nothing.
            if trims && kind.muxer == "flac" {
                args!(a, "-c:a", "flac");
            }
            a.extend(rest);
            return self.run(&a, 1., None).map(|_| ());
        }
        const PICTURE: [&str; 9] = ["-map", "0:v", "-map", "0:s?", "-map", "0:t?", "-dn", "-c", "copy"];
        let Some((other, sound)) = self.other.clone() else {
            a.extend(PICTURE.map(OsString::from));
            if self.has_sound() {
                args!(a, "-map", "0:a");
            }
            a.extend(rest);
            return self.copied(&a, 1.).map(|_| ());
        };
        // The picture first: where it really begins, and so how long it is, is
        // up to its key frames.
        let mut input = self.file.to_path_buf();
        let long = if trims {
            a.extend(PICTURE.map(OsString::from));
            a.extend(rest.iter().cloned());
            let seconds = self.copied(&a, 0.5)?;
            self.files.keep()?;
            input.clone_from(&self.files.best);
            media::probe(&input, self.canceled).map_err(|e| e.text)?.length.max(seconds)
        } else {
            args!(a, "-map", "0:V:0", "-c", "copy", "-f", "null", "-");
            // It says when the last frame starts.
            self.copied(&a, 0.5)? + self.info.video.as_ref().filter(|v| v.fps > 0.).map_or(0., |v| 1. / v.fps)
        };
        let mut join = |encode: &[&str]| {
            let mut a = Vec::new();
            args!(a, "-i", &input, "-t", format!("{long:.6}"), "-i", &other);
            a.extend(PICTURE.iter().chain(&["-map", "1:a:0"]).chain(encode).map(OsString::from));
            if !encode.is_empty() {
                // With silence to the end, without which an MXF would end there.
                args!(a, "-af", format!("apad=whole_dur={long:.6}{}", if kind.muxer == "webm" { LAYOUTS } else { "" }));
            }
            a.extend(rest.iter().cloned());
            self.copied(&a, 1.).map(|_| ())
        };
        if sound.audio.is_some_and(|codec| kind.holds.contains(&codec.as_str())) && join(&[]).is_ok() {
            return Ok(());
        }
        // Once canceled, this starts nothing.
        join(kind.sound)
    }

    /// Runs it, for the seconds of picture there were.
    fn copied(&mut self, args: &[OsString], share: f64) -> Result<f64, String> {
        let ran = self.run(args, share, None)?;
        if ran.frames == Some(0) { Err(NOTHING.into()) } else { Ok(ran.seconds) }
    }

    // The picture

    /// ProRes below 4444 has no transparency, which isn't to be lost.
    fn profile(&self, v: &Video) -> u32 {
        let asked = level(ProRes, self.job.goal);
        if v.alpha { asked.max(4) } else { asked }
    }

    fn shares(&self, total: f64) -> (f64, f64) {
        shares(total, self.has_sound(), self.job.audio_rate)
    }

    /// About how big the picture will be: its pixels may not be square.
    fn dims(&self, fit: Fit) -> (f64, f64) {
        let v = self.info.video.as_ref().expect("checked");
        let part = if let Fit::Part(p) = fit { p } else { 1. };
        let (w, h) = out_size(self.job.size, self.job.crop, v.width, v.height, self.job.format);
        (w as f64 * part, h as f64 * part)
    }

    /// Crop, size, colours, in that order. The sizes are worked out by ffmpeg,
    /// which knows the real ones; it has turned the picture already.
    fn filters(&self, v: &Video, fit: Fit) -> Vec<String> {
        let format = self.job.format;
        let image = format.makes() == Kind::Image;
        let even = !image && format != Gif;
        let mut f: Vec<String> = Vec::new();
        if !image {
            f.extend(self.cut_lead(false));
            if let Some(fps) = self.job.fps {
                // A GIF counts in hundredths of a second, and players want 2 of them.
                f.push(format!("fps={}", rate_text(if format == Gif { fps.min(50.) } else { fps })));
            }
        }
        if image || format == Gif && self.job.crop.is_some() {
            // Whole pixels, so that a crop can start at any of them.
            f.push(if v.hdr { "format=yuv444p10le" } else { PLAIN }.into());
        }
        if !image && (format == Gif || self.job.size != Size::Same || fit != Fit::Asked) {
            // Pixels that aren't square become so.
            f.push("scale=w='max(1,round(iw*sar))':h=ih,setsar=1".into());
        }
        let whole = |s: String| if even { format!("2*max(1,round(({s})/2))") } else { format!("max(1,round({s}))") };
        match self.job.crop {
            Some([x, y, w, h]) => {
                let side = |all: &str, part: f32| if even { format!("min(2*floor({all}/2),{})", whole(format!("{all}*{part}"))) } else { format!("min({all},{})", whole(format!("{all}*{part}"))) };
                f.push(format!("crop=w='{}':h='{}':x='min(round(iw*{x}),iw-ow)':y='min(round(ih*{y}),ih-oh)'", side("iw", w), side("ih", h)));
            }
            // An odd line less, rather than all of it scaled.
            None if even => f.push("crop=w='2*floor(iw/2)':h='2*floor(ih/2)':x=0:y=0".into()),
            None => {}
        }
        let scale = |w: String, h: String| format!("scale=w='{}':h='{}':flags=lanczos+accurate_rnd+full_chroma_int,setsar=1", whole(w), whole(h));
        let by = |part: String| scale(format!("iw*{part}"), format!("ih*{part}"));
        match (fit, self.job.size) {
            (Fit::Part(p), _) => f.push(by(p.to_string())),
            (_, Size::Exact(0, h)) => f.push(scale(format!("iw*{h}/ih"), h.to_string())),
            (_, Size::Exact(w, 0)) => f.push(scale(w.to_string(), format!("ih*{w}/iw"))),
            (_, Size::Exact(w, h)) => f.push(scale(w.to_string(), h.to_string())),
            (_, Size::Short(n)) => f.push(by(format!("min(1,{n}/min(iw,ih))"))),
            _ if format == Gif => f.push(by(concat!("min(1,", gif_width!(), "/iw)").into())),
            _ if image => f.push("setsar=1".into()),
            _ => {}
        }
        let mut rgb = v.rgb;
        if self.tone {
            // Its input can't be 4:2:0 with an odd side.
            f.push("format=yuv444p10le,zscale=pin=bt2020:min=bt2020nc:t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv444p".into());
        } else if v.alpha && matches!(format, Jpg | H264 | H265) {
            // What was hidden may be any colour, so something goes behind it.
            let back = if format == Jpg { "white" } else { "black" };
            f.push(format!("format=rgba,split[front][b];[b]drawbox=c={back}:t=fill:replace=1[back];[back][front]overlay=format=rgb"));
            rgb = true;
        }
        if image {
            if v.hdr {
                f.push("format=rgb24".into());
            }
            return f;
        }
        // Players take untagged video as BT.709; ffmpeg would make it BT.601.
        if rgb && format != Gif && !self.tone {
            f.push("scale=out_color_matrix=bt709:out_range=tv".into());
        }
        let alpha = v.alpha && !self.tone;
        f.push(format!("format={}", match format {
            H265 if v.deep || v.hdr => "yuv420p10le",
            WebM if alpha => "yuva420p",
            ProRes if alpha => "yuva444p10le",
            ProRes if self.profile(v) > 3 => "yuv444p10le",
            ProRes => "yuv422p10le",
            Gif => "bgra",
            _ => "yuv420p",
        }));
        f
    }
}

/// What Opus takes; other surround is mixed to the nearest.
const LAYOUTS: &str = ",aformat=channel_layouts=mono|stereo|5.1|7.1";
/// Above 256 kbit/s, which is its most for one channel.
const WIDE_LAYOUTS: &str = ",aformat=channel_layouts=stereo|5.1|7.1";
const PLAIN: &str = "format=rgb24|rgba|rgb48le|rgba64le|gray|gray16le|ya8";

fn step(goal: Goal) -> usize {
    match goal {
        Goal::Medium => 1,
        Goal::Small => 2,
        _ => 0,
    }
}

/// The encoder's number.
fn level(format: Format, goal: Goal) -> u32 {
    let usual = format.levels().map_or(0, |l| l.1);
    let steps = match format {
        H264 => [usual, 23, 28],
        H265 => [usual, 25, 30],
        WebM => [usual, 31, 38],
        ProRes => [usual, 2, 0],
        Jpg | WebP => [usual, 80, 60],
        _ => [usual; 3],
    };
    if let Goal::Level(n) = goal { n } else { steps[step(goal)] }
}

fn ext_of(file: &Path) -> String {
    file.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// 29.97 is short for 30000/1001.
fn rate_text(fps: f64) -> String {
    let whole = fps.ceil();
    if whole > fps && (whole * 1000. / 1001. - fps).abs() < 0.005 { format!("{}/1001", whole * 1000.) } else { fps.to_string() }
}

/// The pixels a file will have, of a picture this big as shown: what ffmpeg
/// comes to by `Work::filters`. With `Goal::Bytes`, one whose size is `Same` may
/// come out smaller. Pixels that aren't square aren't known of here.
pub fn out_size(size: Size, crop: Option<[f32; 4]>, width: u32, height: u32, format: Format) -> (u32, u32) {
    if format == Cut || format.makes() == Kind::Sound {
        return (width, height);
    }
    let even = format.makes() == Kind::Video && format != Gif;
    let whole = |n: f64| if even { 2. * (n / 2.).round().max(1.) } else { n.round().max(1.) };
    // A part goes through its text, as it does to ffmpeg.
    let cut = |all: u32, part: Option<f32>| {
        let most = if even { all / 2 * 2 } else { all } as f64;
        part.map_or(most, |p| whole(all as f64 * p.to_string().parse::<f64>().unwrap_or(1.)).min(most))
    };
    let (w, h) = (cut(width, crop.map(|c| c[2])), cut(height, crop.map(|c| c[3])));
    let by = |part: f64| (whole(w * part), whole(h * part));
    let (w, h) = match size {
        Size::Same | Size::Exact(0, 0) if format == Gif => by((gif_width!() as f64 / w).min(1.)),
        Size::Same | Size::Exact(0, 0) => (w, h),
        Size::Exact(0, y) => (whole(w * y as f64 / h), whole(y as f64)),
        Size::Exact(x, 0) => (whole(x as f64), whole(h * x as f64 / w)),
        Size::Exact(x, y) => (whole(x as f64), whole(y as f64)),
        Size::Short(n) => by((n as f64 / w.min(h)).min(1.)),
    };
    (w as u32, h as u32)
}

/// A kind of file to copy streams into.
struct Container {
    muxer: &'static str,
    /// The sounds it holds and players know, as `media::Info` names them.
    holds: &'static [&'static str],
    /// How to make one that it holds of any other.
    sound: &'static [&'static str],
    /// Whether a sound can have a cover in it.
    covers: bool,
}

impl Container {
    /// The temporary name doesn't say what it is.
    fn output(&self, ext: &str) -> Vec<OsString> {
        let mut a = Vec::new();
        args!(a, "-f", self.muxer);
        match self.muxer {
            "mp4" | "mov" | "ipod" => args!(a, "-movflags", "+faststart"),
            "mpegts" if ext != "ts" => args!(a, "-mpegts_m2ts_mode", "1"),
            "wav" => args!(a, "-rf64", "auto"),
            _ => {}
        }
        a
    }
}

fn container(ext: &str) -> Option<Container> {
    const AAC: &[&str] = &["-c:a", "aac", "-b:a", "192k"];
    let of = |muxer, holds, sound| Some(Container { muxer, holds, sound, covers: matches!(muxer, "mp3" | "flac" | "ipod") });
    match ext {
        "mp4" | "m4v" => of("mp4", &["AAC", "MP3", "AC3", "EAC3"], AAC),
        "3gp" => of("3gp", &["AAC"], AAC),
        "mov" => of("mov", &["AAC", "MP3", "AC3", "EAC3", "PCM", "ALAC"], AAC),
        "mkv" => of("matroska", &["AAC", "MP3", "MP2", "AC3", "EAC3", "DTS", "TRUEHD", "PCM", "ALAC", "FLAC", "Opus", "Vorbis"], AAC),
        "webm" => of("webm", &["Opus", "Vorbis"], &["-c:a", "libopus", "-b:a", "160k"]),
        "avi" => of("avi", &["MP3", "AC3", "PCM"], &["-c:a", "libmp3lame", "-b:a", "192k"]),
        "wmv" => of("asf", &["WMAV2", "MP3"], &["-c:a", "wmav2", "-b:a", "192k", "-ar", "48000", "-ac", "2"]),
        "flv" => of("flv", &["AAC", "MP3"], AAC),
        "mpg" | "mpeg" => of("mpeg", &["MP2", "MP3"], &["-c:a", "mp2", "-b:a", "192k", "-ar", "48000", "-ac", "2"]),
        "ts" | "mts" | "m2ts" => of("mpegts", &["AAC", "MP2", "MP3", "AC3", "EAC3"], AAC),
        "ogv" => of("ogg", &["Opus", "Vorbis", "FLAC"], &["-c:a", "libvorbis", "-b:a", "192k", "-ac", "2"]),
        // It takes no other sample rate.
        "mxf" => of("mxf", &[], &["-c:a", "pcm_s16le", "-ar", "48000"]),
        // A sound's own only.
        "mp3" | "wav" | "flac" | "opus" | "aiff" => of(["mp3", "wav", "flac", "opus", "aiff"].into_iter().find(|m| *m == ext)?, &[], &[]),
        "ogg" | "oga" => of("ogg", &[], &[]),
        "m4a" => of("ipod", &[], &[]),
        "aac" => of("adts", &[], &[]),
        "wma" => of("asf", &[], &[]),
        "aif" => of("aiff", &[], &[]),
        _ => None,
    }
}

/// A total rate as the picture's and the sound's.
fn shares(total: f64, sound: bool, asked: Option<u32>) -> (f64, f64) {
    if !sound {
        return (total.max(1.), 0.);
    }
    if let Some(a) = asked {
        return ((total - a as f64).max(1.), a as f64);
    }
    let a = if total < 160. { (total * 0.3).max(6.) } else { (total * 0.15).clamp(48., 192.) };
    ((total - a).max(1.), a)
}

/// Sound at a rate. Few bits do better on less sound: one channel, fewer samples.
fn sound_rate(a: &mut Vec<OsString>, format: Format, k: f64, exact: bool) {
    let k = match format {
        Mp3 => k.clamp(8., 320.),
        WebM => k.clamp(6., 512.),
        _ => k.clamp(6., 512.),
    };
    args!(a, "-c:a", match format {
        Mp3 => "libmp3lame",
        WebM => "libopus",
        _ => "aac",
    });
    args!(a, "-b:a", format!("{:.0}", k * 1000.));
    // For a size: a fixed rate is one of a few only.
    if format == Mp3 && exact && k < 310. {
        args!(a, "-abr", "1");
    }
    if k < 48. {
        args!(a, "-ac", "1");
    }
    // Opus sees to it itself.
    if format != WebM && k < 48. {
        args!(a, "-ar", if k < 16. { "11025" } else { "24000" });
    }
}

/// JPG's own example tables for a quality of 1 to 100, as every other program
/// has them. ffmpeg's are flat, and it has 31 steps only.
fn tables(quality: u32) -> (String, String) {
    const LUMA: [u32; 64] = [
        16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72,
        92, 95, 98, 112, 100, 103, 99,
    ];
    const CHROMA: [u32; 64] = [
        17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99,
    ];
    let q = quality.clamp(1, 100);
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    let of = |t: [u32; 64]| t.map(|n| ((n * scale + 50) / 100).clamp(1, 255).to_string()).join(",");
    (of(LUMA), of(CHROMA))
}

/// A JPG's EXIF part, with the picture upright and without the small picture
/// in it, which would still show what was cropped.
fn exif(file: &Path) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    fs::File::open(file).ok()?.take(1 << 20).read_to_end(&mut head).ok()?;
    let mut at = 2;
    if !head.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    loop {
        let mark = head.get(at..at + 4)?;
        let len = u16::from_be_bytes([mark[2], mark[3]]) as usize + 2;
        if mark[0] != 0xff || matches!(mark[1], 0xda | 0xd9) {
            return None;
        }
        let part = head.get(at..at + len)?;
        if mark[1] == 0xe1 && part.get(4..10) == Some(b"Exif\0\0") {
            let mut part = part.to_vec();
            upright(&mut part[10..])?;
            return Some(part);
        }
        at += len;
    }
}

/// None if it isn't as it should be: then it's better left out.
fn upright(t: &mut [u8]) -> Option<()> {
    let little = match t.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let two = |t: &[u8], at: usize| t.get(at..at.checked_add(2)?).map(|b| [b[0], b[1]]).map(|b| if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) } as usize);
    let four = |t: &[u8], at: usize| t.get(at..at.checked_add(4)?).map(|b| [b[0], b[1], b[2], b[3]]).map(|b| if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) } as usize);
    let first = four(t, 4)?;
    let count = two(t, first)?;
    for i in 0..count {
        let at = first + 2 + i * 12;
        if two(t, at)? == 0x112 {
            let one = if little { [1, 0] } else { [0, 1] };
            t.get_mut(at + 8..at + 10)?.copy_from_slice(&one);
        }
    }
    let next = first + 2 + count * 12;
    let second = four(t, next)?;
    if second > 0 {
        let count = two(t, second)?;
        let value = |t: &[u8], tag| (0..count).map(|i| second + 2 + i * 12).find(|at| two(t, *at) == Some(tag)).and_then(|at| four(t, at + 8));
        if let (Some(from), Some(len)) = (value(t, 0x201), value(t, 0x202)) {
            t.get_mut(from..from.checked_add(len)?)?.fill(0);
        }
        t.get_mut(next..next + 4)?.fill(0);
    }
    Some(())
}

/// Why it failed, from what ffmpeg wrote.
fn why(errors: &str) -> String {
    let has = |s: &str| errors.contains(s);
    let known = [
        ("No space left on device", "The disk is full"),
        ("Permission denied", "Windows doesn't allow it here"),
        ("moov atom not found", "The file is damaged, or not finished"),
        ("Invalid data found when processing input", "The file is damaged, or isn't what its name says"),
        ("No such file or directory", "The file isn't there any more"),
        // x264's own floor.
        ("requested bitrate is too low", TOO_SMALL),
        ("Cannot allocate memory", "There's not enough memory for it"),
    ];
    if let Some((_, text)) = known.iter().find(|(s, _)| has(s)) {
        return text.to_string();
    }
    // "[libx264 @ 000001] what's wrong"
    let bare = |l: &str| l.trim().rsplit_once("] ").map_or(l.trim(), |x| x.1).to_string();
    let dull = ["Conversion failed", "Error while", "Error opening output", "Task finished with error", "Terminating thread", "Nothing was written", "Error sending frames", "Could not open encoder", "Error reinitializing filters", "Failed to inject frame"];
    let lines: Vec<String> = errors.lines().map(bare).filter(|l| !l.is_empty()).collect();
    let line = lines.iter().rev().find(|l| !dull.iter().any(|d| l.starts_with(d))).or(lines.last());
    line.cloned().unwrap_or_else(|| "It was stopped".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::process::fake::{self, Owner, Tool};
    use std::cell::RefCell;
    use std::os::windows::process::CommandExt as _;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    fn job(file: &Path, format: Format, goal: Goal) -> Job {
        Job { file: file.into(), format, goal, size: Size::Same, crop: None, trim: None, fps: None, sound: Sound::Keep, audio_rate: None }
    }

    #[test]
    fn jobs_as_json() {
        let file = Path::new(r"C:\א ב\100% 'x' [1].mov");
        let mut all = vec![job(file, WebP, Goal::Small)];
        for goal in [Goal::High, Goal::Medium, Goal::Bytes(10_000_000_000), Goal::Rate(900), Goal::Level(51)] {
            for size in [Size::Same, Size::Short(720), Size::Exact(33, 44), Size::Exact(0, 44), Size::Exact(0, 0)] {
                all.push(Job { size, crop: Some([0.1, 0.2, 0.7, 0.8]), trim: Some((0.1, 7.25)), ..job(file, H264, goal) });
            }
        }
        all.push(Job { audio_rate: Some(512), sound: Sound::Remove, ..job(file, Cut, Goal::Level(0)) });
        for j in all {
            let text = j.to_json().to_string();
            assert_eq!(Job::from_json(&serde_json::from_str(&text).unwrap()), Some(j), "{text}");
        }
        let good = job(file, Jpg, Goal::High).to_json();
        for (key, bad) in [
            ("format", json!("bmp")),
            ("goal", json!("best")),
            ("goal", json!({ "rate": 5 })),
            ("goal", json!({ "level": 0 })),
            ("goal", json!({ "level": 101 })),
            ("audio_rate", json!(31)),
            ("goal", json!({ "bytes": 0 })),
            ("goal", json!({ "bytes": 5, "rate": 5 })),
            ("size", json!({ "short": 0 })),
            ("size", json!({ "exact": [5] })),
            ("size", json!({ "exact": [5, -1] })),
            ("size", Value::Null),
            ("crop", json!([0, 0, 1])),
            ("crop", json!([0.5, 0, 0.6, 1])),
            ("crop", json!([0, 0, 0, 1])),
            ("trim", json!([2, 1])),
            ("trim", json!([-1, 1])),
            ("file", json!("-x.jpg")),
            ("file", json!(5)),
            ("more", json!(1)),
        ] {
            let mut j = good.clone();
            j[key] = bad.clone();
            assert_eq!(Job::from_json(&j), None, "{key} {bad}");
        }
        let mut j = good;
        j.as_object_mut().unwrap().remove("trim");
        assert_eq!(Job::from_json(&j), None);
    }

    #[test]
    fn says_why() {
        assert_eq!(why("[out#0/mp4 @ 0001] Error writing trailer: No space left on device\nConversion failed!\n"), "The disk is full");
        assert_eq!(why("[libx264 @ 00] width too odd\n[vost#0:0 @ 01] Error while opening encoder\nConversion failed!\n"), "width too odd");
        assert_eq!(why("[libx264 @ 00] requested bitrate is too low. estimated minimum is 4 kbps\n"), TOO_SMALL);
        assert_eq!(why(""), "It was stopped");
    }

    #[test]
    fn hunts_a_rate() {
        // An encoder that gives a third more, and 50 on top.
        let mut h = Hunt { aim: 960., low: None, high: None };
        let (mut rate, mut n) = (960., 0);
        loop {
            let size = rate * 1.33 + 50.;
            if (900. ..=1000.).contains(&size) {
                break;
            }
            rate = h.next(rate, size, size <= 1000.);
            n += 1;
            assert!(n < 5);
        }
    }

    fn exif_part(orientation: u16) -> Vec<u8> {
        let mut t = b"II*\0\x08\0\0\0".to_vec();
        let entry = |tag: u16, kind: u16, n: u32, v: u32| [tag.to_le_bytes().to_vec(), kind.to_le_bytes().to_vec(), n.to_le_bytes().to_vec(), v.to_le_bytes().to_vec()].concat();
        // The second part, at 38, has a small picture at 74.
        t.extend(2u16.to_le_bytes());
        t.extend(entry(0x10f, 2, 4, u32::from_le_bytes(*b"Cam\0")));
        t.extend(entry(0x112, 3, 1, orientation as u32));
        t.extend(38u32.to_le_bytes());
        t.extend(2u16.to_le_bytes());
        t.extend(entry(0x201, 4, 1, 68));
        t.extend(entry(0x202, 4, 1, 6));
        t.extend(0u32.to_le_bytes());
        t.extend(b"SECRET");
        let mut all = vec![0xff, 0xe1];
        all.extend((t.len() as u16 + 8).to_be_bytes());
        all.extend(b"Exif\0\0");
        all.extend(t);
        all
    }

    #[test]
    fn exif_is_put_upright() {
        let mut p = exif_part(6);
        upright(&mut p[10..]).unwrap();
        let text = String::from_utf8_lossy(&p).into_owned();
        assert!(text.contains("Cam") && !text.contains("SECRET"));
        assert_eq!(p[10 + 8 + 2 + 12 + 8], 1);
        // Broken in any way, it must not panic.
        for n in 0..p.len() - 10 {
            let mut cut = exif_part(6)[10..].to_vec();
            cut.truncate(n);
            let _ = upright(&mut cut);
            let mut wild = exif_part(6)[10..].to_vec();
            wild[n] = 0xff;
            let _ = upright(&mut wild);
        }
    }

    // With one that's made up, to stop it just where it's wanted.

    /// No test, but that ffmpeg. All it makes is 100 bytes.
    #[test]
    fn fake_ffmpeg() {
        let Some(run) = fake::playing() else { return };
        if ["-filters", "-show_entries"].iter().any(|a| run.args.contains(a)) {
            println!(" .. zscale\n .. tonemap ");
            run.maybe_hang();
            run.end(0);
        }
        println!("frame=5\nout_time_us=500000\ntotal_size=100");
        if run.args.contains("huge.mkv") && run.args.contains("-crf") {
            println!("total_size=99999999999");
            std::thread::sleep(fake::LIMIT * 2);
        }
        let quoted = run.args.trim_end().strip_suffix('"').and_then(|a| a.rsplit('"').next());
        match quoted.or(run.args.split_whitespace().last()).unwrap() {
            // The first of two passes.
            "-" => run.write(Path::new("passes-0.log"), b"log"),
            out => run.write(Path::new(out), &[b'x'; 100]),
        }
        run.end(0);
    }

    fn fake_ffmpeg_in(name: &str) -> Tool {
        Tool::new(name, "convert::tests::fake_ffmpeg")
    }

    fn picture(hdr: bool, side: u32, length: f64) -> Info {
        let video = Video { width: side, height: side, fps: 30., codec: "H.264".into(), id: "h264".into(), hdr, deep: false, alpha: false, rgb: false };
        Info { length, video: Some(video), audio: None, deep_audio: false, cover: None, tiles: false }
    }

    /// The names of a conversion's own files say where its folder is.
    fn no_folder_of(parts: &[String]) -> bool {
        parts.iter().all(|p| !std::env::temp_dir().join(p.split(".").next().unwrap()).exists())
    }

    #[test]
    fn canceled_at_any_stage_leaves_no_program_and_no_file() {
        let (plain, hdr, endless) = (picture(false, 1000, 4.), picture(true, 1000, 4.), picture(false, 1000, 0.));
        // Made smaller for its size, and so read anew for each.
        let large = picture(false, 2000, 4.);
        let sized = Goal::Bytes(500_000);
        // Which run is stopped, and what's beside the source then.
        let stages = [
            ("only", &plain, Goal::High, 1, 1),
            ("length", &endless, Goal::High, 1, 1),
            ("filters", &hdr, Goal::High, 1, 1),
            ("after-filters", &hdr, Goal::High, 2, 1),
            // After one that got too big.
            ("first-pass", &plain, sized, 2, 1),
            ("second-pass", &plain, sized, 3, 1),
            // One that fits is kept by now.
            ("again-first-pass", &large, sized, 4, 1),
            ("again-second-pass", &large, sized, 5, 2),
        ];
        std::thread::scope(|s| {
            for (name, info, goal, nth, parts) in stages {
                s.spawn(move || {
                    let (d, tool, owner) = (Dir::new(name), fake_ffmpeg_in(name), Owner::new());
                    let stem = if goal == sized { "huge" } else { "c" };
                    let (source, taken) = (d.0.join(format!("{stem}.mkv")), d.0.join(format!("{stem}.mp4")));
                    fs::write(&source, "source").unwrap();
                    fs::write(&taken, "mine").unwrap();
                    tool.hang_at(nth);
                    let seen = RefCell::new(Vec::new());
                    let canceled = || {
                        let hangs = tool.hangs();
                        if hangs && seen.borrow().is_empty() {
                            *seen.borrow_mut() = d.leftovers();
                        }
                        hangs
                    };
                    let made = convert(&tool.exe(), info, &job(&source, H264, goal), None, &canceled, &|c| owner.take(c), &mut |_| {});
                    assert_eq!(made, Err(CANCELED.into()), "{name}");
                    assert_eq!((tool.runs().len(), seen.borrow().len()), (nth, parts), "{name}: {:?}", tool.runs());
                    assert!(owner.all_gone(), "{name}: {:?}", owner.count());
                    let mut names = d.names();
                    names.sort();
                    assert_eq!(names, [format!("{stem}.mkv"), format!("{stem}.mp4")], "{name}");
                    assert_eq!((fs::read(&source).unwrap(), fs::read(&taken).unwrap()), (b"source".to_vec(), b"mine".to_vec()));
                    assert!(no_folder_of(&seen.borrow()), "{name}");
                });
            }
        });
    }

    #[test]
    fn canceled_before_it_starts_runs_nothing() {
        let (d, tool) = (Dir::new("early"), fake_ffmpeg_in("early"));
        let source = d.0.join("c.mkv");
        fs::write(&source, "source").unwrap();
        let made = convert(&tool.exe(), &picture(true, 1000, 4.), &job(&source, H264, Goal::High), None, &|| true, &|_| panic!("started"), &mut |_| {});
        assert_eq!(made, Err(CANCELED.into()));
        assert!(tool.runs().is_empty() && d.names() == ["c.mkv"], "{:?}", d.names());
    }

    /// Too big, one run is ended with all it started, but not the whole.
    #[test]
    fn past_a_size_the_next_run_goes_on() {
        let (d, tool, owner) = (Dir::new("huge"), fake_ffmpeg_in("huge"), Owner::new());
        let source = d.0.join("huge.mkv");
        fs::write(&source, "source").unwrap();
        let made = convert(&tool.exe(), &picture(false, 64, 4.), &job(&source, H264, Goal::Bytes(400_000)), None, &|| false, &|c| owner.take(c), &mut |_| {}).unwrap();
        assert_eq!((made.file_name().unwrap().to_str(), fs::read(&made).unwrap()), (Some("huge.mp4"), vec![b'x'; 100]));
        let runs = tool.runs();
        assert!(runs[0].contains("-crf") && runs.len() > 2 && runs[1..].iter().all(|r| r.contains("-pass")), "{runs:?}");
        assert!(owner.all_gone() && d.leftovers().is_empty(), "{:?} {:?}", owner.count(), d.names());
    }

    #[test]
    fn another_folder_gets_the_file_and_loses_none() {
        let (d, to, tool) = (Dir::new("from"), Dir::new("to"), fake_ffmpeg_in("folder"));
        let source = d.0.join("c.mkv");
        fs::write(&source, "source").unwrap();
        fs::write(to.0.join("c.mp4"), "mine").unwrap();
        let (info, job) = (picture(false, 64, 4.), job(&source, H264, Goal::High));
        let ask = |folder: &Path, canceled: &dyn Fn() -> bool| convert(&tool.exe(), &info, &job, Some(folder), canceled, &|_| {}, &mut |_| {});
        assert_eq!(ask(&to.0, &|| false), Ok(to.0.join("c 2.mp4")));
        assert_eq!(fs::read(to.0.join("c.mp4")).unwrap(), b"mine");
        tool.hang_at(2);
        assert_eq!(ask(&to.0, &|| tool.hangs()), Err(CANCELED.into()));
        assert_eq!((d.names().len(), to.names().len()), (1, 2), "{:?}", to.names());
        for gone in [to.0.join("gone"), source.clone()] {
            assert_eq!(ask(&gone, &|| false), Err("The folder isn't there any more".into()));
        }
        assert_eq!(tool.runs().len(), 2);
    }

    /// Failed, it leaves nothing either.
    #[test]
    fn a_program_that_wont_start_leaves_nothing() {
        let d = Dir::new("no-ffmpeg");
        let source = d.0.join("c.mkv");
        fs::write(&source, "source").unwrap();
        let made = convert(&d.0.join("ffmpeg.exe"), &picture(false, 64, 4.), &job(&source, H264, Goal::High), None, &|| false, &|_| {}, &mut |_| {});
        assert!(made.as_ref().is_err_and(|e| e.starts_with("Could not start ffmpeg: ")), "{made:?}");
        assert_eq!(d.names(), ["c.mkv"]);
    }

    #[test]
    fn a_file_of_the_same_name_is_never_removed() {
        let d = Dir::new("taken");
        let id = d.0.file_name().unwrap().to_str().unwrap().replace("test", "own");
        let (out, best) = (d.0.join(format!("{id}.part")), d.0.join(format!("{id}.best.part")));
        fs::write(&out, "mine").unwrap();
        assert!(Files::named(&d.0, &id).is_err());
        assert!(fs::read(&out).unwrap() == b"mine" && no_folder_of(std::slice::from_ref(&id)));
        fs::remove_file(&out).unwrap();

        fs::write(&best, "mine").unwrap();
        let files = Files::named(&d.0, &id).unwrap();
        assert!(files.keep().is_err());
        drop(files);
        assert!(fs::read(&best).unwrap() == b"mine" && !out.exists());
        fs::remove_file(&best).unwrap();

        // Its own it does replace, and remove.
        let files = Files::named(&d.0, &id).unwrap();
        for text in ["one", "two"] {
            fs::write(&out, text).unwrap();
            files.keep().unwrap();
        }
        assert_eq!(fs::read(&best).unwrap(), b"two");
        files.take().unwrap();
        // Another's, once it isn't there any more.
        fs::write(&best, "mine").unwrap();
        drop(files);
        assert_eq!(fs::read(&best).unwrap(), b"mine");
        assert!(!out.exists() && no_folder_of(&[id]));
    }

    #[test]
    fn canceled_at_the_last_moment_gives_no_name() {
        let d = Dir::new("last-moment");
        let part = d.0.join("x.part");
        fs::write(&part, "whole").unwrap();
        assert_eq!(publish(&part, &d.0.join("c.mkv"), "mp4", &|| true), Err(CANCELED.into()));
        assert_eq!(d.names(), ["x.part"]);
        assert_eq!(publish(&part, &d.0.join("c.mkv"), "mp4", &|| false), Ok(d.0.join("c.mp4")));
    }

    // With the real ffmpeg: cargo test --release -- --ignored

    fn tool(name: &str) -> PathBuf {
        crate::platform::find::find_tool(name).unwrap()
    }

    /// That tool, to run without a console window.
    fn hidden(name: &str) -> Command {
        let mut c = Command::new(tool(name));
        c.creation_flags(CREATE_NO_WINDOW);
        c
    }

    fn probed(file: &Path) -> Result<Info, String> {
        media::probe(file, &|| false).map_err(|e| e.to_string())
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("convert-test-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Dir(d)
        }

        /// Makes a source, of ffmpeg's arguments.
        fn make(&self, name: &str, args: &str) -> PathBuf {
            let to = self.0.join(name);
            let out = hidden("ffmpeg.exe").args(["-nostdin", "-v", "error", "-y"]).args(args.split_whitespace()).arg(&to).output().unwrap();
            assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
            to
        }

        fn leftovers(&self) -> Vec<String> {
            self.names().into_iter().filter(|n| n.contains(".part")).collect()
        }

        fn names(&self) -> Vec<String> {
            fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn try_run(job: &Job) -> Result<PathBuf, String> {
        let info = probed(&job.file)?;
        let mut all = Vec::new();
        let made = convert(&tool("ffmpeg.exe"), &info, job, None, &|| false, &|_| {}, &mut |p| all.push(p));
        assert!(all.windows(2).all(|w| w[0] < w[1]) && all.iter().all(|p| *p <= 100), "{all:?}");
        if made.is_ok() {
            assert_eq!(all.last(), Some(&100));
        }
        made
    }

    fn run(job: Job) -> PathBuf {
        let made = try_run(&job).unwrap_or_else(|e| panic!("{job:?}: {e}"));
        assert_eq!(made.extension().unwrap(), job.format.ext());
        made
    }

    fn probe(file: &Path) -> Value {
        let out = hidden("ffprobe.exe").args(["-v", "error", "-show_streams", "-show_format", "-count_frames", "-of", "json"]).args(media::plain_name(file)).arg(file).output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn stream<'a>(j: &'a Value, kind: &str) -> &'a Value {
        j["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == kind).unwrap_or(&Value::Null)
    }

    fn wh(file: &Path) -> (u64, u64) {
        let j = probe(file);
        let v = stream(&j, "video");
        (v["width"].as_u64().unwrap(), v["height"].as_u64().unwrap())
    }

    fn secs(v: &Value) -> f64 {
        v["duration"].as_str().unwrap().parse().unwrap()
    }

    fn decode(file: &Path, before: &[&str], after: &[&str]) -> Vec<u8> {
        let out = hidden("ffmpeg.exe").args(["-nostdin", "-v", "error"]).args(before).args(media::plain_name(file)).arg("-i").arg(file).args(after).arg("-").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    }

    /// The first frame's colour (and transparency) at a part of the picture.
    fn pixel(file: &Path, x: f64, y: f64) -> [u8; 4] {
        let (w, h) = wh(file);
        let before: &[&str] = if file.extension().unwrap() == "webm" { &["-c:v", "libvpx-vp9"] } else { &[] };
        let b = decode(file, before, &["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba"]);
        assert_eq!(b.len() as u64, w * h * 4);
        let at = (((y * h as f64) as u64 * w + (x * w as f64) as u64) * 4) as usize;
        b[at..at + 4].try_into().unwrap()
    }

    fn near(a: [u8; 4], b: [u8; 3]) -> bool {
        (0..3).all(|i| a[i].abs_diff(b[i]) < 40)
    }

    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [0, 255, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const WHITE: [u8; 3] = [255, 255, 255];
    /// Red and green above, blue and white below.
    const QUARTERS: &str = "color=red:s=320x200:d=1:r=25,drawbox=x=160:y=0:w=160:h=100:c=lime:t=fill,drawbox=x=0:y=100:w=160:h=100:c=blue:t=fill,drawbox=x=160:y=100:w=160:h=100:c=white:t=fill";
    const CLIP: &str = "-f lavfi -i testsrc2=s=320x240:d=2:r=30 -f lavfi -i sine=d=2:r=48000";

    fn corners(file: &Path, want: [[u8; 3]; 4]) {
        let got = [(0.2, 0.2), (0.8, 0.2), (0.2, 0.8), (0.8, 0.8)].map(|(x, y)| pixel(file, x, y));
        assert!(got.iter().zip(want).all(|(g, w)| near(*g, w)), "{file:?} {got:?}");
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn every_format_and_level() {
        let d = Dir::new("formats");
        let clip = d.make("clip.mkv", &format!("{CLIP} -metadata title=Hello -c:v libx264 -preset ultrafast -c:a flac"));
        let photo = d.make("photo.png", "-f lavfi -i testsrc2=s=322x242,format=rgb24,crop=321:241,noise=alls=10 -frames:v 1");
        let d = &d;
        std::thread::scope(|s| {
            for f in Format::ALL.into_iter().filter(|f| *f != Cut) {
                let source = if f.makes() == Kind::Image { &photo } else { &clip };
                s.spawn(move || {
                    let sizes = [Goal::High, Goal::Medium, Goal::Small].map(|g| {
                        let made = run(job(source, f, g));
                        let j = probe(&made);
                        let (v, a) = (stream(&j, "video"), stream(&j, "audio"));
                        let codec = match f {
                            H264 => "h264",
                            H265 => "hevc",
                            WebM => "vp9",
                            ProRes => "prores",
                            Gif => "gif",
                            Jpg => "mjpeg",
                            Png => "png",
                            WebP => "webp",
                            _ => "",
                        };
                        assert_eq!(v["codec_name"].as_str().unwrap_or_default(), codec);
                        let sound = match f {
                            H264 | H265 | M4a => "aac",
                            WebM => "opus",
                            ProRes | Wav => "pcm_s16le",
                            Mp3 => "mp3",
                            _ => "",
                        };
                        assert_eq!(a["codec_name"].as_str().unwrap_or_default(), sound);
                        match f {
                            H264 | WebM => assert_eq!(v["pix_fmt"], "yuv420p"),
                            H265 => assert_eq!((&v["pix_fmt"], &v["codec_tag_string"]), (&json!("yuv420p"), &json!("hvc1"))),
                            ProRes => assert_eq!(v["pix_fmt"], "yuv422p10le"),
                            Jpg => assert_eq!(v["pix_fmt"], if g == Goal::High { "yuvj444p" } else { "yuvj420p" }),
                            _ => {}
                        }
                        if f.makes() == Kind::Image {
                            assert_eq!(wh(&made), (321, 241));
                        } else {
                            assert!((secs(&j["format"]) - 2.).abs() < 0.06, "{f:?} {}", j["format"]);
                            if f != Gif {
                                assert!(j["format"]["tags"].to_string().contains("Hello"), "{f:?}");
                            } else {
                                assert_eq!(v["nb_read_frames"], "30");
                            }
                        }
                        fs::metadata(made).unwrap().len()
                    });
                    println!("{f:?} {sizes:?}");
                    assert!(if f.lossy() || f == ProRes { sizes[0] > sizes[1] && sizes[1] > sizes[2] } else { sizes[0] == sizes[2] }, "{f:?} {sizes:?}");
                });
            }
        });
        assert!(d.leftovers().is_empty());
    }

    fn fits(source: &Path, f: Format, most: u64, least: f64) -> PathBuf {
        let made = run(job(source, f, Goal::Bytes(most)));
        let size = fs::metadata(&made).unwrap().len();
        println!("{f:?} of {}: {size} of {most}, {:.1}% {:?}", source.file_name().unwrap().to_string_lossy(), size as f64 / most as f64 * 100., (f.makes() != Kind::Sound).then(|| wh(&made)));
        assert!(size <= most && size as f64 >= most as f64 * least, "{f:?} {size} of {most}");
        made
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn videos_to_a_size() {
        let d = Dir::new("video-sizes");
        let noisy = d.make("noisy.mkv", "-f lavfi -i testsrc2=s=480x270:d=3:r=30,noise=alls=25:allf=t -f lavfi -i anoisesrc=d=3:a=0.3:r=48000 -c:v libx264 -preset ultrafast -crf 10 -c:a flac");
        let (noisy, d) = (&noisy, &d);
        std::thread::scope(|s| {
            for f in [H264, H265, WebM] {
                for most in [1_000_000, 250_000, 40_000] {
                    s.spawn(move || fits(noisy, f, most, 0.88));
                }
                s.spawn(move || assert_eq!(try_run(&job(noisy, f, Goal::Bytes(900))), Err(TOO_SMALL.into())));
            }
            // The size asked for stays, even if it can't be met then.
            s.spawn(move || {
                let made = run(Job { size: Size::Exact(320, 0), ..job(noisy, H264, Goal::Bytes(150_000)) });
                assert_eq!(wh(&made), (320, 180));
            });
            // The most, not a size to fill: a little one stays as at the usual quality.
            s.spawn(move || {
                let easy = d.make("easy.mp4", "-f lavfi -i testsrc2=s=320x240:d=3 -f lavfi -i sine=d=3");
                for f in [H264, H265, WebM] {
                    let usual = fs::metadata(run(job(&easy, f, Goal::Level(f.levels().unwrap().1)))).unwrap().len();
                    for most in [usual * 11 / 10, 170_000_000] {
                        assert!(fs::metadata(run(job(&easy, f, Goal::Bytes(most)))).unwrap().len().abs_diff(usual) < usual / 50, "{f:?}");
                    }
                }
            });
            s.spawn(move || {
                let j = probe(&run(job(noisy, H264, Goal::Rate(2500))));
                let rate: f64 = j["format"]["bit_rate"].as_str().unwrap().parse().unwrap();
                println!("rate 2500: {rate}");
                assert!((rate / 2_500_000. - 1.).abs() < 0.12);
            });
        });
        assert!(d.leftovers().is_empty());
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn sounds_to_a_size() {
        let d = Dir::new("sound-sizes");
        let noise = d.make("noise.wav", "-f lavfi -i anoisesrc=d=4:a=0.3:r=44100:c=pink -ac 2");
        let (noise, d) = (&noise, &d);
        std::thread::scope(|s| {
            for f in [Mp3, M4a] {
                for most in [120_000, 60_000, 25_000, 10_000] {
                    s.spawn(move || fits(noise, f, most, 0.88));
                }
                s.spawn(move || assert_eq!(try_run(&job(noise, f, Goal::Bytes(1000))), Err(TOO_SMALL.into())));
                s.spawn(move || {
                    let j = probe(&run(job(noise, f, Goal::Rate(128))));
                    let rate: f64 = stream(&j, "audio")["bit_rate"].as_str().unwrap().parse().unwrap();
                    assert!((rate / 128_000. - 1.).abs() < 0.1, "{f:?} {rate}");
                });
            }
        });
        assert!(d.leftovers().is_empty());
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn images_to_a_size() {
        let d = Dir::new("image-sizes");
        let noisy = d.make("noisy.png", "-f lavfi -i testsrc2=s=802x602,format=rgb24,crop=801:601,noise=alls=40 -frames:v 1");
        let (noisy, d) = (&noisy, &d);
        std::thread::scope(|s| {
            for f in [Jpg, WebP] {
                for most in [400_000, 200_000, 60_000, 8_000, 1500] {
                    s.spawn(move || fits(noisy, f, most, if most < 5000 || most == 400_000 { 0.5 } else { 0.84 }));
                }
                s.spawn(move || assert_eq!(try_run(&job(noisy, f, Goal::Bytes(30))), Err(TOO_SMALL.into())));
                s.spawn(move || assert_eq!(try_run(&Job { size: Size::Exact(800, 600), ..job(noisy, f, Goal::Bytes(3000)) }), Err(TOO_SMALL.into())));
            }
        });
        assert!(d.leftovers().is_empty());
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn crop_and_size_on_a_turned_video() {
        let d = Dir::new("turned");
        let flat = d.make("flat.mp4", &format!("-f lavfi -i {QUARTERS} -f lavfi -i sine=d=1 -c:v libx264 -pix_fmt yuv420p"));
        // Shown a quarter turned: 200x320, blue and red above, white and green below.
        let turned = d.make("turned.mp4", &format!("-display_rotation -90 -i {} -c copy", flat.display()));
        assert_eq!(probed(&turned).unwrap().video.map(|v| (v.width, v.height)), Some((200, 320)));
        let turned = &turned;
        std::thread::scope(|s| {
            for f in [H264, H265, WebM, ProRes, Gif] {
                s.spawn(move || {
                    let plain = run(job(turned, f, Goal::High));
                    assert_eq!(wh(&plain), (200, 320));
                    corners(&plain, [BLUE, RED, WHITE, GREEN]);
                    assert!(!probe(&plain).to_string().contains("rotation"));
                    // The lower right only.
                    let part = Job { crop: Some([0.5, 0.5, 0.5, 0.5]), ..job(turned, f, Goal::High) };
                    let made = run(part.clone());
                    assert_eq!(wh(&made), (100, 160));
                    corners(&made, [GREEN; 4]);
                    let made = run(Job { size: Size::Short(50), trim: Some((0.2, 0.6)), ..part.clone() });
                    assert_eq!(wh(&made), (50, 80));
                    corners(&made, [GREEN; 4]);
                    assert!((secs(&probe(&made)["format"]) - 0.4).abs() < 0.07);
                    // Never bigger.
                    assert_eq!(wh(&run(Job { size: Size::Short(1080), ..part.clone() })), (100, 160));
                    // The lower half: white, green. Stretched; and one side from the other.
                    let half = Job { crop: Some([0., 0.5, 1., 0.5]), size: Size::Exact(151, 77), ..part };
                    let made = run(half.clone());
                    assert_eq!(wh(&made), if f == Gif { (151, 77) } else { (152, 78) });
                    corners(&made, [WHITE, GREEN, WHITE, GREEN]);
                    let sizes = [(100, 0), (0, 40), (0, 0), (75, 0)].map(|(w, h)| wh(&run(Job { size: Size::Exact(w, h), ..half.clone() })));
                    assert_eq!(sizes, [(100, 80), (50, 40), (200, 160), if f == Gif { (75, 60) } else { (76, 60) }]);
                });
            }
        });
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn sizes_are_as_said() {
        let d = Dir::new("said");
        let sources = [(322, 182, "yuv420p"), (101, 75, "yuv444p"), (1500, 844, "yuv420p")].map(|(w, h, p)| (w, h, d.make(&format!("{w}.mkv"), &format!("-f lavfi -i testsrc2=s={}x{}:d=0.2:r=10,format=yuv444p,crop={w}:{h},format={p} -c:v ffv1", w + 1, h + 1))));
        std::thread::scope(|s| {
            for (w, h, source) in &sources {
                for f in [H264, ProRes, Gif, Jpg] {
                    s.spawn(move || {
                        for crop in [None, Some([0.33, 0.1, 0.333, 0.705])] {
                            for size in [Size::Same, Size::Short(45), Size::Short(720), Size::Exact(0, 77), Size::Exact(99, 0), Size::Exact(51, 33)] {
                                let made = wh(&run(Job { crop, size, ..job(source, f, Goal::High) }));
                                let said = out_size(size, crop, *w, *h, f);
                                assert_eq!(made, (said.0 as u64, said.1 as u64), "{f:?} {w}x{h} {crop:?} {size:?}");
                            }
                        }
                    });
                }
            }
        });
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn levels_rates_and_frames() {
        let d = Dir::new("levels");
        let clip = d.make("clip.mkv", &format!("{CLIP} -c:v libx264 -preset ultrafast -c:a flac"));
        for (n, name, pixels) in [(0, "Proxy", "yuv422p10le"), (1, "LT", "yuv422p10le"), (2, "Standard", "yuv422p10le"), (3, "HQ", "yuv422p10le"), (4, "4444", "yuv444p10le"), (5, "XQ", "yuv444p10le")] {
            let j = probe(&run(job(&clip, ProRes, Goal::Level(n))));
            let v = stream(&j, "video");
            assert!(v["profile"].as_str().unwrap().contains(name) && v["pix_fmt"].as_str().unwrap().starts_with(&pixels[..7]), "{n} {} {}", v["profile"], v["pix_fmt"]);
        }
        for f in [H264, WebM, ProRes, Gif] {
            let j = probe(&run(Job { fps: Some(23.976), ..job(&clip, f, Goal::High) }));
            let frames: f64 = stream(&j, "video")["nb_read_frames"].as_str().unwrap().parse().unwrap();
            assert!((frames - 48.).abs() <= 1. && (secs(&j["format"]) - 2.).abs() < 0.07, "{f:?} {frames} {}", j["format"]);
            if matches!(f, H264 | ProRes) {
                assert_eq!(stream(&j, "video")["avg_frame_rate"], "24000/1001");
            }
        }
        // One channel at more than Opus gives one; and the whole keeps to its rate.
        for (f, goal, rate) in [(WebM, Goal::High, 512), (H264, Goal::High, 96), (H264, Goal::Rate(800), 64)] {
            let made = run(Job { audio_rate: Some(rate), ..job(&clip, f, goal) });
            assert!((secs(&probe(&made)["format"]) - 2.).abs() < 0.07);
        }
        assert_eq!(try_run(&Job { audio_rate: Some(96), ..job(&clip, H264, Goal::Rate(90)) }), Err(SOUND_ALONE.into()));
        assert_eq!(try_run(&Job { audio_rate: Some(96), ..job(&clip, H264, Goal::Bytes(20_000)) }), Err(SOUND_ALONE.into()));
    }

    /// How long the picture and the sound are, by their packets.
    fn long(file: &Path) -> [f64; 2] {
        ["v:0", "a:0"].map(|which| {
            let out = hidden("ffprobe.exe").args(["-v", "error", "-select_streams", which, "-show_entries", "packet=pts_time,duration_time", "-of", "csv=p=0"]).arg(file).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let all: Vec<(f64, f64)> = text.lines().filter_map(|l| l.split_once(',')).filter_map(|(a, b)| Some((a.parse().ok()?, b.trim_matches([',', ' ', '\r']).parse().unwrap_or(0.)))).collect();
            // An MP4 has some before 0 that aren't shown.
            let from = all.iter().map(|p| p.0).fold(f64::MAX, f64::min).max(0.);
            all.iter().map(|p| p.0 + p.1).fold(from, f64::max) - from
        })
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn cut_copies_and_only_a_new_sound_is_made() {
        let d = Dir::new("cut");
        let make = |name: &str, args: &str| d.make(name, &format!("-f lavfi -i testsrc2=s=160x120:d=6:r=30 -f lavfi -i sine=d=6 -g 60 {args}"));
        let clips = [
            (make("a.mp4", "-c:v libx264 -c:a aac"), "h264", "aac"),
            (make("a.mov", "-c:v libx264 -c:a pcm_s16le"), "h264", "pcm_s16le"),
            (make("a.mkv", "-c:v libx265 -x265-params log-level=error -c:a flac"), "hevc", "flac"),
            (make("a.webm", "-c:v libvpx -c:a libvorbis"), "vp8", "vorbis"),
            (make("a.ts", "-c:v libx264 -c:a aac"), "h264", "aac"),
            (make("a.mpg", "-c:v mpeg2video -c:a mp2"), "mpeg2video", "mp2"),
            (make("a.avi", "-c:v mpeg4 -c:a libmp3lame"), "mpeg4", "mp3"),
            (make("a.wmv", "-c:v wmv2 -c:a wmav2"), "wmv2", "wmav2"),
            (make("a.MXF", "-c:v mpeg2video -c:a pcm_s16le -ar 48000"), "mpeg2video", "pcm_s16le"),
        ];
        let (longer, shorter) = (d.make("n.m4a", "-f lavfi -i sine=f=900:d=20"), d.make("n.opus", "-f lavfi -i sine=f=900:d=1"));
        let (longer, shorter, none) = (&longer, &shorter, make("silent.mp4", "-an"));
        std::thread::scope(|s| {
            for (clip, picture, sound) in &clips {
                s.spawn(move || {
                    let ext = clip.extension().unwrap();
                    let whole = job(clip, Cut, Goal::Level(0));
                    let go = |job: Job| {
                        let made = try_run(&job).unwrap_or_else(|e| panic!("{job:?}: {e}"));
                        let j = probe(&made);
                        assert!(made.extension() == Some(ext) && stream(&j, "video")["codec_name"] == *picture, "{job:?} {j}");
                        let codec = stream(&j, "audio")["codec_name"].as_str().unwrap_or_default().to_string();
                        let long = long(&made);
                        println!("{ext:?} {:?} {:?}: {codec} {long:?}", job.trim, job.sound);
                        (codec, long)
                    };
                    let (codec, [v, _]) = go(whole.clone());
                    assert!(codec == *sound && (v - 6.).abs() < 0.15, "{ext:?} {v}");
                    // From the key frame at 2 s or so, never later than asked.
                    let trim = Some((2.9, 4.9));
                    let (codec, [v, _]) = go(Job { trim, ..whole.clone() });
                    assert!(codec == *sound && (1.95..3.2).contains(&v), "{ext:?} {v}");
                    assert_eq!(go(Job { sound: Sound::Remove, ..whole.clone() }).0, "");
                    for (trim, least, most) in [(None, 5.85, 6.15), (trim, 1.95, 3.2)] {
                        let (_, [v, a]) = go(Job { trim, sound: Sound::From(longer.clone()), ..whole.clone() });
                        assert!((least..most).contains(&v) && (v - a).abs() < 0.2, "{ext:?} {v} {a}");
                        let (_, [v, a]) = go(Job { trim, sound: Sound::From(shorter.clone()), ..whole.clone() });
                        assert!((least..most).contains(&v) && a > 0.9 && a < v + 0.2, "{ext:?} {v} {a}");
                    }
                });
            }
        });
        let of = |sound: &Path, trim| Job { trim, sound: Sound::From(sound.into()), ..job(&clips[0].0, Cut, Goal::Level(0)) };
        assert_eq!(try_run(&of(&none, None)), Err("There's no audio in the audio file".into()));
        assert_eq!(try_run(&of(&d.0.join("gone.mp3"), None)), Err("The audio file isn't there any more".into()));
        assert!(try_run(&Job { crop: Some([0., 0., 0.5, 0.5]), ..of(longer, None) }).is_err());
        for (name, codec) in [("s.mp3", "mp3"), ("s.wav", "pcm_s16le"), ("s.flac", "flac"), ("s.ogg", "vorbis"), ("s.opus", "opus"), ("s.m4a", "aac"), ("s.aac", "aac"), ("s.wma", "wmav2"), ("s.aiff", "pcm_s16be")] {
            let source = d.make(name, &format!("-f lavfi -i sine=d=6{}", if name == "s.ogg" { " -c:a libvorbis" } else { "" }));
            let j = probe(&try_run(&Job { trim: Some((2.9, 4.9)), ..job(&source, Cut, Goal::Level(0)) }).unwrap());
            assert!(stream(&j, "audio")["codec_name"] == codec && (secs(&j["format"]) - 2.).abs() < 0.15, "{name} {}", j["format"]);
        }
        assert!(d.leftovers().is_empty());
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn another_sound_keeps_the_pictures_length() {
        let d = Dir::new("replaced");
        let clip = d.make("a.mkv", "-f lavfi -i testsrc2=s=160x120:d=3:r=30 -c:v libx264");
        let (longer, shorter) = (d.make("long.wav", "-f lavfi -i sine=d=20"), d.make("short.mp3", "-f lavfi -i sine=d=0.5"));
        let clip = &clip;
        std::thread::scope(|s| {
            for f in [H264, H265, WebM, ProRes] {
                for (sound, goal) in [(&longer, Goal::High), (&shorter, Goal::High), (&longer, Goal::Rate(300))] {
                    s.spawn(move || {
                        for (trim, want) in [(None, 3.), (Some((1., 2.5)), 1.5)] {
                            let made = run(Job { trim, sound: Sound::From(sound.clone()), ..job(clip, f, goal) });
                            let [v, a] = long(&made);
                            assert!((v - want).abs() < 0.05 && (a - want).abs() < 0.1 && onset(&made) < 0.05, "{f:?} {sound:?} {trim:?} {v} {a}");
                        }
                    });
                }
                s.spawn(move || assert!(probed(&run(Job { sound: Sound::Remove, ..job(clip, f, Goal::High) })).unwrap().audio.is_none()));
            }
        });
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn odd_sizes_and_no_sound() {
        let d = Dir::new("odd");
        let odd = d.make("odd.mkv", "-f lavfi -i testsrc2=s=102x76:d=1:r=10,format=yuv444p,crop=101:75 -c:v ffv1");
        // 4:3 pixels: 160x90 is shown as 213x90.
        let wide = d.make("wide.mp4", "-f lavfi -i testsrc2=s=160x90:d=1:r=10,setsar=4/3 -c:v libx264 -pix_fmt yuv420p");
        let (odd, wide) = (&odd, &wide);
        std::thread::scope(|s| {
            for f in [H264, H265, WebM, ProRes, Gif] {
                s.spawn(move || {
                    assert_eq!(wh(&run(job(odd, f, Goal::Medium))), if f == Gif { (101, 75) } else { (100, 74) });
                    let made = run(Job { crop: Some([0.33, 0.33, 0.333, 0.333]), ..job(odd, f, Goal::Medium) });
                    assert_eq!(wh(&made), if f == Gif { (34, 25) } else { (34, 24) });
                    assert_eq!(wh(&run(Job { size: Size::Short(45), ..job(wide, f, Goal::Medium) })), if f == Gif { (107, 45) } else { (106, 46) });
                });
            }
            s.spawn(move || {
                let j = probe(&run(job(wide, H264, Goal::Medium)));
                assert_eq!((&stream(&j, "video")["width"], &stream(&j, "video")["sample_aspect_ratio"]), (&json!(160), &json!("4:3")));
            });
        });
        assert_eq!(try_run(&job(odd, Mp3, Goal::High)), Err("There's no audio in it".into()));
        assert!(d.leftovers().is_empty());
    }

    /// Where the sound starts, in seconds.
    fn onset(file: &Path) -> f64 {
        let b = decode(file, &[], &["-vn", "-ac", "1", "-ar", "8000", "-f", "s16le"]);
        b.chunks_exact(2).position(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 3000).expect("sound") as f64 / 8000.
    }

    /// When the picture turns white, in seconds.
    fn turns(file: &Path) -> f64 {
        let out = hidden("ffprobe.exe").args(["-v", "error", "-select_streams", "v", "-show_entries", "frame=pts_time", "-of", "csv=p=0"]).arg(file).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let times: Vec<f64> = text.lines().filter_map(|l| l.trim_matches([',', ' ', '\r']).parse().ok()).collect();
        let b = decode(file, &[], &["-an", "-vf", "scale=1:1,format=gray", "-fps_mode", "passthrough", "-f", "rawvideo"]);
        assert_eq!(b.len(), times.len());
        times[b.iter().position(|p| *p > 128).expect("white")]
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn trims_to_the_frame() {
        let d = Dir::new("trim");
        // White and a tone from 1.5 s on; far between key frames.
        let flash = "-f lavfi -i color=black:s=160x120:d=3:r=30,drawbox=c=white:t=fill:enable='gte(t,1.499)' -f lavfi -i aevalsrc='if(gte(t,1.5),0.5*sin(2764*t),0)':d=3:s=48000";
        let clips = [
            d.make("a.mp4", &format!("{flash} -c:v libx264 -g 300 -pix_fmt yuv420p -c:a aac")),
            d.make("b.ts", &format!("{flash} -c:v libx264 -g 300 -pix_fmt yuv420p -c:a aac")),
            d.make("c.webm", &format!("{flash} -c:v libvpx -g 300 -c:a libopus")),
        ];
        let sounds = [
            d.make("s.wav", "-f lavfi -i aevalsrc='if(gte(t,1.5),0.5*sin(2764*t),0)':d=3:s=48000"),
            d.make("s.aac", "-f lavfi -i aevalsrc='if(gte(t,1.5),0.5*sin(2764*t),0)':d=3:s=48000"),
            d.make("s.mp3", "-f lavfi -i aevalsrc='if(gte(t,1.5),0.5*sin(2764*t),0)':d=3:s=48000 -q:a 4"),
        ];
        std::thread::scope(|s| {
            for clip in &clips {
                s.spawn(move || {
                    for f in [H264, H265, WebM, ProRes] {
                        let made = run(Job { trim: Some((0.7, 2.2)), ..job(clip, f, Goal::High) });
                        let (picture, sound, j) = (turns(&made), onset(&made), probe(&made));
                        println!("{f:?} of {:?}: white at {picture:.3}, sound at {sound:.3}, {} s", clip.extension().unwrap(), j["format"]["duration"]);
                        // The .ts begins with its sound, and the picture 21 ms on.
                        let late = if clip.extension().unwrap() == "ts" { 0.0213 } else { 0. };
                        assert!((picture - 0.8 - late).abs() < 0.034 && (sound - 0.8 - late).abs() < 0.02, "{f:?} {clip:?} {picture} {sound}");
                        assert!((secs(&j["format"]) - 1.5).abs() < 0.05);
                        if matches!(f, H265 | ProRes) {
                            continue;
                        }
                        // Whole, the sound is as long as it was.
                        let made = run(job(clip, f, Goal::Small));
                        assert!((turns(&made) - 1.5 - late).abs() < 0.034 && (onset(&made) - 1.5 - late).abs() < 0.02 && (secs(&probe(&made)["format"]) - 3.).abs() < 0.06, "{f:?} {clip:?} {} {}", turns(&made), onset(&made));
                    }
                });
            }
            for source in clips.iter().chain(&sounds) {
                s.spawn(move || {
                    for f in [Mp3, M4a, Wav] {
                        let made = run(Job { trim: Some((0.7, 2.2)), ..job(source, f, Goal::High) });
                        let sound = onset(&made);
                        assert!((sound - 0.8).abs() < 0.03, "{f:?} {source:?} {sound}");
                        assert!((secs(&probe(&made)["format"]) - 1.5).abs() < 0.06, "{f:?} {source:?}");
                    }
                });
            }
        });
        // From a .ts, cut after decoding: in two passes, and as a GIF.
        for (f, goal) in [(H264, Goal::Rate(300)), (H265, Goal::Bytes(40_000)), (Gif, Goal::High)] {
            let made = run(Job { trim: Some((0.7, 2.2)), ..job(&clips[1], f, goal) });
            let (picture, long) = (turns(&made), secs(&probe(&made)["format"]));
            assert!((picture - 0.82).abs() < 0.07 && (long - 1.5).abs() < 0.08, "{f:?} {picture} {long}");
        }
        assert_eq!(try_run(&Job { trim: Some((8., 9.)), ..job(&clips[0], H264, Goal::High) }), Err(NOTHING.into()));
        assert!(d.leftovers().is_empty());
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn uneven_frames_and_late_sound() {
        let d = Dir::new("uneven");
        // Frames at 0, 1, 4, 9… thirtieths, and sound from 0.5 s.
        let src = d.make("v.mkv", "-f lavfi -i testsrc2=s=160x120:d=0.4:r=30,setpts=N*N/30/TB -itsoffset 0.5 -f lavfi -i sine=d=2 -fps_mode passthrough -c:v libx264 -c:a flac");
        let times = |f: &Path| {
            let out = hidden("ffprobe.exe").args(["-v", "error", "-select_streams", "v", "-show_entries", "frame=pts_time", "-of", "csv=p=0"]).arg(f).output().unwrap();
            String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim_matches([',', ' ', '\r']).parse::<f64>().ok()).collect::<Vec<_>>()
        };
        let was = times(&src);
        assert_eq!(was.len(), 12);
        for (f, goal) in [(H264, Goal::High), (H264, Goal::Rate(400)), (H265, Goal::High), (H265, Goal::Rate(400)), (WebM, Goal::High), (ProRes, Goal::High)] {
            let made = run(job(&src, f, goal));
            let is = times(&made);
            assert!(is.len() == 12 && was.iter().zip(&is).all(|(a, b)| (a - b).abs() < 0.003), "{f:?} {was:?} {is:?}");
            assert!((onset(&made) - 0.5).abs() < 0.03, "{f:?} {}", onset(&made));
        }
        // No length in the file, as from a browser.
        let live = d.make("live.webm", &format!("{CLIP} -c:v libvpx -b:v 2M -c:a libopus -live 1"));
        assert_eq!(probed(&live).unwrap().length, 0.);
        fits(&live, H264, 60_000, 0.85);
        fits(&live, Mp3, 20_000, 0.85);
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn sound_alone_covers_and_depth() {
        let d = Dir::new("sound");
        let art = d.make("art.jpg", &format!("-f lavfi -i {QUARTERS} -frames:v 1"));
        let song = d.make("song.mp3", &format!("-f lavfi -i sine=d=2 -i {} -map 0 -map 1 -c:v copy -disposition:v attached_pic -metadata artist=Someone", art.display()));
        assert!(probed(&song).unwrap().video.is_none());
        assert_eq!(try_run(&job(&song, H264, Goal::High)), Err("There's no picture in it".into()));
        for (f, goal) in [(M4a, Goal::High), (Mp3, Goal::Medium), (Wav, Goal::High), (M4a, Goal::Bytes(20_000)), (Mp3, Goal::Rate(96))] {
            let j = probe(&run(job(&song, f, goal)));
            assert_eq!(stream(&j, "video")["disposition"]["attached_pic"] == 1, f != Wav && !matches!(goal, Goal::Bytes(_)), "{f:?} {goal:?}");
            assert!(j["format"]["tags"].to_string().contains("Someone"));
            assert!((secs(stream(&j, "audio")) - 2.).abs() < 0.08);
        }
        let deep = d.make("deep.flac", "-f lavfi -i sine=d=1:r=96000 -c:a flac -sample_fmt s32 -ac 6");
        let j = probe(&run(job(&deep, Wav, Goal::High)));
        assert_eq!(stream(&j, "audio")["codec_name"], "pcm_s24le");
        for f in [Mp3, M4a] {
            run(job(&deep, f, Goal::High));
        }
        let around = d.make("around.mkv", "-f lavfi -i testsrc2=s=64x64:d=1 -f lavfi -i sine=d=1:r=48000,aformat=channel_layouts=5.1(side) -c:v libx264 -c:a ac3");
        for f in [WebM, H264, Mp3] {
            run(job(&around, f, Goal::High));
            run(job(&around, f, Goal::Bytes(30_000)));
        }
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn hdr_stays_or_is_made_plain() {
        let d = Dir::new("hdr");
        let tags = "-color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc";
        let hdr = d.make("hdr.mp4", &format!("-f lavfi -i {QUARTERS},scale=out_color_matrix=bt2020,format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc -c:v libx265 -x265-params log-level=error:hdr10=1:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400 {tags}"));
        let v = probed(&hdr).unwrap().video.unwrap();
        assert!(v.hdr && v.deep);
        for f in [H265, H264, WebM, Gif, Jpg, ProRes] {
            let made = run(Job { size: Size::Short(101), ..job(&hdr, f, Goal::High) });
            let j = probe(&made);
            let v = stream(&j, "video");
            println!("{f:?} {} {} {}", v["pix_fmt"], v["color_transfer"], v["side_data_list"]);
            match f {
                H265 => {
                    assert_eq!((&v["pix_fmt"], &v["color_transfer"], &v["color_primaries"], &v["color_space"]), (&json!("yuv420p10le"), &json!("smpte2084"), &json!("bt2020"), &json!("bt2020nc")));
                    assert!(made.exists() && String::from_utf8_lossy(&decode_info(&made)).contains("Mastering"));
                }
                ProRes => assert_eq!(v["color_transfer"], "smpte2084"),
                H264 | WebM => assert_eq!((&v["pix_fmt"], &v["color_transfer"]), (&json!("yuv420p"), &json!("bt709"))),
                _ => assert_ne!(v["color_transfer"], "smpte2084"),
            }
        }
        // 10 bits without HDR stay so.
        let deep = d.make("deep.mkv", "-f lavfi -i testsrc2=s=160x120:d=0.5 -c:v libx264 -pix_fmt yuv420p10le");
        assert_eq!(stream(&probe(&run(job(&deep, H265, Goal::Medium))), "video")["pix_fmt"], "yuv420p10le");
        assert_eq!(stream(&probe(&run(job(&deep, H264, Goal::Medium))), "video")["pix_fmt"], "yuv420p");
    }

    fn decode_info(file: &Path) -> Vec<u8> {
        hidden("ffprobe.exe").args(["-v", "error", "-show_frames", "-read_intervals", "%+#1"]).arg(file).output().unwrap().stdout
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn transparency() {
        let d = Dir::new("alpha");
        // Left half clear, over a hidden red; right half blue.
        let look = "color=red:s=160x120:d=1:r=10,format=rgba,colorchannelmixer=aa=0,drawbox=x=80:y=0:w=80:h=120:c=blue@1:t=fill:replace=1";
        let mov = d.make("a.mov", &format!("-f lavfi -i {look} -c:v prores_ks -profile:v 4444 -pix_fmt yuva444p10le"));
        let png = d.make("a.png", &format!("-f lavfi -i {look} -frames:v 1"));
        let webm = run(job(&mov, WebM, Goal::High));
        assert!(probed(&webm).unwrap().video.unwrap().alpha);
        for source in [&mov, &webm] {
            for (f, goal) in [(WebM, Goal::High), (WebM, Goal::Bytes(20_000)), (ProRes, Goal::High), (Gif, Goal::High), (H264, Goal::High), (H265, Goal::Small)] {
                let made = run(job(source, f, goal));
                let (left, right) = (pixel(&made, 0.25, 0.5), pixel(&made, 0.75, 0.5));
                assert!(near(right, BLUE) && right[3] > 240, "{f:?} {right:?}");
                match f {
                    H264 | H265 => assert!(near(left, [0; 3]), "{f:?} {left:?}"),
                    _ => assert!(left[3] < 15, "{f:?} {source:?} {left:?}"),
                }
            }
        }
        for f in [Jpg, Png, WebP] {
            let made = run(job(&png, f, Goal::High));
            let (left, right) = (pixel(&made, 0.25, 0.5), pixel(&made, 0.75, 0.5));
            assert!(near(right, BLUE), "{f:?} {right:?}");
            assert!(if f == Jpg { near(left, WHITE) } else { left[3] < 15 }, "{f:?} {left:?}");
        }
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn photos_come_out_upright() {
        let d = Dir::new("photo");
        let flat = d.make("flat.jpg", &format!("-f lavfi -i {QUARTERS},format=yuvj444p -frames:v 1 -q:v 2"));
        let bytes = fs::read(&flat).unwrap();
        // How each of EXIF's ways to turn it should look.
        for (way, want) in [(1, [RED, GREEN, BLUE, WHITE]), (3, [WHITE, BLUE, GREEN, RED]), (5, [RED, BLUE, GREEN, WHITE]), (6, [BLUE, RED, WHITE, GREEN]), (8, [GREEN, WHITE, RED, BLUE])] {
            let photo = d.0.join(format!("way {way}.jpg"));
            fs::write(&photo, [&bytes[..2], &exif_part(way), &bytes[2..]].concat()).unwrap();
            let size = if way < 5 { (320, 200) } else { (200, 320) };
            assert_eq!(probed(&photo).unwrap().video.map(|v| (v.width as u64, v.height as u64)), Some(size));
            for (f, goal) in [(Jpg, Goal::High), (Jpg, Goal::Bytes(6000)), (Png, Goal::High), (WebP, Goal::Medium)] {
                let made = run(job(&photo, f, goal));
                assert_eq!(wh(&made), size);
                corners(&made, want);
                let raw = fs::read(&made).unwrap();
                assert!(!raw.windows(6).any(|w| w == b"SECRET"));
                assert_eq!(raw.windows(3).any(|w| w == b"Cam"), f == Jpg);
                if let Goal::Bytes(n) = goal {
                    assert!(raw.len() as u64 <= n);
                }
            }
            // The upper left, from an odd pixel, bigger.
            let made = run(Job { crop: Some([0.01, 0.01, 0.4, 0.4]), size: Size::Exact(333, 0), ..job(&photo, Jpg, Goal::High) });
            assert_eq!(wh(&made).0, 333);
            corners(&made, [want[0]; 4]);
        }
        let made = run(Job { crop: Some([0.5, 0., 0.5, 0.25]), ..job(&flat, Png, Goal::High) });
        assert_eq!(wh(&made), (160, 50));
        corners(&made, [GREEN; 4]);
        assert_eq!([(80, 0), (0, 33), (0, 0)].map(|(w, h)| wh(&run(Job { size: Size::Exact(w, h), ..job(&flat, WebP, Goal::High) }))), [(80, 50), (53, 33), (320, 200)]);
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn moving_gif_to_webp() {
        let d = Dir::new("gif");
        let gif = d.make("a.gif", "-f lavfi -i testsrc2=s=120x90:d=1:r=10");
        let count = |f: &Path| fs::read(f).unwrap().windows(4).filter(|w| w == b"ANMF").count();
        assert_eq!(count(&run(job(&gif, WebP, Goal::Medium))), 10);
        assert_eq!(count(&fits(&gif, WebP, 25_000, 0.8)), 10);
        assert_eq!(wh(&run(job(&gif, Jpg, Goal::Medium))), (120, 90));
        assert_eq!(probe(&run(job(&gif, Gif, Goal::Medium)))["streams"][0]["nb_read_frames"], "10");
        run(job(&gif, H264, Goal::Medium));
        let big = d.make("big.mkv", "-f lavfi -i testsrc2=s=1280x720:d=0.5:r=60 -c:v libx264 -preset ultrafast");
        assert_eq!(wh(&run(job(&big, Gif, Goal::High))), (640, 360));
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn names_are_safe_and_nothing_is_overwritten() {
        let d = Dir::new("names");
        let odd = Dir(d.0.join("%03d שלום, 'x' [1]"));
        fs::create_dir_all(&odd.0).unwrap();
        let png = d.make("p.png", "-f lavfi -i testsrc2=s=64x64 -frames:v 1");
        let clip = d.make("c.mp4", "-f lavfi -i testsrc2=s=64x64:d=0.3 -f lavfi -i sine=d=0.3");
        for stem in ["-i", "100%", "a%d", "%03d", "it's [a], b;c=d", "שלום עולם", "a b  c", "#x & y^"] {
            let (p, c) = (odd.0.join(format!("{stem}.png")), odd.0.join(format!("{stem}.mp4")));
            fs::copy(&png, &p).unwrap();
            fs::copy(&clip, &c).unwrap();
            for f in [Jpg, WebP] {
                assert_eq!(run(job(&p, f, Goal::Medium)), odd.0.join(format!("{stem}.{}", f.ext())));
            }
            for (f, goal) in [(WebM, Goal::Rate(100)), (H265, Goal::Bytes(20_000)), (Gif, Goal::High), (Mp3, Goal::High)] {
                run(job(&c, f, goal));
            }
            assert_eq!(fs::read(&c).unwrap(), fs::read(&clip).unwrap());
        }
        assert!(odd.leftovers().is_empty());

        // The source itself, then one that's there.
        let before = fs::read(&clip).unwrap();
        fs::write(d.0.join("c 3.mp4"), "mine").unwrap();
        assert_eq!(run(job(&clip, H264, Goal::Small)), d.0.join("c 2.mp4"));
        assert_eq!(run(job(&clip, H264, Goal::Small)), d.0.join("c 4.mp4"));
        assert_eq!(fs::read(&clip).unwrap(), before);
        assert_eq!(fs::read(d.0.join("c 3.mp4")).unwrap(), b"mine");
        // Many at once each get their own.
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| run(job(&clip, Wav, Goal::High)));
            }
        });
        assert_eq!(d.names().iter().filter(|n| n.ends_with(".wav")).count(), 8);

        let info = probed(&clip).unwrap();
        let gone = convert(&tool("ffmpeg.exe"), &info, &job(&d.0.join("gone.mp4"), Mp3, Goal::High), None, &|| false, &|_| {}, &mut |_| {});
        assert_eq!(gone, Err("The file isn't there any more".into()));
        let junk = d.0.join("junk.mp4");
        fs::write(&junk, vec![7; 5000]).unwrap();
        let bad = convert(&tool("ffmpeg.exe"), &info, &job(&junk, H264, Goal::High), None, &|| false, &|_| {}, &mut |_| {});
        println!("{bad:?}");
        assert!(bad.unwrap_err().contains("damaged"));
        assert!(d.leftovers().is_empty(), "{:?}", d.names());
    }
}
