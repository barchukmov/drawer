//! What a video or audio file is, asked of ffprobe.

use crate::platform::{new_job, NtResumeProcess};
use std::io::Read;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

/// How long ffprobe, or ffmpeg asked what it can do, has to answer. A slow or
/// sleeping disk takes seconds.
pub const PROBE_TIME: Duration = Duration::from_secs(20);

pub const VIDEOS: &[&str] = &["mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "flv", "mpg", "mpeg", "mts", "m2ts", "3gp", "ogv", "mxf"];
pub const SOUNDS: &[&str] = &["mp3", "wav", "flac", "ogg", "oga", "opus", "m4a", "aac", "wma", "aif", "aiff"];

pub fn is_video(ext: &str) -> bool {
    VIDEOS.contains(&ext)
}

pub fn is_sound(ext: &str) -> bool {
    SOUNDS.contains(&ext)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// In seconds; 0 if the file doesn't say.
    pub length: f64,
    pub video: Option<Video>,
    /// The sound's codec, to read.
    pub audio: Option<String>,
    /// The sound has more than 16 bits.
    pub deep_audio: bool,
    /// The stream a cover picture is in, if it's one MP3 and M4A take.
    pub cover: Option<u32>,
    /// A picture in tiles (HEIC), of which the video is only the first.
    pub tiles: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    /// As shown: turned, if the file says to.
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub codec: String,
    /// The codec as ffmpeg names it.
    pub id: String,
    /// Brighter than white: PQ or HLG.
    pub hdr: bool,
    /// More than 8 bits.
    pub deep: bool,
    pub alpha: bool,
    pub rgb: bool,
}

impl Info {
    /// "1:05 · 1920 × 1080 · 60 fps · H.264 · AAC"
    pub fn line(&self) -> String {
        let mut all = Vec::new();
        if self.length > 0. {
            all.push(clock(self.length));
        }
        if let Some(v) = &self.video {
            all.push(format!("{} × {}", v.width, v.height));
            if v.fps > 0. {
                all.push(format!("{} fps", (v.fps * 100.).round() / 100.));
            }
            all.push(v.codec.clone());
        }
        all.extend(self.audio.clone());
        all.join(" · ")
    }
}

/// Seconds as 0:42 or 1:02:03.
pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.) as u64;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// Seconds as 0:42.5, to cut at.
pub fn precise(seconds: f64) -> String {
    let tenths = (seconds.max(0.) * 10.).round() as u64;
    format!("{}.{}", clock((tenths / 10) as f64), tenths % 10)
}

/// A codec's name as people write it.
fn codec(name: &str) -> String {
    match name {
        "h264" => "H.264".into(),
        "hevc" => "H.265".into(),
        "prores" => "ProRes".into(),
        "mpeg4" => "MPEG-4".into(),
        "vorbis" => "Vorbis".into(),
        "opus" => "Opus".into(),
        s if s.starts_with("pcm_") => "PCM".into(),
        s => s.to_uppercase(),
    }
}

/// Asks ffprobe about the file, giving up once `canceled` says so. `spawned`
/// gets ffprobe as it starts, for a task's Cancel to end it too.
pub fn probe(file: &Path, canceled: &dyn Fn() -> bool, spawned: &dyn Fn(&Child)) -> Result<Info, crate::base::notices::Problem> {
    probe_with(&crate::programs::ffprobe()?, file, PROBE_TIME, canceled, spawned).map_err(Into::into)
}

fn probe_with(ffprobe: &Path, file: &Path, time: Duration, canceled: &dyn Fn() -> bool, spawned: &dyn Fn(&Child)) -> Result<Info, String> {
    let what = "format=duration,nb_stream_groups:stream=index,codec_type,codec_name,width,height,avg_frame_rate,pix_fmt,color_transfer,bits_per_raw_sample:stream_disposition=attached_pic:stream_tags=alpha_mode:stream_side_data=rotation:frame=media_type:frame_side_data=rotation";
    let mut run = Command::new(ffprobe);
    run.args(["-v", "error"])
        .args(plain_name(file))
        // One frame: a photo's rotation is only there.
        .args(["-read_intervals", "%+#1", "-show_entries", what, "-of", "json", "-i"])
        .arg(file);
    let out = ask(run, time, canceled, spawned).map_err(|e| e.say("ffprobe"))?;
    parse(&out.stdout).ok_or_else(|| "It can't be read".into())
}

/// Why a program that was asked something gave no answer.
#[derive(Debug)]
pub enum NoAnswer {
    Failed(std::io::Error),
    TooLong,
    Canceled,
}

impl NoAnswer {
    pub fn say(self, program: &str) -> String {
        match self {
            NoAnswer::Failed(e) => format!("Could not start {program}: {e}"),
            NoAnswer::TooLong => format!("{program} took too long"),
            NoAnswer::Canceled => "Canceled".into(),
        }
    }
}

/// Ends the program with it, however the wait for it goes.
struct Held(Child);

impl Drop for Held {
    fn drop(&mut self) {
        // Over already, neither does anything.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs a program to its end, hidden, and gives back what it wrote. It's in a
/// job of its own before it runs, so past `time`, or once `canceled` says so,
/// it ends together with whatever it started, and nothing it had written is
/// used. `spawned` gets it while it's still held, for another owner to take it
/// too.
pub fn ask(mut program: Command, time: Duration, canceled: &dyn Fn() -> bool, spawned: &dyn Fn(&Child)) -> Result<Output, NoAnswer> {
    if canceled() {
        return Err(NoAnswer::Canceled);
    }
    let job = new_job();
    if job.is_null() {
        return Err(NoAnswer::Failed(std::io::Error::last_os_error()));
    }
    // Closed, it ends what's in it.
    let job = unsafe { OwnedHandle::from_raw_handle(job as _) };
    program.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Declared after the job, so it goes first and the job ends the rest.
    let mut child = Held(program.spawn().map_err(NoAnswer::Failed)?);
    spawned(&child.0);
    hear(&job, &mut child.0, time, canceled)
}

/// Takes the held program into the job, lets it run and waits for it.
fn hear(job: &OwnedHandle, child: &mut Child, time: Duration, canceled: &dyn Fn() -> bool) -> Result<Output, NoAnswer> {
    let process = child.as_raw_handle() as HANDLE;
    // Refused, the program itself is still ended in time, though not what it
    // started.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle() as _, process) } == 0 {
        crate::log!("a program couldn't be put in a job: {}", std::io::Error::last_os_error());
    }
    if unsafe { NtResumeProcess(process) } < 0 {
        return Err(NoAnswer::Failed(std::io::Error::other("it couldn't be let run")));
    }
    let until = Instant::now() + time;
    let pipes = [drain(child.stdout.take()), drain(child.stderr.take())];
    let mut got = [None, None];
    loop {
        if canceled() {
            return Err(NoAnswer::Canceled);
        }
        for (got, pipe) in got.iter_mut().zip(&pipes) {
            if got.is_none() {
                *got = pipe.try_recv().ok();
            }
        }
        // Its output ends only when what it started is done with it too.
        if got.iter().all(Option::is_some) {
            if let Some(status) = child.try_wait().map_err(NoAnswer::Failed)? {
                let [stdout, stderr] = got.map(Option::unwrap_or_default);
                return Ok(Output { status, stdout, stderr });
            }
        }
        if Instant::now() >= until {
            return Err(NoAnswer::TooLong);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Reads all along, on a thread: a full pipe would stop the program.
fn drain(pipe: Option<impl Read + Send + 'static>) -> Receiver<Vec<u8>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut all);
        }
        let _ = tx.send(all);
    });
    rx
}

/// What makes ffmpeg take "%d" in a picture's name as it is, not as a number
/// to count up. Goes before -i.
pub fn plain_name(file: &Path) -> &'static [&'static str] {
    let name = file.to_string_lossy();
    let counts = name.split('%').skip(1).any(|s| s.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with('d'));
    let ext = file.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "gif" if counts => &["-f", "gif"],
        "jpg" | "jpeg" | "jfif" | "png" | "webp" | "bmp" | "tif" | "tiff" | "tga" | "jp2" | "jxl" if counts => &["-f", "image2", "-pattern_type", "none"],
        _ => &[],
    }
}

fn parse(json: &[u8]) -> Option<Info> {
    let j: serde_json::Value = serde_json::from_slice(json).ok()?;
    let streams = j["streams"].as_array()?;
    let of = |kind: &str| streams.iter().find(|s| s["codec_type"] == kind && s["disposition"]["attached_pic"] != 1);
    let name = |s: &serde_json::Value| codec(s["codec_name"].as_str().unwrap_or("unknown"));
    let video = of("video").and_then(|s| {
        let (w, h) = (s["width"].as_u64()? as u32, s["height"].as_u64()? as u32);
        let rotation = |s: &serde_json::Value| s["side_data_list"].as_array().into_iter().flatten().find_map(|d| d["rotation"].as_f64());
        let frame = || j["frames"].as_array()?.iter().find(|f| f["media_type"] == "video").and_then(rotation);
        let turned = rotation(s).or_else(frame).is_some_and(|r| (r / 90.).round() as i64 % 2 != 0);
        let fps = s["avg_frame_rate"].as_str().and_then(|r| r.split_once('/')).and_then(|(a, b)| Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?)).filter(|f| f.is_finite()).unwrap_or(0.);
        let (width, height) = if turned { (h, w) } else { (w, h) };
        let pixels = s["pix_fmt"].as_str().unwrap_or_default();
        let has = |all: &[&str]| all.iter().any(|p| pixels.contains(p));
        (w > 0 && h > 0).then(|| Video {
            width,
            height,
            fps,
            codec: name(s),
            id: s["codec_name"].as_str().unwrap_or_default().into(),
            hdr: matches!(s["color_transfer"].as_str(), Some("smpte2084" | "arib-std-b67")),
            deep: has(&["p9", "p10", "p12", "p14", "p16", "p010", "p012", "p016", "p210", "p216", "p410", "p416", "x2rgb", "x2bgr", "48", "64", "gray1", "ya16", "f32", "f16", "v30", "y210", "y212"]),
            // VP8 and VP9 keep it beside the picture, and only say so.
            alpha: has(&["rgba", "bgra", "argb", "abgr", "yuva", "gbrap", "ya8", "ya16", "pal8", "vuya", "ayuv"]) || s["tags"]["alpha_mode"] == "1",
            rgb: has(&["rgb", "bgr", "gbr", "pal8"]),
        })
    });
    let sound = of("audio");
    let audio = sound.map(name);
    let deep_audio = sound.is_some_and(|s| {
        let bits = s["bits_per_raw_sample"].as_str().and_then(|b| b.parse().ok()).unwrap_or(0);
        bits > 16 || s["codec_name"].as_str().is_some_and(|c| ["pcm_s24", "pcm_s32", "pcm_f", "pcm_u24", "pcm_u32"].iter().any(|p| c.starts_with(p)))
    });
    let cover = streams.iter().find(|s| s["disposition"]["attached_pic"] == 1 && matches!(s["codec_name"].as_str(), Some("mjpeg" | "png"))).and_then(|s| s["index"].as_u64()).map(|i| i as u32);
    let tiles = j["format"]["nb_stream_groups"].as_u64().unwrap_or(0) > 0 && streams.iter().filter(|s| s["codec_type"] == "video").count() > 1;
    let length = j["format"]["duration"].as_str().and_then(|d| d.parse().ok()).unwrap_or(0.);
    (video.is_some() || audio.is_some()).then_some(Info { length, video, audio, deep_audio, cover, tiles })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use windows_sys::Win32::System::JobObjects::{JobObjectBasicAccountingInformation, QueryInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION};

    /// A job like a task's, to see what became of a program and all it started.
    struct Owner(OwnedHandle);

    impl Owner {
        fn new() -> Owner {
            Owner(unsafe { OwnedHandle::from_raw_handle(new_job() as _) })
        }

        fn job(&self) -> HANDLE {
            self.0.as_raw_handle() as _
        }

        /// For a moment after it was terminated, a job may still refuse.
        fn take(&self, child: &Child) {
            let until = Instant::now() + Duration::from_secs(5);
            while unsafe { AssignProcessToJobObject(self.job(), child.as_raw_handle() as _) } == 0 {
                let e = std::io::Error::last_os_error();
                assert!(e.kind() == std::io::ErrorKind::PermissionDenied && Instant::now() < until, "{e}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// How many programs it has had, and how many run.
        fn count(&self) -> (u32, u32) {
            let mut i: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let ok = unsafe { QueryInformationJobObject(self.job(), JobObjectBasicAccountingInformation, &mut i as *mut _ as *mut _, std::mem::size_of_val(&i) as u32, std::ptr::null_mut()) };
            assert_ne!(ok, 0);
            (i.TotalProcesses, i.ActiveProcesses)
        }

        fn all_gone(&self) -> bool {
            let until = Instant::now() + Duration::from_secs(5);
            while self.count().1 > 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            self.count().1 == 0
        }
    }

    fn cmd(args: &[&str]) -> Command {
        let mut c = Command::new("cmd");
        c.arg("/c").args(args);
        c
    }

    /// Half a minute, in a program of its own that cmd starts.
    fn slow() -> Command {
        cmd(&["ping", "-n", "30", "127.0.0.1", ">nul"])
    }

    #[test]
    fn a_slow_program_is_ended_with_what_it_started() {
        let owner = Owner::new();
        let t = Instant::now();
        let end = ask(slow(), Duration::from_secs(1), &|| false, &|c| owner.take(c));
        assert!(matches!(end, Err(NoAnswer::TooLong)), "{end:?}");
        assert!(t.elapsed() >= Duration::from_secs(1) && t.elapsed() < Duration::from_secs(10));
        assert!(owner.count().0 >= 2 && owner.all_gone(), "{:?}", owner.count());
        assert_eq!(end.unwrap_err().say("ffprobe"), "ffprobe took too long");
    }

    #[test]
    fn cancel_ends_a_program_mid_wait() {
        let owner = Owner::new();
        let t = Instant::now();
        // Once cmd has started ping.
        let end = ask(slow(), Duration::from_secs(25), &|| owner.count().1 >= 2, &|c| owner.take(c));
        assert!(matches!(end, Err(NoAnswer::Canceled)), "{end:?}");
        assert!(t.elapsed() < Duration::from_secs(10) && owner.all_gone(), "{:?}", owner.count());
        // Asked before it starts, nothing does.
        let end = ask(slow(), Duration::from_secs(25), &|| true, &|_| panic!("started"));
        assert!(matches!(end, Err(NoAnswer::Canceled)), "{end:?}");
    }

    /// As a task's Cancel ends ffmpeg's answer about its filters.
    #[test]
    fn another_owner_can_end_it_and_take_what_comes_next() {
        let owner = Owner::new();
        // Held until it's taken: over already, no job would have it.
        let next = || {
            let mut c = cmd(&["exit"]).creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED).spawn().unwrap();
            owner.take(&c);
            assert!(unsafe { NtResumeProcess(c.as_raw_handle() as HANDLE) } >= 0);
            assert!(c.wait().unwrap().success());
        };
        next();
        let job = owner.job() as isize;
        let stop = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            unsafe { TerminateJobObject(job as _, 1) };
        });
        let t = Instant::now();
        let out = ask(slow(), Duration::from_secs(25), &|| false, &|c| owner.take(c)).unwrap();
        stop.join().unwrap();
        assert!(!out.status.success() && t.elapsed() < Duration::from_secs(10) && owner.all_gone());
        assert!(ask(cmd(&["exit"]), PROBE_TIME, &|| false, &|c| owner.take(c)).unwrap().status.success());
        next();
    }

    #[test]
    fn gives_back_all_a_program_wrote() {
        // More than a pipe holds, on both.
        let file = std::env::temp_dir().join(format!("drawer-ask-{}.txt", std::process::id()));
        let wrote = "0123456789abcdef".repeat(20_000);
        std::fs::write(&file, &wrote).unwrap();
        let name = file.to_str().unwrap();
        let out = ask(cmd(&["type", name, "&", "type", name, "1>&2", "&", "exit", "3"]), PROBE_TIME, &|| false, &|_| {});
        std::fs::remove_file(&file).unwrap();
        let out = out.unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert!(out.stdout.starts_with(wrote.as_bytes()) && out.stderr.starts_with(wrote.as_bytes()));
    }

    const JSON: &str = r#"{"streams":[{"codec_name":"aac","codec_type":"audio"}],"format":{"duration":"65.5"}}"#;

    /// Stands in for ffprobe: a batch file that says [`JSON`], then does `then`.
    struct Fake(PathBuf);

    impl Fake {
        fn new(name: &str, then: &str) -> Fake {
            let exe = std::env::temp_dir().join(format!("drawer-ffprobe-{name}-{}.cmd", std::process::id()));
            std::fs::write(exe.with_extension("json"), JSON).unwrap();
            std::fs::write(&exe, format!("@type \"%~dpn0.json\"\r\n@{then}\r\n")).unwrap();
            Fake(exe)
        }

        fn probe(&self, time: Duration, canceled: &dyn Fn() -> bool, spawned: &dyn Fn(&Child)) -> Result<Info, String> {
            probe_with(&self.0, Path::new("a 100%done.mp4"), time, canceled, spawned)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.with_extension("json"));
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn an_answer_in_time_is_read() {
        let info = Fake::new("quick", "exit /b 0").probe(PROBE_TIME, &|| false, &|_| {}).unwrap();
        assert_eq!((info.line().as_str(), info.length), ("1:05 · AAC", 65.5));
        let gone = probe_with(Path::new(r"C:\no such\ffprobe.exe"), Path::new("a.mp4"), PROBE_TIME, &|| false, &|_| {});
        assert!(gone.as_ref().is_err_and(|e| e.starts_with("Could not start ffprobe: ")), "{gone:?}");
    }

    /// All of the answer is there, but ffprobe doesn't end: it isn't used.
    #[test]
    fn a_hung_or_canceled_ffprobe_says_nothing() {
        let hangs = Fake::new("hangs", "ping -n 30 127.0.0.1 >nul");
        let owner = Owner::new();
        assert_eq!(hangs.probe(Duration::from_secs(2), &|| false, &|c| owner.take(c)), Err("ffprobe took too long".into()));
        assert!(owner.count().0 >= 2 && owner.all_gone(), "{:?}", owner.count());
        let owner = Owner::new();
        let t = Instant::now();
        assert_eq!(hangs.probe(PROBE_TIME, &|| owner.count().1 >= 2, &|c| owner.take(c)), Err("Canceled".into()));
        assert!(t.elapsed() < Duration::from_secs(10) && owner.all_gone(), "{:?}", owner.count());
    }

    #[test]
    fn reads_what_ffprobe_says() {
        let j = br#"{"streams":[{"codec_name":"mjpeg","codec_type":"video","width":9,"height":9,"avg_frame_rate":"0/0","disposition":{"attached_pic":1}},
            {"codec_name":"h264","codec_type":"video","width":1920,"height":1080,"avg_frame_rate":"60000/1001","disposition":{"attached_pic":0},"side_data_list":[{"rotation":-90}]},
            {"codec_name":"pcm_s16le","codec_type":"audio","avg_frame_rate":"0/0","disposition":{"attached_pic":0}}],"format":{"duration":"65.500000"}}"#;
        assert_eq!(parse(j).unwrap().line(), "1:05 · 1080 × 1920 · 59.94 fps · H.264 · PCM");
        assert_eq!(parse(b"{}"), None);
        assert_eq!(clock(3723.9), "1:02:03");
    }
}
