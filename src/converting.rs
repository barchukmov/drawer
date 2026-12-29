//! Converting files, asked by the convert window and done in
//! the tray, as one task for all of them: it goes on when the window closes,
//! and its toast can cancel it.

use crate::base::messages::{to_tray, to_window, Batch, BatchNews, Conversion, Converting, ToTray, ToWindow};
use crate::convert::{self, Job};
use crate::pdf::{self, Split};
use crate::core::content::size_text;
use crate::tasks::{self, Finished, Task};
use crate::base::notices::{Button, Problem};
use crate::media;
use crate::programs;
use std::cell::Cell;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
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

/// From the search window's process. `id` is a new one each time.
pub fn ask_tray(id: u64, folder: Option<PathBuf>, r: &Request) -> Result<(), String> {
    to_tray(&ToTray::Convert(Batch { id, folder, what: r.to_message() })).or_refused("Drawer could not start converting")
}

/// In the tray: starts what's asked for.
pub fn asked(tray: HWND, asked: Batch) -> bool {
    start(tray, asked, |news| {
        to_window(&ToWindow::Converting(news));
    })
}

/// `tell` is called on the task's thread, as the window may take a while.
fn start(tray: HWND, asked: Batch, tell: impl Fn(BatchNews) + Send + 'static) -> bool {
    let Batch { id, folder, what } = asked;
    let Some(r) = Request::checked(what) else { return false };
    if folder.as_ref().is_some_and(|f| !f.is_absolute()) {
        return false;
    }
    // Each batch is one of its own, even of the same work.
    let key = if id == 0 { r.key() } else { batch_key(id) };
    if id != 0 && tasks::has(&key) {
        return false;
    }
    let title = match r {
        Request::Files(_) => "Converting",
        Request::Combine(_) => "Combining",
        Request::Separate(..) => "Splitting",
    };
    let news = News::new(id, tell);
    let place = (id != 0 && matches!(r, Request::Files(_))).then(|| Place::take(id));
    tasks::start(tray, key, title, title, move |task| {
        let end = run(&r, folder.as_deref(), place.as_ref(), task, &news);
        drop(place); // the next one can begin
        news.canceled.set(end.is_err() && task.canceled());
        end
    });
    true
}

/// In the tray: stops a batch, as its toast's Cancel does. Whether it was running.
pub fn stop(id: u64) -> bool {
    id != 0 && tasks::cancel_key(&batch_key(id))
}

fn batch_key(id: u64) -> String {
    format!("convert-batch:{id}")
}

/// Tells the window how a batch goes; one without an id has nobody to tell.
/// The end is told when this goes, so whatever happens it's told, and once.
struct News {
    id: u64,
    tell: Box<dyn Fn(BatchNews) + Send>,
    at: Cell<Option<(usize, u32)>>,
    canceled: Cell<bool>,
}

impl News {
    fn new(id: u64, tell: impl Fn(BatchNews) + Send + 'static) -> News {
        News { id, tell: Box::new(tell), at: Cell::new(None), canceled: Cell::new(false) }
    }

    fn say(&self, what: Converting) {
        if self.id != 0 {
            (self.tell)(BatchNews { id: self.id, what });
        }
    }

    /// Only forward: a PDF says 99 again after 100.
    fn at(&self, file: usize, percent: u32) {
        if self.at.get() < Some((file, percent)) {
            self.at.set(Some((file, percent)));
            self.say(Converting::At { file, percent });
        }
    }

    fn failed(&self, file: usize, why: &str) {
        self.say(Converting::Failed { file, why: why.replace('\n', ". ") });
    }
}

impl Drop for News {
    fn drop(&mut self) {
        self.say(Converting::Ended { canceled: self.canceled.get() });
    }
}

fn name(f: &Path) -> String {
    f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Says how far it is, and stops the work once Cancel is pressed. The toast
/// then says "Canceled", as for any task that fails after that.
fn pdf_progress<'a>(task: &'a Task, news: &'a News, what: &'static str, detail: String) -> impl FnMut(u32) -> ControlFlow<()> + 'a {
    let mut last = None;
    move |p| {
        if task.canceled() {
            return ControlFlow::Break(());
        }
        // Check every page, but only post when the percentage changes.
        if last != Some(p) {
            task.say(format!("{what} {p}%\n{detail}"));
            news.at(0, p);
            last = Some(p);
        }
        ControlFlow::Continue(())
    }
}

fn run(r: &Request, folder: Option<&Path>, place: Option<&Place>, task: &Task, news: &News) -> Result<Finished, Problem> {
    let (title, made) = match r {
        Request::Files(jobs) => return files(jobs, folder, place, task, news),
        Request::Combine(files) => {
            let mut progress = pdf_progress(task, news, "Combining", format!("{} PDFs", files.len()));
            ("Could not combine them".to_string(), pdf::combine(files, folder, &mut progress).map(|made| (format!("{} PDFs combined", files.len()), made)))
        }
        Request::Separate(file, pages) => {
            let mut progress = pdf_progress(task, news, "Splitting", name(file));
            let how = match pages {
                None => Ok(Split::EachPage),
                Some(text) => pdf::pages(file).and_then(|n| pdf::ranges(text, n).map(Split::Ranges).ok_or_else(|| "It has no such pages".into())),
            };
            (format!("Could not split {}", name(file)), how.and_then(|how| pdf::separate(file, &how, folder, &mut progress)).map(|made| ("PDF split".into(), made)))
        }
    };
    match made {
        Ok((text, made)) => {
            news.say(Converting::Made { file: 0, path: made.clone() });
            Ok(Finished { text: format!("{text}\n{}", name(&made)), button: Some(Button::ShowFile(made)) })
        }
        Err(e) => {
            if !task.canceled() {
                news.failed(0, &e);
            }
            Err(format!("{title}\n{e}").into())
        }
    }
}

/// After "Canceled", if some of the files were done by then.
const KEPT: &str = "The files converted before that are kept";

/// Batches of the window go one after another, as they were started: ffmpeg
/// takes the whole PC.
static LINE: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// A batch's place in the line, until it's dropped.
struct Place(u64);

impl Place {
    fn line() -> MutexGuard<'static, Vec<u64>> {
        LINE.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn take(id: u64) -> Place {
        Place::line().push(id);
        Place(id)
    }

    fn is_first(&self) -> bool {
        Place::line().first() == Some(&self.0)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        Place::line().retain(|id| *id != self.0);
    }
}

fn files(jobs: &[Job], folder: Option<&Path>, place: Option<&Place>, task: &Task, news: &News) -> Result<Finished, Problem> {
    let canceled = || task.canceled();
    while place.is_some_and(|p| !p.is_first()) {
        if canceled() {
            return Err("Canceled".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let ffmpeg = programs::FFMPEG.locate().inspect_err(|e| news.failed(0, &e.text))?;
    each_file(jobs, folder, task, news, &|job, say| {
        let info = media::probe(&job.file, &canceled)?;
        Ok(convert::convert(&ffmpeg, &info, job, folder, &canceled, &|_| {}, say)?)
    })
}

/// `convert` does one, and says how far it is.
fn each_file(jobs: &[Job], folder: Option<&Path>, task: &Task, news: &News, convert: &dyn Fn(&Job, &mut dyn FnMut(u32)) -> Result<PathBuf, Problem>) -> Result<Finished, Problem> {
    let (mut made, mut failed) = (Vec::new(), Vec::new());
    for (i, job) in jobs.iter().enumerate() {
        let what = if jobs.len() > 1 { format!("Converting {} of {}", i + 1, jobs.len()) } else { "Converting".into() };
        let say = |p: u32| {
            task.say(format!("{what}, {p}%\n{}", name(&job.file)));
            news.at(i, p);
        };
        say(0);
        let done = convert(job, &mut |p| say(p));
        if let Ok(file) = &done {
            task.cancel_hint(KEPT);
            news.say(Converting::Made { file: i, path: file.clone() });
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
                news.failed(i, &e.text);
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
        (n, None) => match folder {
            // A drive has no name of its own.
            Some(dir) => format!("{n} files converted\nThey're in {}", dir.file_name().map_or(dir.to_string_lossy(), |n| n.to_string_lossy())),
            None => format!("{n} files converted\nEach is next to its original"),
        },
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

    fn nobody() -> News {
        News::new(0, |_| {})
    }

    /// Starts a batch as the tray does; gives its news.
    fn batch(id: u64, folder: Option<PathBuf>, what: &Request) -> Receiver<Converting> {
        let (tell, told) = channel();
        let batch = Batch { id, folder, what: what.to_message() };
        assert!(start(std::ptr::null_mut(), batch, move |news| {
            assert_eq!(news.id, id);
            tell.send(news.what).unwrap();
        }));
        told
    }

    /// All of it, till nobody is there to tell more.
    fn all(told: &Receiver<Converting>) -> Vec<Converting> {
        std::iter::from_fn(|| match told.recv_timeout(LIMIT) {
            Ok(news) => Some(news),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
            Err(e) => panic!("{e}"),
        })
        .collect()
    }

    const TWO_PAGES: &str = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/MediaBox[0 0 200 100]/Count 2/Kids[3 0 R 4 0 R]>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R>>endobj\n4 0 obj<</Type/Page/Parent 2 0 R>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF";

    #[test]
    fn a_batch_tells_all_and_ends_once() {
        let (from, to) = (Folder::new("news-from"), Folder::new("news-to"));
        let pdf = from.file("a.pdf", TWO_PAGES);
        to.file("a 1.pdf", "mine");
        let one = Request::Separate(pdf.clone(), Some("1".into()));
        let news = all(&batch(9001, Some(to.0.clone()), &one));
        let path = to.0.join("a 1 2.pdf");
        assert_eq!(news[news.len() - 2..], [Converting::Made { file: 0, path }, Converting::Ended { canceled: false }]);
        let (at, rest): (Vec<_>, Vec<_>) = news.iter().partition(|n| matches!(n, Converting::At { .. }));
        assert!(rest.len() == 2 && at.windows(2).all(|w| w[0] != w[1]), "{news:?}");
        assert_eq!(std::fs::read(to.0.join("a 1.pdf")).unwrap(), b"mine");
        // Failed: at once, and in a folder that's gone.
        for (id, folder, r, why) in [(9002, None, Request::Separate(pdf, Some("7".into())), "It has no such pages"), (9003, Some(to.0.join("gone")), one, "The folder isn't there any more")] {
            let mut news = all(&batch(id, folder, &r));
            news.retain(|n| !matches!(n, Converting::At { .. }));
            assert_eq!(news, [Converting::Failed { file: 0, why: why.into() }, Converting::Ended { canceled: false }]);
        }
        assert_eq!((from.names().len(), to.names().len()), (1, 2));
        assert!(until(|| !stop(9001)) && !stop(0));
    }

    #[test]
    fn stop_ends_that_batch_and_leaves_nothing() {
        let dir = Folder::new("news-stop");
        let file = dir.file("a.mkv", "a");
        let job = Job { file, format: Format::H264, goal: Goal::Level(18), size: Size::Same, crop: None, trim: None, fps: None, sound: crate::convert::Sound::Keep, audio_rate: None };
        // It waits for its turn.
        let before = Place::take(9009);
        let told = batch(9010, None, &Request::Files(vec![job.clone()]));
        let again = Batch { id: 9010, folder: None, what: Request::Files(vec![job]).to_message() };
        assert!(!start(std::ptr::null_mut(), again, |_| panic!("told of a batch that didn't start")));
        assert!(stop(9010));
        assert_eq!(all(&told), [Converting::Ended { canceled: true }]);
        assert!(!stop(9010));
        assert_eq!(dir.names(), ["a.mkv"]);
        // The others keep their places when one before them goes.
        let (second, third) = (Place::take(9011), Place::take(9012));
        assert!(!second.is_first() && !third.is_first());
        drop(before);
        drop(second);
        while !third.is_first() {
            std::thread::sleep(Duration::from_millis(5)); // another test's batch
        }
    }

    /// What the tray makes of it.
    fn crossed(r: &Request) -> Option<Request> {
        let sent = serde_json::to_string(&ToTray::Convert(Batch { id: 0, folder: None, what: r.to_message() })).unwrap();
        let ToTray::Convert(c) = serde_json::from_str(&sent).unwrap() else { panic!() };
        Request::checked(c.what)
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
        let job = |file: &PathBuf, format, goal, size, crop, trim| Job { file: file.clone(), format, goal, size, crop, trim, fps: None, sound: crate::convert::Sound::Keep, audio_rate: None };
        let jobs = vec![
            job(&clip, Format::H264, Goal::Bytes(400_000), Size::Short(480), Some([0.25, 0., 0.5, 1.]), Some((1., 3.))),
            job(&clip, Format::WebM, Goal::Level(38), Size::Exact(320, 0), None, None),
            job(&clip, Format::Mp3, Goal::Rate(256), Size::Same, None, Some((1., 3.))),
            job(&photo, Format::WebP, Goal::Level(80), Size::Same, Some([0., 0.125, 1., 0.75]), None),
            job(&dir.join("gone.mp4"), Format::Mp3, Goal::Rate(256), Size::Same, None, None),
        ];
        let end = run(&crossed(&Request::Files(jobs)).unwrap(), None, None, &Task::alone(), &nobody()).unwrap();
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
        let ask = |r: Request| run(&crossed(&r).unwrap(), None, None, &Task::alone(), &nobody());
        let end = ask(Request::Combine(vec![pdf("b.pdf", 2), pdf("a.pdf", 1)])).unwrap();
        assert_eq!(end.text, "2 PDFs combined\nb combined.pdf");
        let whole = dir.join("b combined.pdf");
        assert_eq!(pdf::pages(&whole), Ok(3));
        println!("{} | {}", ask(Request::Separate(whole.clone(), None)).unwrap().text, ask(Request::Separate(whole.clone(), Some("1-2".into()))).unwrap().text);
        assert_eq!(std::fs::read_dir(dir.join("b combined pages")).unwrap().count(), 3);
        assert_eq!(ask(Request::Separate(whole, Some("7".into()))).err().unwrap(), "Could not split b combined.pdf\nIt has no such pages".into());
        std::fs::remove_dir_all(&dir).unwrap();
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
        let jobs: Vec<Job> = ["a.mkv", "b.mkv", "c.mkv"].map(|n| Job { file: dir.file(n, n), format: Format::H264, goal: Goal::Level(18), size: Size::Same, crop: None, trim: None, fps: None, sound: crate::convert::Sound::Keep, audio_rate: None }).into();
        dir.file("b.mp4", "mine");
        tool.hang_at(2);
        let owner = Arc::new(Owner::new());
        let (ffmpeg, job) = (tool.exe(), owner.clone());
        let (id, ended) = as_task("batch", move |task, _| {
            let video = media::Video { width: 64, height: 64, fps: 30., codec: "H.264".into(), id: "h264".into(), hdr: false, deep: false, alpha: false, rgb: false };
            let info = Info { length: 4., video: Some(video), audio: None, deep_audio: false, cover: None, tiles: false, rates: Default::default() };
            each_file(&jobs, None, task, &nobody(), &|one, say| Ok(convert::convert(&ffmpeg, &info, one, None, &|| task.canceled(), &|c| job.take(c), say)?))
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
        let job = |n: &str| Job { file: dir.file(n, n), format: Format::H264, goal: Goal::Level(18), size: Size::Same, crop: None, trim: None, fps: None, sound: crate::convert::Sound::Keep, audio_rate: None };
        for (name, jobs, end) in [("late one", vec![job("a.mkv")], Ok("a.mp4")), ("late two", vec![job("b.mkv"), job("c.mkv")], Err("Canceled"))] {
            let (_, ended) = as_task(name, move |task, cancel| {
                each_file(&jobs, None, task, &nobody(), &|job, _| {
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
        let job = Job { file: dir.file("a.mkv", "a"), format: Format::H264, goal: Goal::Level(18), size: Size::Same, crop: None, trim: None, fps: None, sound: crate::convert::Sound::Keep, audio_rate: None };
        tool.hang_at(1);
        let ffprobe = tool.exe();
        let (id, ended) = as_task("probe", move |task, _| {
            each_file(&[job], None, task, &nobody(), &|job, _| {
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
        for (what, at) in [("Combining", 0), ("Combining", 60), ("Combining", 100), ("Splitting", 0), ("Splitting", 60), ("Splitting", 100)] {
            let (files, folder) = ([a.clone(), b.clone()], dir.0.clone());
            let (_, ended) = as_task("pdf", move |task, cancel| {
                let news = nobody();
                let mut progress = pdf_progress(task, &news, what, String::new());
                let mut step = |p| {
                    if p >= at && !task.canceled() {
                        // Something is there to take back.
                        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), if p == 0 { 4 } else { 5 });
                        cancel();
                    }
                    progress(p)
                };
                let made = if what == "Combining" { pdf::combine(&files, None, &mut step) } else { pdf::separate(&files[0], &Split::EachPage, None, &mut step) };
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
        let job = Job { file: r"C:\שלום\a 'b' [1].mov".into(), format: Format::WebM, goal: Goal::Bytes(10_000_000), size: Size::Exact(1280, 720), crop: Some([0.25, 0., 0.5, 1.]), trim: Some((1.5, 9.25)), fps: Some(25.), sound: crate::convert::Sound::From(r"C:\b.wav".into()), audio_rate: Some(128) };
        let plain = Job { file: r"C:\b.png".into(), format: Format::WebP, goal: Goal::Level(92), size: Size::Same, crop: None, trim: None, fps: None, sound: crate::convert::Sound::Keep, audio_rate: None };
        for r in [Request::Files(vec![job.clone(), plain.clone()]), Request::Combine(vec!["a.pdf".into(), "b.pdf".into()]), Request::Separate("a.pdf".into(), Some("1-3, 5".into())), Request::Separate("a.pdf".into(), None)] {
            assert_eq!(crossed(&r), Some(r));
        }
        // One bad job refuses them all; `convert` tests what makes a job bad.
        let (good, mut relative) = (plain.to_json(), plain.to_json());
        relative["file"] = json!("b.png");
        for bad in [Conversion::Files(vec![]), Conversion::Files(vec![json!({ "file": "a" })]), Conversion::Files(vec![good, relative]), Conversion::Combine(vec!["a.pdf".into()]), Conversion::Separate("".into(), None)] {
            assert!(!asked(std::ptr::null_mut(), Batch { id: 0, folder: None, what: bad.clone() }), "{bad:?}");
        }
    }

    #[test]
    fn only_the_same_work_has_the_same_key() {
        let job = Job { file: r"C:\b.png".into(), format: Format::WebP, goal: Goal::Level(92), size: Size::Same, crop: None, trim: None, fps: None, sound: crate::convert::Sound::Keep, audio_rate: None };
        let other = Job { goal: Goal::Level(60), ..job.clone() };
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
