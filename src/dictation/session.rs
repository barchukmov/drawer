//! From the shortcut to the text: recording, transcribing, cleaning up and
//! pasting.
//!
//! The tray's thread only starts and stops things here, and shows how it
//! goes. The microphone has a thread of its own (`mic`), and one worker
//! thread turns recordings into text, one after another. They report through
//! [`EVENTS`] and WM_DICTATION. The paste uses the clipboard and the
//! keyboard, so it waits for its turn among the other jobs that do.

use super::mic::{self, Mic};
use super::store::{self, Entry, State, Store};
use super::{engine, wav, with};
use crate::actions::{self, Ctx};
use crate::base::{notices::{Button, Problem}, redact};
use crate::settings::{self, Settings};
use crate::ui::{self, Kind};
use crate::{cleanup, clip, keys, log, WM_DICTATION};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Hotkey ids of Esc, far from the shortcuts' own. Only while recording.
const ESC: i32 = 0xB000;
/// Esc with the shortcut's modifiers, for while they're held.
const ESC_HELD: i32 = 0xB001;
/// Looks whether the shortcut's key is still held.
pub const TIMER_HOLD: usize = 0x5560;
/// Shows what's going on again, after another job's message.
pub const TIMER_STATUS: usize = 0x5561;
/// A little more than a result stays up.
const STATUS_MS: u32 = 2500;
/// Held longer than this, the shortcut stops the recording when let go.
const HOLD_MS: u128 = 500;
/// 0.3 s of the user's, plus the tail `mic` adds.
const SHORTEST_MS: u64 = 450;

// ----------------------------------------------------------- holding ----

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hold {
    /// Down since the press, not for long yet.
    Pressed,
    /// Down long enough: letting go stops.
    Talking,
    /// Let go early (or never a key): the next press stops.
    Tapped,
}

impl Hold {
    /// The key is `down` now, `ms` after the press. Whether to stop.
    fn look(&mut self, down: bool, ms: u128) -> bool {
        match (*self, down) {
            (Hold::Talking, false) => return true,
            (Hold::Pressed, false) => *self = Hold::Tapped,
            (Hold::Pressed, true) if ms >= HOLD_MS => *self = Hold::Talking,
            _ => {}
        }
        false
    }
}

// ------------------------------------------------ on the tray's thread ----

struct Live {
    /// Which recording: news of an earlier one may still come.
    n: u32,
    mic: Mic,
    vk: u32,
    since: Instant,
    hold: Hold,
}

/// A text on its way out.
enum Out {
    Paste(Heard),
    Copy(String),
}

/// What became of a recording: the text, for the window it was meant for.
struct Heard {
    text: String,
    /// The dictation history has this text.
    saved: bool,
    target: isize,
    vk: u32,
    /// Something to say with it: that it isn't cleaned up, say.
    note: Option<Problem>,
}

enum Event {
    Hearing(u32),
    Ended(u32),
    Step(&'static str),
    Finished(Result<Heard, (Problem, Kind)>),
    /// For the clipboard: the window asked.
    Copy(String),
    /// What the window asked for failed.
    Failed(String),
}

enum Job {
    New { mic: Mic, target: isize, app: String, vk: u32 },
    Again(String),
    /// Esc: the recording is only kept.
    Cancelled { mic: Mic, app: String },
}

thread_local! {
    static LIVE: RefCell<Option<Live>> = const { RefCell::new(None) };
    static COUNT: Cell<u32> = const { Cell::new(0) };
    /// Recordings being turned into text to paste, and how far the first is.
    static IN_WORK: Cell<u32> = const { Cell::new(0) };
    static STEP: Cell<&'static str> = const { Cell::new("") };
    static OUT: RefCell<VecDeque<Out>> = const { RefCell::new(VecDeque::new()) };
}

static EVENTS: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());
/// The tray's window, for the threads.
static TRAY: AtomicIsize = AtomicIsize::new(0);
static JOBS: Mutex<Option<Sender<Job>>> = Mutex::new(None);
/// Jobs not done yet, of both kinds.
static PENDING: AtomicUsize = AtomicUsize::new(0);

fn post(e: Event) {
    EVENTS.lock().unwrap_or_else(|p| p.into_inner()).push_back(e);
    wake(TRAY.load(Ordering::Relaxed) as HWND);
}

/// The tray's window, before anything is reported to it.
pub fn listen(tray: HWND) {
    TRAY.store(tray as isize, Ordering::Relaxed);
}

/// From the store's thread: puts a text on the clipboard as soon as no job
/// is using it.
pub fn copy(text: String) {
    post(Event::Copy(text));
}

pub fn say(error: &str) {
    post(Event::Failed(error.into()));
}

fn wake(hwnd: HWND) {
    unsafe { PostMessageW(hwnd, WM_DICTATION, 0, 0) };
}

/// Recording or working, so not the moment to restart for an update.
pub fn busy() -> bool {
    LIVE.with_borrow(Option::is_some) || IN_WORK.get() > 0 || PENDING.load(Ordering::SeqCst) > 0 || OUT.with_borrow(|o| !o.is_empty())
}

pub fn toggle(ctx: &Ctx) -> Result<(), Problem> {
    listen(ctx.hwnd);
    match LIVE.take() {
        Some(live) => {
            finish(ctx.hwnd, live, ctx.target);
            Ok(())
        }
        None => start(ctx),
    }
}

fn start(ctx: &Ctx) -> Result<(), Problem> {
    let cfg = settings::get();
    engine::paths(&cfg)?; // before talking for nothing
    let n = COUNT.get() + 1;
    COUNT.set(n);
    let since = Instant::now();
    let mic = Mic::open(move |news| {
        post(match news {
            mic::News::Started => {
                log!("dictation: listening after {} ms", since.elapsed().as_millis());
                Event::Hearing(n)
            }
            mic::News::Ended => Event::Ended(n),
        })
    })?;
    // Picked in the search bar, the key is Enter and long let go.
    let hold = if ctx.vk == VK_RETURN as u32 || ctx.vk == 0 { Hold::Tapped } else { Hold::Pressed };
    LIVE.set(Some(Live { n, mic, vk: ctx.vk, since, hold }));
    unsafe {
        RegisterHotKey(ctx.hwnd, ESC, MOD_NOREPEAT, VK_ESCAPE as u32);
        if let Some(h) = shortcut().filter(|h| h.mods != 0 && hold == Hold::Pressed) {
            RegisterHotKey(ctx.hwnd, ESC_HELD, h.mods | MOD_NOREPEAT, VK_ESCAPE as u32);
        }
        if hold == Hold::Pressed {
            SetTimer(ctx.hwnd, TIMER_HOLD, 30, None);
        }
    }
    // Both models load while the user talks. Failures show when they're needed.
    std::thread::spawn(move || {
        if engine::warm(&cfg).is_err() {
            log!("dictation: could not warm up speech engine");
        }
        if cfg.dictation_clean && !cleanup::use_cloud("", &cfg) {
            if cleanup::start_server(&cfg).is_err() {
                log!("dictation: could not warm up cleanup model");
            }
        }
    });
    Ok(())
}

fn shortcut() -> Option<settings::Hotkey> {
    settings::get().shortcut_of(&actions::item_id(actions::find("dictate")?))
}

/// Every way a recording ends comes through here.
fn let_go(hwnd: HWND) {
    unsafe {
        KillTimer(hwnd, TIMER_HOLD);
        UnregisterHotKey(hwnd, ESC);
        UnregisterHotKey(hwnd, ESC_HELD);
    }
}

/// The program of a window, without ".exe".
fn app_of(window: HWND) -> String {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    let app = if pid == 0 { String::new() } else { crate::process_name(pid) };
    app.strip_suffix(".exe").or(app.strip_suffix(".EXE")).unwrap_or(&app).to_string()
}

/// Stops recording and hands it to the worker; the text is for `target`.
fn finish(hwnd: HWND, live: Live, target: HWND) {
    let_go(hwnd);
    live.mic.stop();
    let app = app_of(target);
    log!("dictation: stopped after {} ms", live.since.elapsed().as_millis());
    if IN_WORK.get() == 0 {
        STEP.set("Transcribing…");
    }
    IN_WORK.set(IN_WORK.get() + 1);
    if let Err(e) = give(Job::New { mic: live.mic, target: target as isize, app, vk: live.vk }) {
        IN_WORK.set(IN_WORK.get() - 1);
        ui::notify(&e, Kind::Error);
    }
    show_status();
    wake(hwnd); // a text that waited for the key to be let go
}

/// WM_HOTKEY of Esc. False if it's some other hotkey.
pub fn on_escape(hwnd: HWND, id: i32) -> bool {
    if id != ESC && id != ESC_HELD {
        return false;
    }
    if crate::jobs::waiting_for_user().is_some() {
        crate::jobs::cancel_wait(); // the snip is up, and is what it's meant for
        return true;
    }
    if let Some(live) = LIVE.take() {
        let_go(hwnd);
        live.mic.stop();
        log!("dictation: cancelled");
        let app = app_of(unsafe { GetForegroundWindow() });
        if give(Job::Cancelled { mic: live.mic, app }).is_err() {
            log!("dictation: could not queue canceled recording");
        }
        ui::notify("Dictation cancelled", Kind::Hint);
        settle(hwnd);
        wake(hwnd);
    }
    true
}

pub fn on_timer(hwnd: HWND, id: usize) {
    if id == TIMER_STATUS {
        unsafe { KillTimer(hwnd, TIMER_STATUS) };
        if !crate::BUSY.get() {
            show_status();
        }
        return;
    }
    let (stop, waiting) = LIVE.with_borrow_mut(|l| match l {
        Some(l) => {
            let down = unsafe { GetAsyncKeyState(l.vk as i32) } as u16 & 0x8000 != 0;
            (l.hold.look(down, l.since.elapsed().as_millis()), l.hold != Hold::Tapped)
        }
        None => (false, false),
    });
    if stop {
        if let Some(live) = LIVE.take() {
            finish(hwnd, live, unsafe { GetForegroundWindow() });
        }
    } else if !waiting {
        unsafe { KillTimer(hwnd, TIMER_HOLD) };
        wake(hwnd);
    }
}

/// What there is to say while recording or working.
fn status() -> Option<String> {
    if LIVE.with_borrow(Option::is_some) {
        return Some("Listening…".into());
    }
    (IN_WORK.get() > 0).then(|| STEP.get().to_string())
}

fn show_status() {
    if let Some(since) = LIVE.with_borrow(|l| l.as_ref().map(|l| l.since)) {
        let stop = shortcut().map_or("Dictate again".into(), settings::describe);
        return ui::listening(&format!("Listening\n{stop} to finish, Esc to cancel"), since);
    }
    if let Some(s) = status() {
        ui::progress(&s);
    }
}

/// After a result was shown, or another job's: the tray icon goes back to
/// what's going on here at once, the toast when that was read.
fn settle(hwnd: HWND) {
    match status() {
        Some(s) => {
            ui::set_busy(Some(&s));
            unsafe { SetTimer(hwnd, TIMER_STATUS, STATUS_MS, None) };
        }
        None if !crate::BUSY.get() => ui::set_busy(None),
        None => {}
    }
}

/// WM_DICTATION: news from the threads. Whether there's a text to hand out,
/// which [`deliver`] does.
pub fn on_events(hwnd: HWND) -> bool {
    loop {
        let e = EVENTS.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
        let Some(e) = e else { break };
        let is_live = |n| LIVE.with_borrow(|l| l.as_ref().is_some_and(|l| l.n == n));
        match e {
            Event::Hearing(n) if is_live(n) => show_status(),
            Event::Ended(n) if is_live(n) => {
                if let Some(live) = LIVE.take() {
                    finish(hwnd, live, unsafe { GetForegroundWindow() });
                }
            }
            Event::Hearing(_) | Event::Ended(_) => {}
            Event::Step(s) => {
                STEP.set(s);
                if !LIVE.with_borrow(Option::is_some) && !crate::BUSY.get() {
                    show_status();
                }
            }
            Event::Copy(text) => OUT.with_borrow_mut(|o| o.push_back(Out::Copy(text))),
            Event::Failed(e) => {
                ui::notify(&e, Kind::Error);
                settle(hwnd);
            }
            Event::Finished(r) => {
                IN_WORK.set(IN_WORK.get().saturating_sub(1));
                match r {
                    Ok(heard) => OUT.with_borrow_mut(|o| o.push_back(Out::Paste(heard))),
                    Err((why, kind)) => {
                        ui::notify(why, kind);
                        settle(hwnd);
                    }
                }
            }
        }
    }
    // The held shortcut would mix with Ctrl+V: after it.
    let held = LIVE.with_borrow(|l| l.as_ref().is_some_and(|l| l.hold != Hold::Tapped));
    !held && OUT.with_borrow(|o| !o.is_empty())
}

/// Another job is done with the clipboard, the keyboard and the toast.
pub fn job_ended(hwnd: HWND) {
    if OUT.with_borrow(|o| !o.is_empty()) {
        wake(hwnd);
    }
    if status().is_some() {
        settle(hwnd);
    }
}

/// Pastes and copies what's ready. An exclusive job (`exclusive` in main).
pub fn deliver(hwnd: HWND) {
    while let Some(out) = OUT.with_borrow_mut(VecDeque::pop_front) {
        let (text, kind) = match out {
            Out::Copy(text) if clip::set_text(hwnd, &text) => continue,
            Out::Copy(_) => ("Failed to copy to clipboard".into(), Kind::Error),
            Out::Paste(heard) => paste(hwnd, heard),
        };
        ui::notify(text, kind);
        if OUT.with_borrow(|o| !o.is_empty()) {
            // The program must have read this one before the next replaces it.
            crate::pump_for(settings::get().post_ms);
        }
    }
    if status().is_none() {
        ui::set_busy(None);
    }
}

/// Leaves the text on the clipboard and pastes it, if the window it's for is
/// still in front. Returns what to say.
fn paste(hwnd: HWND, h: Heard) -> (Problem, Kind) {
    let there = || h.target != 0 && unsafe { GetForegroundWindow() } as isize == h.target;
    // What's held would mix with Ctrl+V.
    let released = !there() || crate::pump_until(3000, || !keys::any_held(h.vk));
    if !clip::set_text(hwnd, &h.text) {
        return ("Failed to copy to clipboard\nCan be found in dictations".into(), Kind::Error);
    }
    crate::pump_for(30); // programs that watch the clipboard take note first
    let in_time = released && there();
    // Windows can refuse the keys, for a program run as administrator say.
    let pasted = in_time && crate::paste_to(h.target as HWND).inspect_err(|_| log!("dictation: paste failed")).is_ok();
    log!("dictation: {} characters {}, {}", h.text.chars().count(), if pasted { "pasted" } else { "copied" }, if h.saved { "saved" } else { "not saved" });
    let done = match (pasted, released) {
        (true, _) => format!("Dictated\n{}", h.text.split_whitespace().take(60).collect::<Vec<_>>().join(" ")),
        (false, true) if in_time => "Copied\nThe program didn't take it".into(),
        (false, true) => "Copied\nThe window changed meanwhile".into(),
        (false, false) => "Copied\nA key was held down".into(),
    };
    match h.note {
        Some(note) if pasted => (note, Kind::Error),
        Some(note) => (Problem { text: format!("Copied\n{}", note.text.replace('\n', ", ")), ..note }, Kind::Error),
        None => (done.into(), if pasted { Kind::Info } else { Kind::Hint }),
    }
}

// ---------------------------------------------------------- the worker ----

fn give(job: Job) -> Result<(), String> {
    let mut jobs = JOBS.lock().unwrap_or_else(|p| p.into_inner());
    if jobs.is_none() {
        let (tx, rx) = channel::<Job>();
        let spawned = std::thread::Builder::new().name("dictation".into()).spawn(move || {
            for job in rx {
                match job {
                    Job::New { mic, target, app, vk } => post(Event::Finished(new(mic, target, app, vk))),
                    Job::Again(id) => again(&id),
                    Job::Cancelled { mic, app } => cancelled(mic, app),
                }
                PENDING.fetch_sub(1, Ordering::SeqCst);
            }
        });
        spawned.map_err(|e| format!("Could not start transcribing: {e}"))?;
        *jobs = Some(tx);
    }
    PENDING.fetch_add(1, Ordering::SeqCst);
    let sent = jobs.as_ref().is_some_and(|tx| tx.send(job).is_ok());
    if !sent {
        PENDING.fetch_sub(1, Ordering::SeqCst);
        return Err("Could not start transcribing.".into());
    }
    Ok(())
}

/// On the store's thread: transcribes an entry's recording again, for the
/// window. Nothing is pasted.
pub fn start_again(s: &mut Store, id: &str) -> Result<(), String> {
    match s.get(id) {
        Some(e) if e.state == State::Working => return Err("It's being transcribed already.".into()),
        Some(_) => {}
        None => return Err("That dictation is gone.".into()),
    }
    s.update(id, |e| e.state = State::Working)?;
    give(Job::Again(id.into())).inspect_err(|e| {
        let _ = s.update(id, |x| x.state = State::Failed(redact::text(e)));
    })
}

/// The text matters more than the list, so a failure is only logged; but that
/// the list is gone, the user hears, once.
fn not_kept(e: &str) {
    static TOLD: AtomicBool = AtomicBool::new(false);
    log!("dictation: could not save recording or history");
    if e == store::LOST && !TOLD.swap(true, Ordering::Relaxed) {
        say(e);
    }
}

type Change = Box<dyn FnOnce(&mut Entry) + Send>;

/// Notes how an entry stands. Whether that's in the list now: not if there's
/// no entry, or not any more.
fn save(id: Option<&str>, f: Change) -> bool {
    let Some(id) = id.map(str::to_string) else { return false };
    with(true, move |s| s.update(&id, f)).inspect_err(|e| not_kept(e)).unwrap_or(false)
}

/// Writes the recording, then the list. Without them there's still the text.
fn keep(samples: &[i16], app: String, keep: Option<usize>, state: State) -> Option<String> {
    let ms = wav::ms(samples);
    let kept = with(false, |s| Ok((s.new_id(), s.dir().to_path_buf()))).and_then(|(id, dir)| {
        wav::write(&store::recording(&dir, &id), samples).map_err(|e| format!("Could not save the recording: {e}"))?;
        let new = id.clone();
        with(true, move |s| s.add(new, app, ms, keep, state))?;
        Ok(id)
    });
    kept.inspect_err(|e| not_kept(e)).ok()
}

const MICROPHONE: Button = Button::Windows("ms-settings:privacy-microphone");

impl From<mic::Failure> for Problem {
    fn from(failure: mic::Failure) -> Self {
        match failure {
            mic::Failure::NoDevice => Problem::new("No microphone found.", Button::Windows("ms-settings:sound")),
            mic::Failure::Driver(code) => Problem::new(format!("Could not use the microphone (error {code})."), MICROPHONE),
        }
    }
}

/// Why a recording isn't worth transcribing. The engine would make words up.
fn unheard(samples: &[i16]) -> Option<Problem> {
    if wav::ms(samples) < SHORTEST_MS {
        return Some("Too short to be a dictation".into());
    }
    if samples.iter().all(|&s| s == samples[0]) {
        return Some(Problem::new("No sound detected.", MICROPHONE));
    }
    wav::silent(samples).then(|| "Nothing was heard".into())
}

fn new(mic: Mic, target: isize, app: String, vk: u32) -> Result<Heard, (Problem, Kind)> {
    let cfg = settings::get();
    let error = |e: Problem| (e, Kind::Error);
    let (samples, end) = mic.finish().map_err(|e| error(e.into()))?;
    if let Some(why) = unheard(&samples) {
        log!("dictation: {} ms, not used", wav::ms(&samples));
        return Err((why, Kind::Hint));
    }
    let id = keep(&samples, app, cfg.dictation_limit(), State::Working);
    let id = id.as_deref();
    let raw = match hear(&samples, &cfg) {
        Ok(raw) => raw,
        Err(e) => {
            let why = redact::text(&e.to_string());
            save(id, Box::new(move |x| x.state = State::Failed(why)));
            return Err(error(if id.is_some() { e.followed_by("The recording is kept.") } else { e }));
        }
    };
    let Refined { text, failed, saved } = refine(|f| save(id, f), raw, &cfg, |step| post(Event::Step(step)));
    let note = match (failed, end) {
        (Some(e), _) => Some(e.context("Not cleaned up")),
        (None, mic::End::Gone) => Some("Microphone stopped\nStopped transcribing".into()),
        (None, mic::End::TooLong) => Some("Stopped at 10 minutes\nThe longest a dictation can be".into()),
        (None, mic::End::Stopped) => None,
    };
    Ok(Heard { text, saved, target, vk, note })
}

/// A recording given up with Esc, kept to be transcribed later if wanted.
fn cancelled(mic: Mic, app: String) {
    let Ok((samples, _)) = mic.finish().inspect_err(|_| log!("dictation: microphone failed")) else { return };
    if unheard(&samples).is_some() {
        log!("dictation: {} ms, not kept", wav::ms(&samples));
        return;
    }
    keep(&samples, app, settings::get().dictation_limit(), State::Cancelled);
}

fn hear(samples: &[i16], cfg: &Settings) -> Result<String, Problem> {
    let t = Instant::now();
    let raw = engine::transcribe(samples, cfg).inspect_err(|_| log!("dictation: transcription failed"))?;
    log!("dictation: {} ms of sound -> {} characters in {} ms", wav::ms(samples), raw.chars().count(), t.elapsed().as_millis());
    if raw.is_empty() { Err("No words were heard.".into()) } else { Ok(raw) }
}

struct Refined {
    text: String,
    /// Why it's the raw one, if it had to be.
    failed: Option<Problem>,
    /// `text` is in the list.
    saved: bool,
}

/// Cleans the text up, if that's on, and notes both in the list with `save`,
/// which tells if it did.
fn refine(save: impl Fn(Change) -> bool, raw: String, cfg: &Settings, step: impl Fn(&'static str)) -> Refined {
    let heard = raw.clone();
    if !cfg.dictation_clean {
        let saved = save(Box::new(move |x| (x.raw, x.text, x.state) = (heard, String::new(), State::Done)));
        return Refined { text: raw, failed: None, saved };
    }
    // Before cleaning up: if Drawer is closed meanwhile, this is there.
    let raw_saved = save(Box::new(move |x| (x.raw, x.text) = (heard, String::new())));
    match clean(&raw, cfg, step) {
        Ok(text) => {
            let clean = text.clone();
            let saved = save(Box::new(move |x| (x.text, x.state) = (clean, State::Done)));
            Refined { text, failed: None, saved }
        }
        Err(e) => {
            let why = redact::text(&format!("Not cleaned up: {e}"));
            save(Box::new(move |x| x.state = State::Failed(why)));
            Refined { text: raw, failed: Some(e), saved: raw_saved }
        }
    }
}

fn clean(raw: &str, cfg: &Settings, step: impl Fn(&'static str)) -> Result<String, Problem> {
    let t = Instant::now();
    let cloud = cleanup::use_cloud(raw, cfg);
    let r = if cloud {
        step("Cleaning up (cloud)…");
        cleanup::cloud(raw, cfg)
    } else {
        step("Cleaning up…");
        let ready = if cleanup::healthy(cfg) { Ok(()) } else { cleanup::start_server(cfg) };
        ready.and_then(|()| cleanup::local(raw, cfg))
    };
    let r = r.map(|s| s.trim().to_string()).and_then(|s| if s.is_empty() { Err("the clean-up returned nothing".into()) } else { Ok(s) });
    let how = if cloud { "cloud" } else { "local" };
    match &r {
        Ok(s) => log!("dictation: cleanup ({how}) {} -> {} characters in {} ms", raw.chars().count(), s.chars().count(), t.elapsed().as_millis()),
        Err(_) => log!("dictation: cleanup ({how}) failed after {} ms", t.elapsed().as_millis()),
    }
    r
}

fn again(id: &str) {
    let cfg = settings::get();
    match wav::read(&store::recording(&store::dir(), id)).map_err(Problem::from).and_then(|s| hear(&s, &cfg)) {
        Ok(raw) => {
            refine(|f| save(Some(id), f), raw, &cfg, |_| {});
        }
        // What it had before stays.
        Err(e) => {
            save(Some(id), Box::new(move |x| x.state = State::Failed(redact::text(&e.to_string()))));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::wav::tests::tone;
    use super::*;

    #[test]
    fn a_tap_toggles_and_a_hold_talks() {
        let run = |looks: &[(bool, u128)]| {
            let mut h = Hold::Pressed;
            let stopped = looks.iter().position(|&(down, ms)| h.look(down, ms));
            (stopped, h)
        };
        assert_eq!(run(&[(true, 30), (false, 200), (false, 900)]), (None, Hold::Tapped));
        // down again later isn't a hold: the shortcut itself stops it
        assert_eq!(run(&[(false, 100), (true, 800), (false, 1500)]), (None, Hold::Tapped));
        assert_eq!(run(&[(true, 30), (true, 499), (true, 510), (true, 4000), (false, 4030)]), (Some(4), Hold::Talking));
        // let go early, but looked at late: a tap
        assert_eq!(run(&[(true, 30), (false, 900)]), (None, Hold::Tapped));
    }

    #[test]
    fn microphone_errors_retain_their_action_and_plain_text_guidance() {
        let missing = Problem::from(mic::Failure::NoDevice);
        assert_eq!(missing.button, Some(Button::Windows("ms-settings:sound")));
        assert!(missing.to_string().contains("Windows Settings → Sound"));
        let driver = Problem::from(mic::Failure::Driver(4)).followed_by("The recording is kept.");
        assert_eq!(driver.button, Some(MICROPHONE));
        assert!(driver.to_string().contains("Windows Settings → Microphone"));
    }

    #[test]
    fn nothing_heard_is_not_transcribed() {
        assert_eq!(unheard(&[]), Some("Too short to be a dictation".into()));
        assert_eq!(unheard(&tone(400, 5000.)), Some("Too short to be a dictation".into()));
        assert_eq!(unheard(&vec![0; 32_000]).unwrap().button, Some(MICROPHONE));
        assert_eq!(unheard(&tone(2000, 15.)), Some("Nothing was heard".into()));
        assert_eq!(unheard(&tone(600, 500.)), None);
    }

    #[test]
    fn without_cleanup_the_raw_text_is_used() {
        let mut cfg = Settings::default();
        cfg.dictation_clean = false;
        let r = refine(|_| true, "um hi".into(), &cfg, |_| panic!());
        assert_eq!((r.text.as_str(), r.failed), ("um hi", None));
        // no key for the cloud: raw, and it says why
        cfg.dictation_clean = true;
        cfg.engine = settings::Engine::Cloud;
        let r = refine(|_| true, "um hi".into(), &cfg, |_| {});
        assert_eq!(r.text, "um hi");
        let error = r.failed.unwrap().context("Not cleaned up");
        assert_eq!(error.button, Some(Button::Settings(crate::base::messages::Page::Refinement)));
        assert!(error.to_string().contains("Settings → Text refinement"));
    }

    #[test]
    fn a_text_says_whether_it_was_saved() {
        let mut cfg = Settings::default();
        cfg.dictation_clean = false;
        let entry = RefCell::new(Entry::default());
        let save_it = |f: Change| {
            f(&mut entry.borrow_mut());
            true
        };
        assert!(refine(save_it, "um hi".into(), &cfg, |_| {}).saved);
        assert_eq!((entry.borrow().raw.as_str(), &entry.borrow().state), ("um hi", &State::Done));
        assert!(!refine(|_| false, "um hi".into(), &cfg, |_| {}).saved);
        // The clean-up fails, so the raw text is the one used: whether that
        // was saved counts, not whether the failure was.
        cfg.dictation_clean = true;
        cfg.engine = settings::Engine::Cloud;
        for raw_saved in [true, false] {
            let n = Cell::new(0);
            let save_one = |_: Change| {
                n.set(n.get() + 1);
                (n.get() == 1) == raw_saved
            };
            assert_eq!(refine(save_one, "um hi".into(), &cfg, |_| {}).saved, raw_saved);
            assert_eq!(n.get(), 2);
        }
        // A recording that couldn't be added has no entry to be saved in.
        assert!(!save(None, Box::new(|_| panic!())));
    }
}
