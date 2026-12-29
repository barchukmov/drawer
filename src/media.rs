//! What a video or audio file is, asked of ffprobe.

use crate::base::notices::Problem;
use crate::platform::process::{Helper, HelperError};
use futures::channel::oneshot;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

/// How long ffprobe, or ffmpeg asked what it can do, has to answer. A slow or
/// sleeping disk takes seconds.
pub const PROBE_TIME: Duration = Duration::from_secs(if cfg!(test) { 200 } else { 20 }); // tests share a busy PC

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
    pub rates: Rates,
}

/// As far as the file says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rates {
    /// Bits a second: of the whole file, the picture and the sound.
    pub total: Option<u64>,
    pub video: Option<u64>,
    pub audio: Option<u64>,
    /// The sound's samples a second, and its channels.
    pub samples: Option<u32>,
    pub channels: Option<u32>,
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

/// Asks ffprobe about the file, giving up once `canceled` says so.
pub fn probe(file: &Path, canceled: &dyn Fn() -> bool) -> Result<Info, Problem> {
    probe_with(&crate::programs::ffprobe()?, file, PROBE_TIME, canceled, &|_| {}).map_err(Into::into)
}

/// `spawned` gets ffprobe as it starts.
pub(crate) fn probe_with(ffprobe: &Path, file: &Path, time: Duration, canceled: &dyn Fn() -> bool, spawned: &dyn Fn(&Child)) -> Result<Info, String> {
    let what = "format=duration,bit_rate,nb_stream_groups:stream=index,codec_type,codec_name,bit_rate,sample_rate,channels,width,height,avg_frame_rate,pix_fmt,color_transfer,bits_per_raw_sample:stream_disposition=attached_pic:stream_tags=alpha_mode:stream_side_data=rotation:frame=media_type:frame_side_data=rotation";
    let mut run = Command::new(ffprobe);
    run.args(["-v", "error"])
        .args(plain_name(file))
        // One frame: a photo's rotation is only there.
        .args(["-read_intervals", "%+#1", "-show_entries", what, "-of", "json", "-i"])
        .arg(file);
    let out = Helper::from_command(run).timeout(time).on_spawn(spawned).run(canceled).map_err(|e| unfinished(e, "ffprobe"))?;
    parse(&out.stdout).ok_or_else(|| "It can't be read".into())
}

/// Like [`probe`], on a thread of its own. Letting go of the answer before
/// it's there ends ffprobe.
pub fn probe_apart(file: PathBuf) -> oneshot::Receiver<Result<Info, Problem>> {
    apart(move |canceled| probe(&file, canceled))
}

fn apart<T: Send + 'static>(f: impl FnOnce(&dyn Fn() -> bool) -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (tx, rx) = oneshot::channel();
    let run = move || {
        let end = f(&|| tx.is_canceled());
        let _ = tx.send(end);
    };
    // Without a thread the answer is lost, which the one waiting is told.
    let _ = std::thread::Builder::new().name("probe".into()).spawn(run);
    rx
}

/// Why a program came to no end of its own, for the user.
pub fn unfinished(e: HelperError, program: &str) -> String {
    match e {
        HelperError::Failed(e) => format!("Could not start {program}: {e}"),
        HelperError::TooLong => format!("{program} took too long"),
        HelperError::Canceled | HelperError::Stopped => "Canceled".into(),
    }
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
    let rate = |s: &serde_json::Value| s["bit_rate"].as_str().and_then(|r| r.parse().ok()).filter(|r| *r > 0);
    let rates = Rates {
        total: rate(&j["format"]),
        video: of("video").and_then(rate),
        audio: sound.and_then(rate),
        samples: sound.and_then(|s| s["sample_rate"].as_str()?.parse().ok()),
        channels: sound.and_then(|s| s["channels"].as_u64()).map(|n| n as u32),
    };
    (video.is_some() || audio.is_some()).then_some(Info { length, video, audio, deep_audio, cover, tiles, rates })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::process::fake::{until, Owner, LIMIT};
    use std::sync::Arc;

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
        let hangs = Fake::new("hangs", "ping -n 120 127.0.0.1 >nul");
        let owner = Owner::new();
        assert_eq!(hangs.probe(Duration::from_secs(2), &|| false, &|c| owner.take(c)), Err("ffprobe took too long".into()));
        assert!(owner.all_gone(), "{:?}", owner.count());
        // Once cmd has started ping.
        let owner = Owner::new();
        assert_eq!(hangs.probe(LIMIT, &|| owner.count().1 >= 2, &|c| owner.take(c)), Err("Canceled".into()));
        assert!(owner.all_gone(), "{:?}", owner.count());
        // Asked before it starts, nothing does.
        assert_eq!(hangs.probe(LIMIT, &|| true, &|_| panic!("started")), Err("Canceled".into()));
    }

    /// As when another file is shown before the answer is there.
    #[test]
    fn an_answer_nobody_waits_for_ends_ffprobe() {
        let hangs = Arc::new(Fake::new("apart", "ping -n 120 127.0.0.1 >nul"));
        let owner = Arc::new(Owner::new());
        let (tool, job) = (hangs.clone(), owner.clone());
        let answer = apart(move |canceled| tool.probe(LIMIT * 2, canceled, &|c| job.take(c)));
        assert!(until(|| owner.count().1 >= 2));
        drop(answer);
        assert!(owner.all_gone(), "{:?}", owner.count());
        // The thread lets go of it, too.
        assert!(until(|| Arc::strong_count(&hangs) == 1));

        let quick = Fake::new("apart-quick", "exit /b 0");
        let answer = apart(move |canceled| quick.probe(LIMIT, canceled, &|_| {}));
        assert_eq!(futures::executor::block_on(answer).unwrap().unwrap().length, 65.5);
    }

    #[test]
    fn reads_what_ffprobe_says() {
        let j = br#"{"streams":[{"codec_name":"mjpeg","codec_type":"video","width":9,"height":9,"avg_frame_rate":"0/0","disposition":{"attached_pic":1}},
            {"codec_name":"h264","codec_type":"video","width":1920,"height":1080,"avg_frame_rate":"60000/1001","disposition":{"attached_pic":0},"side_data_list":[{"rotation":-90}]},
            {"codec_name":"pcm_s16le","codec_type":"audio","bit_rate":"1536000","sample_rate":"48000","channels":2,"avg_frame_rate":"0/0","disposition":{"attached_pic":0}}],"format":{"duration":"65.500000","bit_rate":"9000000"}}"#;
        assert_eq!(parse(j).unwrap().line(), "1:05 · 1080 × 1920 · 59.94 fps · H.264 · PCM");
        assert_eq!(parse(j).unwrap().rates, Rates { total: Some(9_000_000), video: None, audio: Some(1_536_000), samples: Some(48_000), channels: Some(2) });
        assert_eq!(parse(b"{}"), None);
        assert_eq!(clock(3723.9), "1:02:03");
    }
}
