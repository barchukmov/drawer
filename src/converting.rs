//! Converting files, asked by the search window's Convert mode and done in
//! the tray, as one task for all of them: it goes on when the window closes,
//! and its toast can cancel it.

use crate::base::messages::{to_tray, Conversion, ToTray};
use crate::convert::{self, Job};
use crate::pdf::{self, Split};
use crate::core::content::size_text;
use crate::tasks::{self, Finished, Task};
use crate::base::notices::{Button, Problem};
use crate::media;
use crate::programs;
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

/// After "Canceled", if some of the files were done by then.
const KEPT: &str = "The files converted before that are kept";

fn files(jobs: &[Job], task: &Task) -> Result<Finished, Problem> {
    let ffmpeg = programs::FFMPEG.locate()?;
    let canceled = || task.canceled();
    each_file(jobs, task, &|job, say| {
        let info = media::probe(&job.file, &canceled)?;
        Ok(convert::convert(&ffmpeg, &info, job, &canceled, &|_| {}, say)?)
    })
}

/// `convert` does one, and says how far it is.
fn each_file(jobs: &[Job], task: &Task, convert: &dyn Fn(&Job, &mut dyn FnMut(u32)) -> Result<PathBuf, Problem>) -> Result<Finished, Problem> {
    let (mut made, mut failed) = (Vec::new(), Vec::new());
    for (i, job) in jobs.iter().enumerate() {
        let what = if jobs.len() > 1 { format!("Converting {} of {}", i + 1, jobs.len()) } else { "Converting".into() };
        let say = |p: u32| task.say(format!("{what}, {p}%\n{}", name(&job.file)));
        say(0);
        let done = convert(job, &mut |p| say(p));
        if done.is_ok() {
            task.cancel_hint(KEPT);
        }
        // Too late for the last file: then it's all done.
        if task.canceled() && (done.is_err() || i + 1 < jobs.len()) {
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
    use crate::media::Info;
    use crate::base::notices::TaskId;
    use crate::convert::{Format, Goal, Size};
    use crate::platform::process::fake::{until, Owner, Tool, LIMIT};
    use serde_json::json;
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::Arc;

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
        let is = |name: &str| media::probe(&dir.join(name), &|| false).unwrap();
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
            let all: Vec<String> = (0..4).map(|_| {
                let t = std::time::Instant::now();
                let mut c = std::process::Command::new(exe).arg(args).creation_flags(0x0800_0000).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn().unwrap();
                let started = t.elapsed().as_millis();
                c.wait().unwrap();
                format!("{started}/{}", t.elapsed().as_millis())
            }).collect();
            println!("{what}: {all:?} ms");
        }
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("drawer-converting-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            std::fs::write(self.0.join(name), text).unwrap();
            self.0.join(name)
        }

        fn names(&self) -> Vec<String> {
            let mut all: Vec<String> = std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            all.sort();
            all
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// As the tray does it, with the button of its toast.
    fn as_task(name: &str, work: impl FnOnce(&Task, &dyn Fn()) -> Result<Finished, Problem> + Send + 'static) -> (TaskId, Receiver<Result<String, String>>) {
        let ((tell, told), (end, ended)) = (channel(), channel());
        let id = tasks::start(std::ptr::null_mut(), format!("test {name}"), "Testing", "Testing", move |task| {
            let id = told.recv().unwrap();
            let result = work(task, &|| tasks::cancel(id));
            end.send(result.as_ref().map(|f| f.text.clone()).map_err(|e| e.text.clone())).unwrap();
            result
        });
        tell.send(id).unwrap();
        (id, ended)
    }

    #[test]
    fn cancel_ends_ffmpeg_and_keeps_what_was_done_before() {
        let dir = Folder::new("batch");
        let tool = Arc::new(Tool::new("batch", "convert::tests::fake_ffmpeg"));
        let jobs: Vec<Job> = ["a.mkv", "b.mkv", "c.mkv"].map(|n| Job { file: dir.file(n, n), format: Format::H264, goal: Goal::High, size: Size::Same, crop: None, trim: None }).into();
        dir.file("b.mp4", "mine");
        tool.hang_at(2);
        let owner = Arc::new(Owner::new());
        let (ffmpeg, job) = (tool.exe(), owner.clone());
        let (id, ended) = as_task("batch", move |task, _| {
            let video = media::Video { width: 64, height: 64, fps: 30., codec: "H.264".into(), id: "h264".into(), hdr: false, deep: false, alpha: false, rgb: false };
            let info = Info { length: 4., video: Some(video), audio: None, deep_audio: false, cover: None, tiles: false };
            each_file(&jobs, task, &|one, say| Ok(convert::convert(&ffmpeg, &info, one, &|| task.canceled(), &|c| job.take(c), say)?))
        });
        assert!(until(|| tool.hangs()));
        assert!(dir.names().iter().any(|n| n.ends_with(".part")));
        tasks::cancel(id);
        assert_eq!(ended.recv_timeout(LIMIT), Ok(Err("Canceled".into())));
        assert!(owner.all_gone(), "{:?}", owner.count());
        assert_eq!((dir.names(), tool.runs().len()), (["a.mkv", "a.mp4", "b.mkv", "b.mp4", "c.mkv"].map(String::from).into(), 2));
        assert_eq!((std::fs::read(dir.0.join("a.mp4")).unwrap().len(), std::fs::read(dir.0.join("b.mp4")).unwrap()), (100, b"mine".to_vec()));
    }

    /// The file has its name by then: it stays, and the toast leads to it.
    #[test]
    fn canceled_after_the_last_file_it_is_done() {
        let dir = Folder::new("late");
        let job = |n: &str| Job { file: dir.file(n, n), format: Format::H264, goal: Goal::High, size: Size::Same, crop: None, trim: None };
        for (name, jobs, end) in [("late one", vec![job("a.mkv")], Ok("a.mp4")), ("late two", vec![job("b.mkv"), job("c.mkv")], Err("Canceled"))] {
            let (_, ended) = as_task(name, move |task, cancel| {
                each_file(&jobs, task, &|job, _| {
                    let made = job.file.with_extension("mp4");
                    std::fs::write(&made, "made").unwrap();
                    cancel();
                    Ok(made)
                })
            });
            let says = ended.recv_timeout(LIMIT).unwrap().map(|text| text.lines().last().unwrap().to_string());
            assert_eq!(says, end.map(String::from).map_err(String::from));
        }
        assert_eq!(dir.names(), ["a.mkv", "a.mp4", "b.mkv", "b.mp4", "c.mkv"]);
    }

    #[test]
    fn cancel_ends_ffprobe_and_nothing_is_converted() {
        let dir = Folder::new("probe");
        let tool = Arc::new(Tool::new("batch-probe", "convert::tests::fake_ffmpeg"));
        let job = Job { file: dir.file("a.mkv", "a"), format: Format::H264, goal: Goal::High, size: Size::Same, crop: None, trim: None };
        tool.hang_at(1);
        let ffprobe = tool.exe();
        let (id, ended) = as_task("probe", move |task, _| {
            each_file(&[job], task, &|job, _| {
                media::probe_with(&ffprobe, &job.file, LIMIT * 2, &|| task.canceled(), &|_| {})?;
                panic!("converted")
            })
        });
        assert!(until(|| tool.hangs()));
        tasks::cancel(id);
        assert_eq!(ended.recv_timeout(LIMIT), Ok(Err("Canceled".into())));
        assert_eq!((dir.names(), tool.runs().len()), (vec!["a.mkv".to_string()], 1));
    }

    /// With pages in it, some of them written by then.
    #[test]
    fn cancel_takes_back_a_pdf() {
        let dir = Folder::new("pdf");
        let mut pdf = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/MediaBox[0 0 200 100]/Count 4/Kids[3 0 R 4 0 R 5 0 R 6 0 R]>>endobj\n".to_string();
        (3..7).for_each(|n| pdf += &format!("{n} 0 obj<</Type/Page/Parent 2 0 R>>endobj\n"));
        pdf += "trailer<</Root 1 0 R>>\n%%EOF";
        let (a, b) = (dir.file("a.pdf", &pdf), dir.file("b.pdf", &pdf));
        dir.file("a combined.pdf", "mine");
        std::fs::create_dir(dir.0.join("a pages")).unwrap();
        let before = dir.names();
        for (what, at) in [("Combining", 0), ("Combining", 60), ("Combining", 100), ("Separating", 0), ("Separating", 60), ("Separating", 100)] {
            let (files, folder) = ([a.clone(), b.clone()], dir.0.clone());
            let (_, ended) = as_task("pdf", move |task, cancel| {
                let mut progress = pdf_progress(task, what, String::new());
                let mut step = |p| {
                    if p >= at && !task.canceled() {
                        // Something is there to take back.
                        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), if p == 0 { 4 } else { 5 });
                        cancel();
                    }
                    progress(p)
                };
                let made = if what == "Combining" { pdf::combine(&files, &mut step) } else { pdf::separate(&files[0], &Split::EachPage, &mut step) };
                Ok(Finished { text: made?.display().to_string(), button: None })
            });
            assert_eq!(ended.recv_timeout(LIMIT), Ok(Err("Canceled".into())), "{what} at {at}");
            assert_eq!(dir.names(), before, "{what} at {at}");
        }
        assert_eq!(std::fs::read(dir.0.join("a combined.pdf")).unwrap(), b"mine");
        assert_eq!(std::fs::read_dir(dir.0.join("a pages")).unwrap().count(), 0);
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
