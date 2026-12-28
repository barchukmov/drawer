//! Downloads a YouTube video with yt-dlp, into Downloads.
//!
//! A stopped or failed download stays resumable. Leave .part files, fragments
//! and intermediate streams to yt-dlp on the next attempt. Drawer never
//! removes a file on cancellation, even if it saw its name on stdout. It
//! could have been there before the task, or finished just as Cancel arrived.
    #[test]
    fn uses_the_configured_tools_and_resumable_output() {
        let node = Path::new(r"C:\JS Tools\node.exe");
        for runtime in [None, Some(node)] {
            let run = command(Path::new("yt-dlp.exe"), Path::new("media tools/ffmpeg.exe"), runtime, Path::new("downloads"), "link");
            let args: Vec<_> = run.get_args().map(|a| a.to_str().unwrap()).collect();
            assert!(args.ends_with(&["--", "link"]));
            for option in ["--ignore-config", "--no-playlist", "--part", "--continue", "--no-overwrites", "--no-post-overwrites"] {
                assert!(args.contains(&option));
            }
            for options in [&BEST[..], &LINES, &["--merge-output-format", "mp4", "--remux-video", "mp4"],
                &["--ffmpeg-location", "media tools/ffmpeg.exe", "-P", "downloads", "-o", "%(title).150B [%(id)s].%(ext)s"]] {
                assert!(args.windows(options.len()).any(|w| w == options));
            }
            let js = args.windows(2).find(|w| w[0] == "--js-runtimes").map(|w| w[1]);
            assert_eq!(js, runtime.map(|_| r"node:C:\JS Tools\node.exe"));
            assert!(run.get_envs().any(|(k, v)| k == "PYTHONUTF8" && v == Some("1".as_ref())));
        }
    }
}
use crate::base::notices::{Button, Problem};
use crate::platform::process::{Helper, Stream};
use crate::tasks::{Finished, Task};
use crate::{elevate, media, programs};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The video a link is to, as a plain link: any of YouTube's forms, with or
/// without https://, a playlist or a time in it.
pub fn link(text: &str) -> Option<String> {
    let rest = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://")).unwrap_or(text);
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let first = |s: &str| s.split(['/', '&', '#', '?']).next().unwrap_or_default().to_string();
    let id = match host.as_str() {
        "youtu.be" => first(path),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" | "www.youtube-nocookie.com" => match path.trim_end_matches('/') {
            "watch" => first(query.split('&').find_map(|q| q.strip_prefix("v="))?),
            path => first(["shorts/", "live/", "embed/", "v/"].iter().find_map(|p| path.strip_prefix(p))?),
        },
        _ => return None,
    };
    let valid = id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    valid.then(|| format!("https://www.youtube.com/watch?v={id}"))
}

/// The most pixels and frames there are, and of those H.264 and AAC, which
/// play everywhere. Above 1080p YouTube has VP9 or AV1 only.
const BEST: [&str; 4] = ["-f", "bv*+ba/b", "-S", "res,fps,hdr:12,vcodec:h264,acodec:aac"];

/// What yt-dlp prints, a line each: how far it is, and the file at the end.
const LINES: [&str; 6] = [
    "--progress-template",
    "download:D|%(info.vcodec)s|%(progress._percent)s|%(info.title)s",
    "--progress-template",
    "postprocess:P|%(info.title)s",
    "--print",
    "after_move:M|%(filepath)s",
];

#[derive(Debug, PartialEq)]
enum Line {
    /// The step, and the video's title.
    Step(String),
    File(PathBuf),
}

fn line(s: &str) -> Option<Line> {
    let (kind, rest) = s.trim_end().split_once('|')?;
    match kind {
        "D" => {
            let mut part = rest.splitn(3, '|');
            let (codec, percent, title) = (part.next()?, part.next()?.parse::<f32>().ok(), part.next()?);
            let what = if codec == "none" { "Downloading sound" } else { "Downloading video" };
            Some(Line::Step(match percent {
                Some(p) => format!("{what} {}%\n{title}", p.clamp(0., 100.) as u32),
                None => format!("{what}\n{title}"),
            }))
        }
        "P" => Some(Line::Step(format!("Finishing\n{rest}"))),
        "M" => Some(Line::File(rest.into())),
        _ => None,
    }
}

/// Why it failed, from what yt-dlp wrote: "ERROR: [youtube] <id>: <why>".
fn why(errors: &str) -> String {
    let Some(e) = errors.lines().rev().find_map(|l| l.trim().strip_prefix("ERROR: ")) else { return "yt-dlp stopped without saying why".into() };
    let e = if e.starts_with('[') { e.split_once(": ").map_or(e, |x| x.1) } else { e };
    e.trim().to_string()
}

pub fn download(link: &str, task: &Task) -> Result<Finished, Problem> {
    let folder = elevate::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Downloads).ok_or("Windows has no Downloads folder.")?;
    let exe = programs::YT_DLP.locate()?;
    let ffmpeg = programs::FFMPEG.locate()?;
    let node = programs::NODE.locate().ok();
    let file = fetch(command(&exe, &ffmpeg, node.as_deref(), &folder, link), task)?;
    let name = file.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Without the video's id, which only keeps the file's name its own.
    let name = name.rsplit_once(" [").map_or(name.as_str(), |n| n.0);
    Ok(Finished { text: format!("Video downloaded\n{name}"), button: Some(Button::ShowFile(file)) })
}

fn command(exe: &Path, ffmpeg: &Path, node: Option<&Path>, folder: &Path, link: &str) -> Command {
    let mut run = Command::new(exe);
    // Nothing from the user's own yt-dlp config: it could change what's printed.
    run.args(["--ignore-config", "--no-update", "--no-playlist", "--no-simulate", "--progress", "--newline", "--no-mtime", "--windows-filenames", "--encoding", "utf-8"]);
    run.args(BEST).args(["--merge-output-format", "mp4", "--remux-video", "mp4"]).args(LINES);
    run.args(["--part", "--continue", "--no-overwrites", "--no-post-overwrites"]);
    run.arg("--ffmpeg-location").arg(ffmpeg).arg("-P").arg(folder).args(["-o", "%(title).150B [%(id)s].%(ext)s"]);
    // YouTube needs a JavaScript engine; yt-dlp only looks for Deno by itself.
    if let Some(node) = node {
        run.arg("--js-runtimes").arg(format!("node:{}", node.display()));
    }
    run.args(["--", link]).env("PYTHONUTF8", "1");
    run
}

fn fetch(run: Command, task: &Task) -> Result<PathBuf, Problem> {
    let (mut file, mut said) = (None, String::new());
    let progress = |s: &str| {
        match line(s) {
            Some(Line::Step(text)) if text != said => {
                said = text.clone();
                task.say(text);
            }
            Some(Line::File(f)) => file = Some(f),
            _ => {}
        }
        ControlFlow::Continue(())
    };
    let out = Helper::from_command(run)
        .on_spawn(&|child| task.own(child))
        .on_line(Stream::Stdout, progress)
        .run(&|| task.canceled())
        .map_err(|e| media::unfinished(e, "yt-dlp"))?;
    match file {
        Some(f) if out.status.success() && f.is_file() => Ok(f),
        _ => Err(format!("Could not download the video\n{}", why(&String::from_utf8_lossy(&out.stderr))).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_in_every_form() {
        let plain = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
        for s in [
            plain,
            "http://youtube.com/watch?v=jNQXAC9IVRw",
            "www.youtube.com/watch?list=PL123&v=jNQXAC9IVRw&t=4s",
            "https://m.youtube.com/watch?v=jNQXAC9IVRw#x",
            "https://music.youtube.com/watch?v=jNQXAC9IVRw&si=abc",
            "https://youtu.be/jNQXAC9IVRw?si=abc",
            "youtu.be/jNQXAC9IVRw",
            "https://www.youtube.com/shorts/jNQXAC9IVRw",
            "https://www.youtube.com/live/jNQXAC9IVRw?feature=share",
            "https://www.youtube.com/embed/jNQXAC9IVRw/",
        ] {
            assert_eq!(link(s).as_deref(), Some(plain), "{s}");
        }
        for s in ["", "youtube", "https://www.youtube.com/", "https://www.youtube.com/@someone", "https://www.youtube.com/playlist?list=PL123", "https://youtu.be/short", "https://evil.com/watch?v=jNQXAC9IVRw", "https://youtube.com.evil.com/watch?v=jNQXAC9IVRw", "https://youtu.be/jNQXAC9IVR|", "see https://youtu.be/jNQXAC9IVRw"] {
            assert_eq!(link(s), None, "{s}");
        }
    }

    #[test]
    fn reads_what_yt_dlp_prints() {
        assert_eq!(line("D|avc1.4D400C|60.29|A | B\r"), Some(Line::Step("Downloading video 60%\nA | B".into())));
        assert_eq!(line("D|none|NA|Zoo"), Some(Line::Step("Downloading sound\nZoo".into())));
        assert_eq!(line(r"M|C:\x\Zoo [id].mp4"), Some(Line::File(r"C:\x\Zoo [id].mp4".into())));
        assert_eq!(line("[youtube] Extracting"), None);
        assert_eq!(why("WARNING: old\nERROR: [youtube] abc: Video unavailable\n"), "Video unavailable");
        assert_eq!(why("ERROR: unable to write: disk full"), "unable to write: disk full");
    }

    /// Downloads a 19-second video into the temp folder, and asks for one
    /// that isn't there. Run: cargo test downloads_a_video -- --ignored
    #[test]
    #[ignore = "uses the network"]
    fn downloads_a_video() {
        let dir = std::env::temp_dir().join(format!("drawer-youtube-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let steps = std::cell::RefCell::new(Vec::new());
        let (good, bad) = std::thread::scope(|s| {
            let bad = s.spawn(|| fetch("https://www.youtube.com/watch?v=aaaaaaaaaaa", &dir, |_| {}, |_| {}));
            (fetch("https://www.youtube.com/watch?v=jNQXAC9IVRw", &dir, |t| steps.borrow_mut().push(t), |_| {}), bad.join().unwrap())
        });
        println!("{good:?}\n{bad:?}\n{:?}", steps.borrow());
        let file = good.unwrap();
        assert!(file.extension().is_some_and(|e| e == "mp4") && std::fs::metadata(&file).unwrap().len() > 100_000);
        assert!(steps.borrow().iter().any(|s| s.starts_with("Downloading video 100%\nMe at the zoo")));
        assert!(bad.unwrap_err().text.contains("unavailable"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
