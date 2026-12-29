//! Downloads the video or the audio of a web page with yt-dlp, into Downloads.
//! Which sites it knows only yt-dlp can say, so any link is worth a try.
//!
//! A stopped or failed download stays resumable. Leave .part files, fragments
//! and intermediate streams to yt-dlp on the next attempt. Only the private
//! remux scratch file is disposable. A file yt-dlp reused may be the user's.

use crate::base::notices::{Button, Problem};
use crate::platform::process::{Helper, HelperError, Stream};
use crate::platform::wide_path;
use crate::tasks::{Finished, Task};
use crate::{elevate, media, programs};
use std::cell::Cell;
use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

/// The page a link is to, if there may be something to download on it: not a
/// site's front page, nor a YouTube page that isn't a video's. Only YouTube's may
/// go without https://.
pub fn link(text: &str) -> Option<String> {
    let rest = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://"));
    let (host, page) = rest.unwrap_or(text).split_once('/')?;
    let host = host.to_ascii_lowercase();
    if ["youtube.com", "youtu.be", "youtube-nocookie.com"].iter().any(|y| host.strip_suffix(y).is_some_and(|h| h.is_empty() || h.ends_with('.'))) {
        return video(text);
    }
    let valid = rest.is_some() && !page.is_empty() && host.contains('.') && !host.contains('@') && text.len() <= 2000;
    (valid && !text.contains(|c: char| c.is_whitespace() || c.is_control())).then(|| text.into())
}

/// The YouTube video a link is to, as a plain link: any of its forms, with or
/// without https://, a playlist or a time in it.
fn video(text: &str) -> Option<String> {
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

/// AAC where there is some, which every editor opens; else the best there is,
/// or that of the video.
const BEST_AUDIO: [&str; 5] = ["-f", "ba[acodec^=mp4a]/ba/b", "-x", "--audio-format", "best"];

/// For Settings, in yt-dlp's own terms.
pub fn asked_for(video: bool) -> String {
    if video { format!("{}, then MP4 without re-encoding", BEST.join(" ")) } else { BEST_AUDIO.join(" ") }
}

/// The file's name: the title, and the id, which keeps it its own.
const NAME: &str = "%(title).150B [%(id).60B].%(ext)s";

#[derive(Clone, Copy, PartialEq)]
enum What {
    Video,
    Audio,
}

/// What yt-dlp prints, a line each: how far it is, and the file at the end.
const LINES: [&str; 6] = [
    "--progress-template",
    "download:D|%(info.vcodec)s|%(progress._percent)s|%(info.title)s",
    "--progress-template",
    "postprocess:P|%(info.title)s",
    "--print",
    "after_move:M|%(__real_download)s|%(playlist_count)s|%(filepath)s",
];

#[derive(Debug, PartialEq)]
enum Line {
    /// The step, and the video's title.
    Step(String),
    /// `of`: how many the page has. Only the first is downloaded.
    File { path: PathBuf, downloaded: bool, of: u32 },
}

fn line(s: &str) -> Option<Line> {
    let (kind, rest) = s.trim_end().split_once('|')?;
    match kind {
        "D" => {
            let mut part = rest.splitn(3, '|');
            let (codec, percent, title) = (part.next()?, part.next()?.parse::<f32>().ok(), part.next()?);
            let what = if codec == "none" { "Downloading audio" } else { "Downloading video" };
            Some(Line::Step(match percent {
                Some(p) => format!("{what} {}%\n{title}", p.clamp(0., 100.) as u32),
                None => format!("{what}\n{title}"),
            }))
        }
        "P" => Some(Line::Step(format!("Finishing\n{rest}"))),
        "M" => {
            let mut part = rest.splitn(3, '|');
            let (made, of, path) = (part.next()?, part.next()?.parse().unwrap_or(1), part.next()?);
            Some(Line::File { path: path.into(), downloaded: made == "True", of })
        }
        _ => None,
    }
}

/// Why it failed, from what yt-dlp wrote: "ERROR: [youtube] <id>: <why>".
fn why(errors: &str) -> String {
    let Some(e) = errors.lines().rev().find_map(|l| l.trim().strip_prefix("ERROR: ")) else { return "yt-dlp stopped without saying why".into() };
    let e = if e.starts_with('[') { e.split_once(": ").map_or(e, |x| x.1) } else { e };
    if e.starts_with("Unsupported URL") {
        return "yt-dlp found nothing it can download on this page.".into();
    }
    if e.contains("--cookies") {
        return "The site wants you to be signed in, and Drawer can't be.".into();
    }
    e.trim().to_string()
}

pub fn best_video(link: &str, task: &Task) -> Result<Finished, Problem> {
    download(What::Video, link, task)
}

pub fn best_audio(link: &str, task: &Task) -> Result<Finished, Problem> {
    download(What::Audio, link, task)
}

fn download(what: What, link: &str, task: &Task) -> Result<Finished, Problem> {
    let folder = match crate::settings::get().download_folder() {
        Some(chosen) if !chosen.is_dir() => return Err(format!("The download folder isn't there\n{}", chosen.display()).into()),
        Some(chosen) => chosen,
        None => elevate::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Downloads).ok_or("Windows has no Downloads folder.")?,
    };
    let exe = programs::YT_DLP.locate()?;
    let ffmpeg = programs::FFMPEG.locate()?;
    let node = programs::NODE.locate().ok();
    let mut run = command(what, &exe, &ffmpeg, node.as_deref(), &folder);
    run.args(["--", link]);
    let (file, of) = fetch(what, run, Command::new(ffmpeg), task)?;
    let name = file.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Without the video's id, which only keeps the file's name its own.
    let name = name.rsplit_once(" [").map_or(name.as_str(), |n| n.0);
    let only = if of > 1 { format!("\nThe first of {of} on this page") } else { String::new() };
    Ok(Finished { text: format!("Downloaded\n{name}{only}"), button: Some(Button::ShowFile(file)) })
}

fn command(what: What, exe: &Path, ffmpeg: &Path, node: Option<&Path>, folder: &Path) -> Command {
    let mut run = Command::new(exe);
    // Nothing from the user's own yt-dlp config: it could change what's printed.
    run.args(["--ignore-config", "--no-update", "--no-playlist", "--playlist-items", "1", "--no-simulate", "--progress", "--newline", "--no-mtime", "--windows-filenames", "--encoding", "utf-8"]);
    match what {
        What::Video => run.args(BEST).args(["--merge-output-format", "mp4"]),
        What::Audio => run.args(BEST_AUDIO),
    };
    run.args(LINES);
    run.args(["--part", "--continue", "--no-overwrites", "--no-post-overwrites"]);
    run.arg("--ffmpeg-location").arg(ffmpeg).arg("-P").arg(folder).args(["-o", NAME]);
    // YouTube needs a JavaScript engine; yt-dlp only looks for Deno by itself.
    if let Some(node) = node {
        run.arg("--js-runtimes").arg(format!("node:{}", node.display()));
    }
    run.env("PYTHONUTF8", "1");
    run
}

// Let Helper alone own each process tree so it can collect handles before
// killing the job. The same cancellation flag covers both runs.
fn execute(helper: Helper<'_>, program: &str, task: &Task) -> Result<Output, Problem> {
    let started = Cell::new(false);
    helper.on_spawn(&|_| started.set(true)).run(&|| task.canceled()).map_err(|e| match e {
        HelperError::Failed(e) if started.get() => format!("I/O error running {program}\n{e}"),
        e => media::unfinished(e, program),
    }.into())
}

/// The file, and how many the page has.
fn fetch(what: What, run: Command, ffmpeg: Command, task: &Task) -> Result<(PathBuf, u32), Problem> {
    task.cancel_hint("Partial files kept. Download again to resume.");
    let (mut file, mut said) = (None, String::new());
    let progress = |s: &str| {
        match line(s) {
            Some(Line::Step(text)) if text != said => {
                said = text.clone();
                task.say(text);
            }
            Some(Line::File { path, downloaded, of }) => file = Some((path, downloaded, of)),
            _ => {}
        }
        ControlFlow::Continue(())
    };
    let out = execute(Helper::from_command(run).on_line(Stream::Stdout, progress), "yt-dlp", task)?;
    let Some((source, downloaded, of)) = file.filter(|(p, ..)| out.status.success() && p.is_file()) else {
        return Err(format!("Could not download it\n{}", why(&String::from_utf8_lossy(&out.stderr))).into());
    };
    if what == What::Audio || source.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) {
        return Ok((source, of));
    }
    remux(ffmpeg, &source, downloaded, task).map(|file| (file, of))
}

// Claim a new directory, even after a crash and PID reuse. Keep the temporary
// MP4 on the destination volume so publication is a single rename.
fn scratch(parent: &Path) -> std::io::Result<PathBuf> {
    let mut n = 0;
    loop {
        let dir = parent.join(format!("drawer-download-{}-{n}", std::process::id()));
        match fs::create_dir(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            result => return result.map(|_| dir),
        }
    }
}

/// As an MP4, or the file as it came if an MP4 can't hold it.
fn remux(mut ffmpeg: Command, source: &Path, downloaded: bool, task: &Task) -> Result<PathBuf, Problem> {
    if task.canceled() {
        return Err("Canceled".into());
    }
    task.say("Finishing".into());
    let dest = source.with_extension("mp4");
    let dir = scratch(source.parent().ok_or("Missing download folder")?).map_err(|e| format!("Could not prepare the MP4\n{e}"))?;
    let tmp = dir.join("video.mp4");
    ffmpeg.args(["-nostdin", "-v", "error", "-n", "-i"]).arg(source)
        .args(["-map", "0:v", "-map", "0:a?", "-c", "copy"]).arg(&tmp);
    let result = execute(Helper::from_command(ffmpeg), "ffmpeg", task).and_then(|out| {
        if task.canceled() {
            return Err("Canceled".into());
        }
        if !out.status.success() || !tmp.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
            return Ok(source.to_path_buf());
        }
        // No MOVEFILE_REPLACE_EXISTING, even if another file just appeared.
        if unsafe { MoveFileExW(wide_path(&tmp).as_ptr(), wide_path(&dest).as_ptr(), 0) } == 0 {
            return Err(format!("Could not save the MP4\n{}", std::io::Error::last_os_error()).into());
        }
        // --no-overwrites may have reused a file that wasn't ours. Unknown
        // __real_download values on older yt-dlp versions also mean keep it.
        if downloaded && !task.canceled() {
            let _ = fs::remove_file(source);
        }
        Ok(dest)
    });
    let _ = fs::remove_file(tmp); // there still, unless it became the MP4
    let _ = fs::remove_dir(dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::process::fake::{until, LIMIT};
    use crate::tasks;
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
        for s in ["", "youtube", "https://www.youtube.com/", "https://www.youtube.com/@someone", "https://www.youtube.com/playlist?list=PL123", "https://youtu.be/short", "evil.com/watch?v=jNQXAC9IVRw", "https://youtu.be/jNQXAC9IVR|", "see https://youtu.be/jNQXAC9IVRw"] {
            assert_eq!(link(s), None, "{s}");
        }
        // Any other site's page, as it is.
        for s in ["https://vimeo.com/76979871", "http://x.com/a/status/1?s=20", "https://youtube.com.example.org/a"] {
            assert_eq!(link(s).as_deref(), Some(s));
        }
        for s in ["https://vimeo.com", "https://vimeo.com/", "vimeo.com/76979871", "https://localhost/a", "https://me@a.com/b", "https://a.com/b c", "https://a.com/b\n--exec", "file://a.b/c", "--exec=a.b/c"] {
            assert_eq!(link(s), None, "{s}");
        }
    }

    #[test]
    fn reads_what_yt_dlp_prints() {
        assert_eq!(line("D|avc1.4D400C|60.29|A | B\r"), Some(Line::Step("Downloading video 60%\nA | B".into())));
        assert_eq!(line("D|none|NA|Zoo"), Some(Line::Step("Downloading audio\nZoo".into())));
        assert_eq!(line("P|A | B"), Some(Line::Step("Finishing\nA | B".into())));
        for (flag, downloaded) in [("True", true), ("False", false), ("NA", false)] {
            assert_eq!(line(&format!(r"M|{flag}|NA|C:\x\Zoo [id].mp4")), Some(Line::File { path: r"C:\x\Zoo [id].mp4".into(), downloaded, of: 1 }));
        }
        assert_eq!(line("M|True|3|a|b.mp4"), Some(Line::File { path: "a|b.mp4".into(), downloaded: true, of: 3 }));
        assert_eq!(line("[youtube] Extracting"), None);
        assert_eq!(why("WARNING: old\nERROR: [youtube] abc: Video unavailable\n"), "Video unavailable");
        assert!(why("ERROR: Unsupported URL: https://a.b/c").contains("nothing it can download"));
        assert_eq!(why("ERROR: unable to write: disk full"), "unable to write: disk full");
    }

    const MODE: &str = "DRAWER_TEST_DOWNLOAD";

    // Re-enter only the fixture, without invoking yt-dlp or accessing the network.
    fn fixture(dir: &Path, mode: &str) -> Command {
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", "download::tests::fake_download", "--quiet", "--nocapture"])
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
                println!("\nM|False|NA|{}", file.display());
                let mut child = fixture(&dir, "audio").spawn().unwrap();
                child.wait().unwrap();
            }
            "audio" => {
                let _audio = hold("audio.part");
                println!("\nD|none|42.9|Fixture");
                std::io::stdout().flush().unwrap();
                std::thread::sleep(LIMIT * 3);
            }
            "success" => println!("\nM|False|NA|{}", file.display()),
            "silent" => {
                fs::File::create_new("silent.webm").unwrap().write_all(b"source").unwrap();
                println!("\nM|True|NA|{}", dir.join("silent.webm").display());
            }
            "failed-remux" | "raced-remux" => {
                let output = std::env::args_os().next_back().unwrap();
                fs::File::create_new(output).unwrap().write_all(b"output").unwrap();
                if mode == "failed-remux" {
                    std::process::exit(1);
                }
                // The destination appears while ffmpeg is running.
                fs::File::create_new("silent.mp4").unwrap().write_all(b"mine").unwrap();
            }
            "missing" => println!("\nM|False|NA|{}", dir.join("missing.mp4").display()),
            "error" => {
                println!("\nM|False|NA|{}", file.display());
                eprintln!("ERROR: [youtube] abc: Video unavailable");
                std::process::exit(1);
            }
            _ => panic!("unknown fixture"),
        }
    }

    fn folder() -> PathBuf {
        let dir = scratch(&std::env::temp_dir()).unwrap();
        fs::write(dir.join("existing.mp4"), b"mine").unwrap();
        dir
    }

    #[test]
    fn requires_success_and_the_reported_file() {
        let dir = folder();
        let run = |mode| fetch(What::Video, fixture(&dir, mode), Command::new("unused"), &Task::alone()).map(|f| f.0);
        assert_eq!(run("success").unwrap(), dir.join("existing.mp4"));
        assert!(run("missing").is_err());
        assert_eq!(run("error").unwrap_err().text, "Could not download it\nVideo unavailable");
        assert_eq!(fs::read(dir.join("existing.mp4")).unwrap(), b"mine");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_remux_and_late_collision_keep_the_download() {
        for mode in ["failed-remux", "raced-remux"] {
            let dir = folder();
            let mut ffmpeg = fixture(&dir, mode);
            ffmpeg.arg("--"); // ffmpeg arguments after the test harness's flags
            let result = fetch(What::Video, fixture(&dir, "silent"), ffmpeg, &Task::alone()).map(|f| f.0);
            assert_eq!(fs::read(dir.join("silent.webm")).unwrap(), b"source");
            assert!(dir.read_dir().unwrap().all(|entry| entry.unwrap().path().is_file()));
            let dest = dir.join("silent.mp4");
            if mode == "failed-remux" {
                assert_eq!(result.unwrap(), dir.join("silent.webm"));
                assert!(!dest.exists());
            } else {
                assert!(result.is_err());
                assert_eq!(fs::read(dest).unwrap(), b"mine");
            }
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn cancel_ends_the_tree_and_keeps_partials_and_existing_files() {
        let dir = folder();
        let run = fixture(&dir, "tree");
        let (send, done) = std::sync::mpsc::channel();
        let id = tasks::start(std::ptr::null_mut(), "test download".into(), "Testing", "Testing", move |task| {
            let result = fetch(What::Video, run, Command::new("unused"), task).map(|f| f.0);
            send.send(result.clone()).unwrap();
            result.map(|file| Finished { text: "Done".into(), button: Some(Button::ShowFile(file)) })
        });
        let ready = until(|| tasks::running().iter().any(|s| s.id() == id && s.text() == "Downloading audio 42%\nFixture"));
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
    #[ignore = "offline integration with installed yt-dlp and ffmpeg"]
    fn video_only_remux_can_be_interrupted_and_retried() {
        let (Some(yt), Some(ffmpeg)) = (crate::platform::find::find_tool("yt-dlp.exe"), crate::platform::find::find_tool("ffmpeg.exe")) else { return };
        let dir = folder();
        let clip = dir.join("sample.webm");
        let encode = Helper::new(&ffmpeg).args(["-nostdin", "-v", "error", "-n", "-f", "lavfi", "-i", "color=s=64x64:d=10", "-c:v", "libvpx-vp9"])
            .args([&clip]).run(&|| false).unwrap();
        assert!(encode.status.success());
        let url = format!("file:///{}", clip.to_str().unwrap().replace('\\', "/").replace('%', "%25").replace(' ', "%20").replace('#', "%23"));
        let info = dir.join("input.json");
        let json = serde_json::json!({
            "id": "fixture", "title": "Silent", "extractor": "generic", "extractor_key": "Generic", "webpage_url": url,
            "formats": [{"url": url, "format_id": "v", "ext": "webm", "acodec": "none", "vcodec": "vp9"}]
        });
        fs::write(&info, serde_json::to_vec(&json).unwrap()).unwrap();
        let download = || {
            let mut run = command(What::Video, &yt, &ffmpeg, None, &dir);
            run.args(["--enable-file-urls", "--load-info-json"]).arg(&info);
            run
        };
        let source = dir.join("Silent [fixture].webm");
        let dest = source.with_extension("mp4");
        // Read at playback speed so we can stop a real remux after it opens
        // its output. No sleeps or race against a tiny stream copy.
        let run = download();
        let mut slow = Command::new(&ffmpeg);
        slow.arg("-re");
        let (send, done) = std::sync::mpsc::channel();
        let id = tasks::start(std::ptr::null_mut(), "test remux".into(), "Testing", "Testing", move |task| {
            let result = fetch(What::Video, run, slow, task).map(|f| f.0);
            send.send(result.clone()).unwrap();
            result.map(|_| Finished { text: "Done".into(), button: None })
        });
        let writing = || dir.read_dir().unwrap().flatten().any(|e| e.path().join("video.mp4").is_file());
        let ready = until(|| writing() || !tasks::running().iter().any(|s| s.id() == id));
        let interrupted = writing() && !dest.exists();
        tasks::cancel(id);
        let stopped = done.recv_timeout(LIMIT).unwrap();
        assert!(ready && interrupted && stopped.is_err_and(|e| e.text == "Canceled"));
        assert!(!dest.exists() && !writing());
        assert!(fs::read(&source).unwrap() == fs::read(&clip).unwrap());

        let retry = || fetch(What::Video, download(), Command::new(&ffmpeg), &Task::alone()).map(|f| f.0);
        assert!(retry().is_ok_and(|p| p == dest));
        let decode = Helper::new(&ffmpeg).args(["-nostdin", "-v", "error", "-xerror", "-i"]).args([&dest])
            .args(["-f", "null", "-"]).run(&|| false).unwrap();
        assert!(decode.status.success());
        // On retry yt-dlp reused a file. It could just as well be the user's.
        assert!(source.is_file());
        let saved = fs::read(&dest).unwrap();
        assert!(retry().is_err());
        assert!(fs::read(&dest).unwrap() == saved && source.is_file());
        // A fresh download, on the other hand, needs no WebM after success.
        fs::remove_file(&source).unwrap();
        fs::remove_file(&dest).unwrap();
        assert!(retry().is_ok_and(|p| p == dest));
        assert!(dest.is_file() && !source.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn uses_the_configured_tools_and_resumable_output() {
        let node = Path::new(r"C:\JS Tools\node.exe");
        for runtime in [None, Some(node)] {
            let run = command(What::Video, Path::new("yt-dlp.exe"), Path::new("media tools/ffmpeg.exe"), runtime, Path::new("downloads"));
            let args: Vec<_> = run.get_args().map(|a| a.to_str().unwrap()).collect();
            assert!(!args.contains(&"--remux-video"));
            for option in ["--ignore-config", "--no-playlist", "--part", "--continue", "--no-overwrites", "--no-post-overwrites"] {
                assert!(args.contains(&option));
            }
            for options in [&BEST[..], &LINES, &["--merge-output-format", "mp4"],
                &["--ffmpeg-location", "media tools/ffmpeg.exe", "-P", "downloads", "-o", NAME], &["--playlist-items", "1"]] {
                assert!(args.windows(options.len()).any(|w| w == options));
            }
            let js = args.windows(2).find(|w| w[0] == "--js-runtimes").map(|w| w[1]);
            assert_eq!(js, runtime.map(|_| r"node:C:\JS Tools\node.exe"));
            assert!(run.get_envs().any(|(k, v)| k == "PYTHONUTF8" && v == Some("1".as_ref())));
        }
    }
}
