//! Downloads a YouTube video with yt-dlp, into Downloads.
//!
//! A stopped or failed download stays resumable. Leave .part files, fragments
//! and intermediate streams to yt-dlp on the next attempt. Drawer never
//! removes a file on cancellation, even if it saw its name on stdout. It
//! could have been there before the task, or finished just as Cancel arrived.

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
    // One job owns the entire tree. Let Helper capture the processes to wait
    // on before killing them. A second job terminated by tasks::cancel can
    // otherwise empty the first while descendants still hold file handles.
    let out = Helper::from_command(run)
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
    use crate::platform::process::fake::{until, LIMIT};
    use crate::tasks;
    use std::fs;
    use std::io::Write as _;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::process::CommandExt as _;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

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
        assert_eq!(line("P|A | B"), Some(Line::Step("Finishing\nA | B".into())));
        assert_eq!(line(r"M|C:\x\Zoo [id].mp4"), Some(Line::File(r"C:\x\Zoo [id].mp4".into())));
        assert_eq!(line("[youtube] Extracting"), None);
        assert_eq!(why("WARNING: old\nERROR: [youtube] abc: Video unavailable\n"), "Video unavailable");
        assert_eq!(why("ERROR: unable to write: disk full"), "unable to write: disk full");
    }

    const MODE: &str = "DRAWER_TEST_DOWNLOAD";

    // Re-enter only the fixture, without invoking yt-dlp or accessing the network.
    fn fixture(dir: &Path, mode: &str) -> Command {
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", "youtube::tests::fake_download", "--quiet", "--nocapture"])
            .current_dir(dir).env(MODE, mode).creation_flags(CREATE_NO_WINDOW);
        run
    }

    #[test]
    fn fake_download() {
        let Ok(mode) = std::env::var(MODE) else { return };
        let dir = std::env::current_dir().unwrap();
        let file = dir.join("existing.mp4");
        let hold = |name: &str| {
            let mut f = fs::File::options().write(true).create_new(true).share_mode(0).open(name).unwrap();
            f.write_all(b"partial").unwrap();
            f
        };
        match mode.as_str() {
            "tree" => {
                let _video = hold("video.part");
                // Even a path already reported to Drawer isn't ours to delete.
                println!("\nM|{}", file.display());
                let mut child = fixture(&dir, "audio").spawn().unwrap();
                child.wait().unwrap();
            }
            "audio" => {
                let _audio = hold("audio.part");
                println!("\nD|none|42.9|Fixture");
                std::io::stdout().flush().unwrap();
                std::thread::sleep(LIMIT * 3);
            }
            "success" => println!("\nM|{}", file.display()),
            "missing" => println!("\nM|{}", dir.join("missing.mp4").display()),
            "error" => {
                println!("\nM|{}", file.display());
                eprintln!("ERROR: [youtube] abc: Video unavailable");
                std::process::exit(1);
            }
            _ => panic!("unknown fixture"),
        }
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drawer-download-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("existing.mp4"), b"mine").unwrap();
        dir
    }

    #[test]
    fn requires_success_and_the_reported_file() {
        let dir = folder("result");
        let run = |mode| fetch(fixture(&dir, mode), &Task::alone());
        assert_eq!(run("success").unwrap(), dir.join("existing.mp4"));
        assert!(run("missing").is_err());
        assert_eq!(run("error").unwrap_err().text, "Could not download the video\nVideo unavailable");
        assert_eq!(fs::read(dir.join("existing.mp4")).unwrap(), b"mine");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancel_ends_the_tree_and_keeps_partials_and_existing_files() {
        let dir = folder("cancel");
        let run = fixture(&dir, "tree");
        let (send, done) = std::sync::mpsc::channel();
        let id = tasks::start(std::ptr::null_mut(), "test download".into(), "Testing", "Testing", move |task| {
            let result = fetch(run, task);
            send.send(result.clone()).unwrap();
            result.map(|file| Finished { text: "Done".into(), button: Some(Button::ShowFile(file)) })
        });
        let ready = until(|| tasks::running().iter().any(|s| s.id() == id && s.text() == "Downloading sound 42%\nFixture"));
        tasks::cancel(id);
        assert!(ready);
        assert_eq!(done.recv_timeout(LIMIT).unwrap().unwrap_err().text, "Canceled");
        // Both processes hold exclusive handles until they die.
        for name in ["video.part", "audio.part"] {
            assert_eq!(fs::read(dir.join(name)).unwrap(), b"partial");
        }
        assert_eq!(fs::read(dir.join("existing.mp4")).unwrap(), b"mine");
        fs::remove_dir_all(dir).unwrap();
    }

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
