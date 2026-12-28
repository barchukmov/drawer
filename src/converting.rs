//! Converting files, asked by the search window's Convert mode and done in
//! the tray, as one task for all of them: it goes on when the window closes,
//! and its toast can cancel it.

use crate::base::messages::{to_tray, Conversion, ToTray};
use crate::convert::{self, Job};
use crate::pdf::{self, Split};
use crate::spotlight::views::size_text;
use crate::tasks::{self, Finished, Task};
use crate::base::notices::{Button, Problem};
use crate::{media, programs};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::HWND;

/// A [`Conversion`] that was checked.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Files(Vec<Job>),
    /// PDFs into one, in this order.
    Combine(Vec<PathBuf>),
    /// A PDF into one for each of these ("1-3, 5"), or for each page.
    Separate(PathBuf, Option<String>),
}

impl Request {
    fn to_message(&self) -> Conversion {
        match self {
            Request::Files(jobs) => Conversion::Files(jobs.iter().map(Job::to_json).collect()),
            Request::Combine(files) => Conversion::Combine(files.clone()),
            Request::Separate(file, pages) => Conversion::Separate(file.clone(), pages.clone()),
        }
    }

    /// None if there's nothing to do, or a job isn't one the converter takes.
    fn checked(asked: Conversion) -> Option<Request> {
        match asked {
            Conversion::Files(jobs) => jobs.iter().map(Job::from_json).collect::<Option<Vec<_>>>().filter(|j| !j.is_empty()).map(Request::Files),
            Conversion::Combine(files) => (files.len() > 1).then_some(Request::Combine(files)),
            Conversion::Separate(file, pages) => (!file.as_os_str().is_empty()).then_some(Request::Separate(file, pages)),
        }
    }

    /// The same for the same work, so that isn't started twice.
    fn key(&self) -> String {
        format!("convert:{self:?}")
    }
}

/// From the search window's process.
pub fn ask_tray(r: &Request) -> Result<(), String> {
    to_tray(&ToTray::Convert(r.to_message())).or_refused("Drawer didn't take the files")
}

/// In the tray: starts what's asked for.
pub fn asked(tray: HWND, asked: Conversion) -> bool {
    let Some(r) = Request::checked(asked) else { return false };
    let title = match r {
        Request::Files(_) => "Converting",
        Request::Combine(_) => "Combining",
        Request::Separate(..) => "Separating",
    };
    tasks::start(tray, r.key(), title, title, move |task| run(&r, task));
    true
}

fn name(f: &Path) -> String {
    f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Says how far it is, and stops the work once Cancel is pressed. The toast
/// then says "Canceled", as for any task that fails after that.
fn pdf_progress<'a>(task: &'a Task, what: &'static str, detail: String) -> impl FnMut(u32) -> ControlFlow<()> + 'a {
    let mut last = None;
    move |p| {
        if task.canceled() {
            return ControlFlow::Break(());
        }
        // Check every page, but only post when the percentage changes.
        if last != Some(p) {
            task.say(format!("{what} {p}%\n{detail}"));
            last = Some(p);
        }
        ControlFlow::Continue(())
    }
}

fn run(r: &Request, task: &Task) -> Result<Finished, Problem> {
    match r {
        Request::Files(jobs) => files(jobs, task),
        Request::Combine(files) => {
            let mut progress = pdf_progress(task, "Combining", format!("{} PDFs", files.len()));
            let made = pdf::combine(files, &mut progress).map_err(|e| format!("Could not combine them\n{e}"))?;
            Ok(Finished { text: format!("{} PDFs combined\n{}", files.len(), name(&made)), button: Some(Button::ShowFile(made)) })
        }
        Request::Separate(file, pages) => {
            let fail = |e| format!("Could not separate {}\n{e}", name(file));
            let how = match pages {
                None => Split::EachPage,
                Some(text) => Split::Ranges(pdf::ranges(text, pdf::pages(file).map_err(fail)?).ok_or_else(|| fail("It has no such pages".into()))?),
            };
            let mut progress = pdf_progress(task, "Separating", name(file));
            let made = pdf::separate(file, &how, &mut progress).map_err(fail)?;
            Ok(Finished { text: format!("PDF separated\n{}", name(&made)), button: Some(Button::ShowFile(made)) })
        }
    }
}

fn files(jobs: &[Job], task: &Task) -> Result<Finished, Problem> {
    let ffmpeg = programs::FFMPEG.locate()?;
    let (mut made, mut failed) = (Vec::new(), Vec::new());
    for (i, job) in jobs.iter().enumerate() {
        let what = if jobs.len() > 1 { format!("Converting {} of {}", i + 1, jobs.len()) } else { "Converting".into() };
        let say = |p: u32| task.say(format!("{what}, {p}%\n{}", name(&job.file)));
        say(0);
        let done = media::probe(&job.file, &|| task.canceled(), &|child| task.own(child)).and_then(|info| convert::convert(&ffmpeg, &info, job, &|child| task.own(child), &mut |p| say(p)).map_err(Problem::from));
        if task.canceled() {
            return Err("Canceled".into());
        }
        match done {
            Ok(file) => made.push(file),
            Err(e) => {
                // Not why: that can name the user's files.
                crate::log!("converting: file {} of {} failed", i + 1, jobs.len());
                failed.push(Problem { text: format!("{}: {}", name(&job.file), e.text.replace('\n', ". ")), ..e });
            }
        }
    }
    let Some(last) = made.last().cloned() else {
        let title = if failed.len() == 1 { "Could not convert it".into() } else { format!("Could not convert any of the {} files", failed.len()) };
        let first = failed.remove(0);
        return Err(Problem { text: format!("{title}\n{}", first.text), ..first });
    };
    let text = match (made.len(), failed.first()) {
        (n, Some(first)) => format!("{n} converted, {} not\n{first}", failed.len()),
        (1, None) => {
            let size = |f: &Path| std::fs::metadata(f).map(|m| size_text(m.len())).unwrap_or_default();
            format!("Converted, {} (was {})\n{}", size(&last), size(&jobs[0].file), name(&last))
        }
        (n, None) => format!("{n} files converted\nEach is next to its original"),
    };
    Ok(Finished { text, button: Some(Button::ShowFile(last)) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::{Format, Goal, Size};
    use serde_json::json;

    /// What the tray makes of it.
    fn crossed(r: &Request) -> Option<Request> {
        let sent = serde_json::to_string(&ToTray::Convert(r.to_message())).unwrap();
        let ToTray::Convert(c) = serde_json::from_str(&sent).unwrap() else { panic!() };
        Request::checked(c)
    }

    /// As the window asks for it, all the way to files on the disk.
    /// Run: cargo test converts_for_real -- --ignored --nocapture
    #[test]
    #[ignore = "needs ffmpeg"]
    fn converts_for_real() {
        let dir = std::env::temp_dir().join(format!("drawer-converting-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ffmpeg = programs::FFMPEG.locate().unwrap();
        let make = |args: &[&str], to: &str| {
            use std::os::windows::process::CommandExt as _;
            assert!(std::process::Command::new(&ffmpeg).creation_flags(0x0800_0000).args(["-v", "error"]).args(args).arg(dir.join(to)).status().unwrap().success());
            dir.join(to)
        };
        let clip = make(&["-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30:d=4", "-f", "lavfi", "-i", "sine=d=4", "-preset", "ultrafast"], "קליפ 1.mp4");
        let photo = make(&["-f", "lavfi", "-i", "testsrc2=s=900x1200", "-frames:v", "1"], "photo.png");
        let job = |file: &PathBuf, format, goal, size, crop, trim| Job { file: file.clone(), format, goal, size, crop, trim };
        let jobs = vec![
            job(&clip, Format::H264, Goal::Bytes(400_000), Size::Short(480), Some([0.25, 0., 0.5, 1.]), Some((1., 3.))),
            job(&clip, Format::WebM, Goal::Small, Size::Exact(320, 0), None, None),
            job(&clip, Format::Mp3, Goal::High, Size::Same, None, Some((1., 3.))),
            job(&photo, Format::WebP, Goal::Medium, Size::Same, Some([0., 0.125, 1., 0.75]), None),
            job(&dir.join("gone.mp4"), Format::Mp3, Goal::High, Size::Same, None, None),
        ];
        let end = run(&crossed(&Request::Files(jobs)).unwrap(), &Task::alone()).unwrap();
        println!("{}", end.text);
        assert!(end.text.starts_with("4 converted, 1 not\ngone.mp4: "), "{}", end.text);
        let is = |name: &str| media::probe(&dir.join(name), &|| false, &|_| {}).unwrap();
        let size = |i: &media::Info| i.video.as_ref().map(|v| (v.width, v.height));
        let small = is("קליפ 1 2.mp4");
        println!("{} | {} | {} | {}", small.line(), is("קליפ 1.webm").line(), is("קליפ 1.mp3").line(), is("photo.webp").line());
        assert!((small.length - 2.).abs() < 0.1 && std::fs::metadata(dir.join("קליפ 1 2.mp4")).unwrap().len() <= 400_000);
        assert_eq!((size(&small), size(&is("קליפ 1.webm")), size(&is("photo.webp"))), (Some((480, 540)), Some((320, 180)), Some((900, 900))));
        // PDFs: three pages in two files, together and apart again.
        let pdf = |name: &str, pages: usize| {
            let mut s = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n".to_string();
            let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", i + 3)).collect();
            s += &format!("2 0 obj<</Type/Pages/MediaBox[0 0 200 100]/Count {pages}/Kids[{}]>>endobj\n", kids.join(" "));
            for i in 0..pages {
                s += &format!("{} 0 obj<</Type/Page/Parent 2 0 R>>endobj\n", i + 3);
            }
            std::fs::write(dir.join(name), s + "trailer<</Root 1 0 R>>\n%%EOF").unwrap();
            dir.join(name)
        };
        let ask = |r: Request| run(&crossed(&r).unwrap(), &Task::alone());
        let end = ask(Request::Combine(vec![pdf("b.pdf", 2), pdf("a.pdf", 1)])).unwrap();
        assert_eq!(end.text, "2 PDFs combined\nb combined.pdf");
        let whole = dir.join("b combined.pdf");
        assert_eq!(pdf::pages(&whole), Ok(3));
        println!("{} | {}", ask(Request::Separate(whole.clone(), None)).unwrap().text, ask(Request::Separate(whole.clone(), Some("1-2".into()))).unwrap().text);
        assert_eq!(std::fs::read_dir(dir.join("b combined pages")).unwrap().count(), 3);
        assert_eq!(ask(Request::Separate(whole, Some("7".into()))).err().unwrap(), "Could not separate b combined.pdf\nIt has no such pages".into());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Run: cargo test starts_programs_fast -- --ignored --nocapture
    #[test]
    #[ignore = "measures"]
    fn starts_programs_fast() {
        use std::os::windows::process::CommandExt as _;
        let probe = programs::ffprobe().unwrap();
        for (what, exe, args) in [("ffprobe", probe.as_path(), "-version"), ("where", Path::new(r"C:\Windows\System32\where.exe"), "/?")] {
            for flags in [0, 0x0800_0000] {
                let all: Vec<String> = (0..4).map(|_| {
                    let t = std::time::Instant::now();
                    let mut c = std::process::Command::new(exe).arg(args).creation_flags(flags).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn().unwrap();
                    let started = t.elapsed().as_millis();
                    c.wait().unwrap();
                    format!("{started}/{}", t.elapsed().as_millis())
                }).collect();
                println!("{what} {flags:x}: {all:?} ms");
            }
        }
    }

    #[test]
    fn requests_cross_to_the_tray() {
        let job = Job { file: r"C:\שלום\a 'b' [1].mov".into(), format: Format::WebM, goal: Goal::Bytes(10_000_000), size: Size::Exact(1280, 720), crop: Some([0.25, 0., 0.5, 1.]), trim: Some((1.5, 9.25)) };
        let plain = Job { file: r"C:\b.png".into(), format: Format::WebP, goal: Goal::High, size: Size::Same, crop: None, trim: None };
        for r in [Request::Files(vec![job.clone(), plain.clone()]), Request::Combine(vec!["a.pdf".into(), "b.pdf".into()]), Request::Separate("a.pdf".into(), Some("1-3, 5".into())), Request::Separate("a.pdf".into(), None)] {
            assert_eq!(crossed(&r), Some(r));
        }
        // One bad job refuses them all; `convert` tests what makes a job bad.
        let (good, mut relative) = (plain.to_json(), plain.to_json());
        relative["file"] = json!("b.png");
        for bad in [Conversion::Files(vec![]), Conversion::Files(vec![json!({ "file": "a" })]), Conversion::Files(vec![good, relative]), Conversion::Combine(vec!["a.pdf".into()]), Conversion::Separate("".into(), None)] {
            assert!(!asked(std::ptr::null_mut(), bad.clone()), "{bad:?}");
        }
    }

    #[test]
    fn only_the_same_work_has_the_same_key() {
        let job = Job { file: r"C:\b.png".into(), format: Format::WebP, goal: Goal::High, size: Size::Same, crop: None, trim: None };
        let other = Job { goal: Goal::Small, ..job.clone() };
        let all = [
            Request::Files(vec![job.clone()]),
            Request::Files(vec![other.clone()]),
            Request::Files(vec![job.clone(), other.clone()]),
            Request::Files(vec![other, job]),
            Request::Combine(vec!["a.pdf".into(), "b.pdf".into()]),
            Request::Combine(vec!["b.pdf".into(), "a.pdf".into()]),
            Request::Separate("a.pdf".into(), None),
            Request::Separate("a.pdf".into(), Some("1-3".into())),
            Request::Separate("a.pdf".into(), Some("1-2".into())),
        ];
        for (i, a) in all.iter().enumerate() {
            assert_eq!(crossed(a).unwrap().key(), a.key());
            assert!(all[..i].iter().all(|b| b.key() != a.key()), "{a:?}");
        }
    }
}
