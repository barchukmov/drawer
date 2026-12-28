//! From the shortcut to the text: recording, transcribing, cleaning up and
//! pasting.
//!
//! The tray's thread only starts and stops things here, and shows how it
//! goes. The microphone has a thread of its own (`mic`), and one worker
//! thread turns recordings into text, one after another. They report through
//! [`EVENTS`] and WM_DICTATION. The text goes out as every result does
//! (`core::delivery`), and waits for its turn among the other jobs that use
//! the clipboard and the keyboard.

use super::mic::{self, Mic};
use super::store::{self, Dictations, Entry, State, Store};
use super::{engine, wav, HISTORY};
use crate::actions::{self, Ctx};
use crate::base::{messages::WM_DICTATION, notices::{Button, Problem}, redact};
use crate::collections::{self, Policy as _, Refusal};
use crate::core::content::{Content, Origin};
use crate::core::delivery::{self, Baseline, Outcome, Record, Request, Target, To, Why};
use crate::core::steps;
use crate::core::text::{Cancel, Change, Stage, StepContext, TextStep};
use crate::platform::window::process_name;
use crate::settings::{self, Settings};
use crate::ui::{self, Kind};
use crate::{cleanup, log};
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
    Copy(Picked),
}

/// A text the user picked in the window.
pub struct Picked {
    pub text: String,
    /// The dictation history has it.
    pub saved: bool,
    /// The user's last copy as they asked.
    pub since: Baseline,
}

/// What became of a recording: the text, for the window it was meant for.
struct Heard {
    text: String,
    /// The dictation history has this text.
    saved: bool,
    target: Target,
    /// The user's last copy as they stopped talking.
    since: Baseline,
    /// Something to say with it: that it isn't cleaned up, say.
    note: Option<Problem>,
}

enum Event {
    Hearing(u32),
    Ended(u32),
    Step(&'static str),
    Finished(Result<Heard, (Problem, Kind)>),
    /// For the clipboard: the window asked.
    Copy(Picked),
    /// What the window asked for failed.
    Failed(String),
}

enum Job {
    New { mic: Mic, target: Target, app: String, since: Baseline },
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
pub fn copy(picked: Picked) {
    post(Event::Copy(picked));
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
    settings::get().shortcut_of(actions::DICTATE)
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
    let app = if pid == 0 { String::new() } else { process_name(pid) };
    app.strip_suffix(".exe").or(app.strip_suffix(".EXE")).unwrap_or(&app).to_string()
}

/// Stops recording and hands it to the worker; the text is for `target`.
fn finish(hwnd: HWND, live: Live, target: HWND) {
    let since = Baseline::now();
    let_go(hwnd);
    live.mic.stop();
    let app = app_of(target);
    log!("dictation: stopped after {} ms", live.since.elapsed().as_millis());
    if IN_WORK.get() == 0 {
        STEP.set("Transcribing…");
    }
    IN_WORK.set(IN_WORK.get() + 1);
    if let Err(e) = give(Job::New { mic: live.mic, target: Target { window: target as isize, key: live.vk }, app, since }) {
        IN_WORK.set(IN_WORK.get() - 1);
        ui::notify(&e, Kind::Error);
    }
    show_status();
    wake(hwnd); // a text that waited for the key to be let go
}

/// Whether a WM_HOTKEY is the Esc of a recording ([`on_escape`]).
pub fn is_escape(id: i32) -> bool {
    id == ESC || id == ESC_HELD
}

/// Gives the recording up. `busy`, here and below: another job is running, so
/// the toast and the tray icon are its own.
pub fn on_escape(hwnd: HWND, busy: bool) {
    if let Some(live) = LIVE.take() {
        let_go(hwnd);
        live.mic.stop();
        log!("dictation: cancelled");
        let app = app_of(unsafe { GetForegroundWindow() });
        if give(Job::Cancelled { mic: live.mic, app }).is_err() {
            log!("dictation: could not queue canceled recording");
        }
        ui::notify("Dictation cancelled", Kind::Hint);
        settle(hwnd, busy);
        wake(hwnd);
    }
}

pub fn on_timer(hwnd: HWND, id: usize, busy: bool) {
    if id == TIMER_STATUS {
        unsafe { KillTimer(hwnd, TIMER_STATUS) };
        if !busy {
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
fn settle(hwnd: HWND, busy: bool) {
    match status() {
        Some(s) => {
            ui::set_busy(Some(&s));
            unsafe { SetTimer(hwnd, TIMER_STATUS, STATUS_MS, None) };
        }
        None if !busy => ui::set_busy(None),
        None => {}
    }
}

/// WM_DICTATION: news from the threads. Whether there's a text to hand out,
/// which [`deliver`] does.
pub fn on_events(hwnd: HWND, busy: bool) -> bool {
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
                if !LIVE.with_borrow(Option::is_some) && !busy {
                    show_status();
                }
            }
            Event::Copy(picked) => OUT.with_borrow_mut(|o| o.push_back(Out::Copy(picked))),
            Event::Failed(e) => {
                ui::notify(&e, Kind::Error);
                settle(hwnd, busy);
            }
            Event::Finished(r) => {
                IN_WORK.set(IN_WORK.get().saturating_sub(1));
                match r {
                    Ok(heard) => OUT.with_borrow_mut(|o| o.push_back(Out::Paste(heard))),
                    Err((why, kind)) => {
                        ui::notify(why, kind);
                        settle(hwnd, busy);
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
    interrupted(hwnd, false);
}

/// Something that isn't about dictating was told: that we're listening, or
/// working, shows again once that was read.
pub fn interrupted(hwnd: HWND, busy: bool) {
    if status().is_some() {
        settle(hwnd, busy);
    }
}

/// As the tray begins to quit: the microphone and the keys are let go.
pub fn quit(hwnd: HWND) {
    if let Some(live) = LIVE.take() {
        let_go(hwnd);
        live.mic.stop();
    }
}

/// As after a tap on the shortcut, without a microphone.
#[cfg(test)]
pub(crate) fn pretend_to_listen() {
    LIVE.set(Some(Live { n: 0, mic: Mic::fake(), vk: 0, since: Instant::now(), hold: Hold::Tapped }));
    show_status();
}

/// Pastes and copies what's ready. An exclusive job (`tray::exclusive`).
pub fn deliver(hwnd: HWND) {
    while let Some(out) = OUT.with_borrow_mut(VecDeque::pop_front) {
        let said = match out {
            Out::Copy(picked) => copy_out(hwnd, picked),
            Out::Paste(heard) => Some(paste(hwnd, heard)),
        };
        if let Some((text, kind)) = said {
            ui::notify(text, kind);
        }
    }
    if status().is_none() {
        ui::set_busy(None);
    }
}

/// `saved`: this text is in the dictation history. Then it's there, and not in
/// the clipboard's as well. If it couldn't be saved, that has the only one.
fn request(text: String, saved: bool, to: To, since: Baseline) -> Request {
    let history = if saved { Record::Kept } else { Record::History };
    Request { what: "Dictation", content: Content::plain(text, Origin::Dictation), to, since, history }
}

/// What the user picked in the window. Returns what to say, if it isn't on the
/// clipboard now.
fn copy_out(hwnd: HWND, Picked { text, saved, since }: Picked) -> Option<(Problem, Kind)> {
    let outcome = delivery::deliver(hwnd, request(text, saved, To::Pick, since));
    (outcome != Outcome::Copied(Why::CopyRequested)).then(|| outcome.notice(""))
}

/// Pastes the text and leaves it on the clipboard. Returns what to say.
fn paste(hwnd: HWND, h: Heard) -> (Problem, Kind) {
    let done = format!("Dictated\n{}", h.text.split_whitespace().take(60).collect::<Vec<_>>().join(" "));
    log!("dictation: {} characters, {}", h.text.chars().count(), if h.saved { "saved" } else { "not saved" });
    let outcome = delivery::deliver(hwnd, request(h.text, h.saved, To::Replace(h.target), h.since));
    let as_asked = matches!(outcome, Outcome::Pasted { .. });
    let (went, kind) = outcome.notice(done);
    let Some(note) = h.note else { return (went, kind) };
    let said = if as_asked {
        note
    } else if went.button.is_some() {
        // One button only: the note's own becomes words.
        Problem { text: format!("{}. {}", went.text, note.to_string().replace('\n', ", ")), ..went }
    } else {
        Problem { text: format!("{}. {}", went.text, note.text.replace('\n', ", ")), ..note }
    };
    (said, Kind::Error)
}

// ---------------------------------------------------------- the worker ----

fn give(job: Job) -> Result<(), String> {
    let mut jobs = JOBS.lock().unwrap_or_else(|p| p.into_inner());
    if jobs.is_none() {
        let (tx, rx) = channel::<Job>();
        let spawned = std::thread::Builder::new().name("dictation".into()).spawn(move || {
            for job in rx {
                match job {
                    Job::New { mic, target, app, since } => post(Event::Finished(new(mic, target, app, since))),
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
pub fn start_again(s: &mut Store, id: &str) -> collections::Change<()> {
    let marked = s.again(id);
    if !marked.outcome.saved() {
        return marked;
    }
    let Err(e) = give(Job::Again(id.into())) else { return marked };
    let why = redact::text(&e);
    if let Some(why) = s.update(id, |x| x.state = State::Failed(why)).outcome.problem() {
        not_kept(why);
    }
    collections::Change { outcome: collections::Outcome::Partial((), e.into()), refresh: true }
}

/// The text matters more than the list, so a failure is only logged; but that
/// the list is gone, the user hears, once.
fn not_kept(why: &Refusal) {
    static TOLD: AtomicBool = AtomicBool::new(false);
    log!("dictation: could not save recording or history: {why:?}");
    if matches!(why, Refusal::Lost) && !TOLD.swap(true, Ordering::Relaxed) {
        say(&Dictations::says(why));
    }
}

type Edit = Box<dyn FnOnce(&mut Entry) + Send>;

/// Notes how an entry stands. Whether that's in the list now: not if there's
/// no entry, or not any more.
fn save(id: Option<&str>, f: Edit) -> bool {
    let Some(id) = id.map(str::to_string) else { return false };
    match HISTORY.worker().and_then(|w| w.change(move |s| s.update(&id, f)).wait().whole()) {
        Ok(()) => true,
        Err(Refusal::Missing) => false,
        Err(why) => {
            not_kept(&why);
            false
        }
    }
}

/// Writes the recording, then the list. Without them there's still the text.
fn keep(samples: &[i16], app: String, keep: Option<usize>, state: State) -> Option<String> {
    let kept = HISTORY.worker().and_then(|w| {
        let (id, dir) = w.read(|s| Ok((s.new_id(), s.dir().to_path_buf()))).wait().whole()?;
        wav::write(&store::recording(&dir, &id), samples).map_err(Refusal::File)?;
        let new = Entry::new(id.clone(), app, wav::ms(samples), state);
        w.change(move |s| s.recorded(new, keep)).wait().whole()?;
        Ok(id)
    });
    kept.inspect_err(not_kept).ok()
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

fn new(mic: Mic, target: Target, app: String, since: Baseline) -> Result<Heard, (Problem, Kind)> {
    let cfg = settings::get();
    let error = |e: Problem| (e, Kind::Error);
    let (samples, end) = mic.finish().map_err(|e| error(e.into()))?;
    if let Some(why) = unheard(&samples) {
        log!("dictation: {} ms, not used", wav::ms(&samples));
        return Err((why, Kind::Hint));
    }
    let id = keep(&samples, app, cfg.dictation_limit(), State::Working);
    let id = id.as_deref();
    let refined = transcribe(|f| save(id, f), || hear(&samples, &cfg), cleaner(&cfg), |stage| post(Event::Step(stage.says())));
    let Refined { text, failed, saved } = refined.map_err(|e| error(if id.is_some() { e.followed_by("The recording is kept.") } else { e }))?;
    let note = match (failed, end) {
        (Some(e), _) => Some(e.context("Not cleaned up")),
        (None, mic::End::Gone) => Some("Microphone stopped\nStopped transcribing".into()),
        (None, mic::End::TooLong) => Some("Stopped at 10 minutes\nThe longest a dictation can be".into()),
        (None, mic::End::Stopped) => None,
    };
    Ok(Heard { text, saved, target, since, note })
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

/// The step dictations go through, if they do.
fn cleaner(cfg: &Settings) -> Option<&'static TextStep> {
    cfg.dictation_clean.then(steps::clean_up)
}

/// From a recording to its text, noting in the list with `save` how it goes,
/// which tells if it did. What an entry had before (it's transcribed again)
/// stays until there's something whole to take its place.
fn transcribe(save: impl Fn(Edit) -> bool, hear: impl FnOnce() -> Result<String, Problem>, step: Option<&TextStep>, say: impl Fn(Stage)) -> Result<Refined, Problem> {
    match hear() {
        Ok(raw) => Ok(refine(save, raw, step, say)),
        Err(e) => {
            let why = redact::text(&e.to_string());
            save(Box::new(move |x| x.state = State::Failed(why)));
            Err(e)
        }
    }
}

/// Cleans the text up, if there's a step for that.
fn refine(save: impl Fn(Edit) -> bool, raw: String, step: Option<&TextStep>, say: impl Fn(Stage)) -> Refined {
    let heard = raw.clone();
    let Some(step) = step else {
        let saved = save(Box::new(move |x| (x.raw, x.text, x.state) = (heard, String::new(), State::Done)));
        return Refined { text: raw, failed: None, saved };
    };
    // Before cleaning up: if Drawer is closed meanwhile, this is there.
    let raw_saved = save(Box::new(move |x| {
        if x.raw.is_empty() && x.text.is_empty() {
            x.raw = heard;
        }
    }));
    let heard = raw.clone();
    match (step.run)(&raw, &StepContext { progress: &say, cancel: &Cancel::default(), keyboard: None }) {
        Ok(change) => {
            let text = match change {
                Change::Unchanged => raw,
                Change::Changed(text) => text,
            };
            let clean = text.clone();
            let saved = save(Box::new(move |x| (x.raw, x.text, x.state) = (heard, clean, State::Done)));
            Refined { text, failed: None, saved }
        }
        Err(e) => {
            let why = redact::text(&format!("Not cleaned up: {e}"));
            save(Box::new(move |x| {
                let old = !x.text.is_empty() || !x.raw.is_empty() && x.raw != heard;
                x.state = State::Failed(if old { format!("The old text was kept. {why}") } else { why });
            }));
            Refined { text: raw, failed: Some(e), saved: raw_saved }
        }
    }
}

fn again(id: &str) {
    let cfg = settings::get();
    let hear = || wav::read(&store::recording(&store::dir(), id)).map_err(Problem::from).and_then(|s| hear(&s, &cfg));
    if transcribe(|f| save(Some(id), f), hear, cleaner(&cfg), |_| {}).is_err() {
        log!("dictation: could not transcribe again");
    }
}

/// A dictation ends with this text pasted, which its list has if `saved`.
#[cfg(test)]
pub(crate) fn pasted(text: &str, saved: bool) {
    paste(crate::platform::fake::TRAY, Heard { text: text.into(), saved, target: tests::THERE, since: Baseline::now(), note: None });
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

    use crate::clip;
    use crate::core::held;
    use crate::core::steps::tests::{cleans_to, cut_off, CUT_OFF};
    use crate::platform::fake::{self, EDITOR, OTHER, TRAY};

    pub(super) const THERE: Target = Target { window: 20, key: 0 }; // EDITOR

    /// An entry, and how it stood after each time it was written.
    struct Noted(RefCell<Vec<Entry>>);

    impl Noted {
        fn new(e: Entry) -> Noted {
            Noted(RefCell::new(vec![e]))
        }

        fn save(&self, f: Edit) -> bool {
            let mut e = self.0.borrow().last().unwrap().clone();
            f(&mut e);
            self.0.borrow_mut().push(e);
            true
        }

        /// The raw text, the clean one and the state, each time.
        fn all(&self) -> Vec<(String, String, State)> {
            self.0.borrow()[1..].iter().map(|e| (e.raw.clone(), e.text.clone(), e.state.clone())).collect()
        }
    }

    fn entry(raw: &str, text: &str, state: State) -> Entry {
        Entry { raw: raw.into(), text: text.into(), state, ..Entry::default() }
    }

    fn noted(raw: &str, text: &str, state: State) -> (String, String, State) {
        (raw.into(), text.into(), state)
    }

    /// From what the engine hears to the window it's for.
    fn dictate(heard: &str, step: Option<&TextStep>, since: Baseline) -> (Noted, (Problem, Kind)) {
        let list = Noted::new(entry("", "", State::Working));
        let r = transcribe(|f| list.save(f), || Ok(heard.into()), step, |_| {}).unwrap();
        assert!(r.saved);
        let note = r.failed.map(|e| e.context("Not cleaned up"));
        (list, paste(TRAY, Heard { text: r.text, saved: r.saved, target: THERE, since, note }))
    }

    #[test]
    fn a_dictation_is_saved_raw_then_clean_and_pasted_once() {
        for (step, text) in [(cleans_to("Hi."), "Hi."), (cleans_to("um hi"), "um hi")] {
            let before = fake::pasted().len();
            let (list, (notice, kind)) = dictate("um hi", Some(&step), Baseline::now());
            assert_eq!(list.all(), [noted("um hi", "", State::Working), noted("um hi", text, State::Done)]);
            assert_eq!((notice.text, kind), (format!("Dictated\n{text}"), Kind::Info));
            assert_eq!((&fake::pasted()[before..], fake::text().as_deref()), (&[Some(text.to_string())][..], Some(text)));
        }
        assert!(!held::any());
    }

    #[test]
    fn a_dictation_that_cannot_be_cleaned_goes_out_raw() {
        let (list, (notice, kind)) = dictate("um hi", Some(&cut_off()), Baseline::now());
        assert_eq!(list.all(), [noted("um hi", "", State::Working), noted("um hi", "", State::Failed(format!("Not cleaned up: {CUT_OFF}")))]);
        assert_eq!((notice.text, kind), (format!("Not cleaned up: {CUT_OFF}"), Kind::Error));
        assert_eq!((fake::pasted(), fake::text().as_deref()), (vec![Some("um hi".into())], Some("um hi")));
    }

    #[test]
    fn without_a_clean_up_the_raw_text_goes_out() {
        let (list, (notice, _)) = dictate("um hi", None, Baseline::now());
        assert_eq!(list.all(), [noted("um hi", "", State::Done)]);
        assert_eq!((notice.text.as_str(), fake::pasted()), ("Dictated\num hi", vec![Some("um hi".into())]));
    }

    #[test]
    fn what_the_user_copied_after_talking_stays() {
        let since = Baseline::now();
        fake::copies(OTHER, "newer");
        dictate("um hi", None, since);
        assert_eq!((fake::pasted(), fake::text().as_deref()), (vec![Some("um hi".into())], Some("newer")));
        // Nor can it be pasted: it waits for its button, whatever else there
        // is to say.
        fake::set_front(OTHER);
        let (_, (notice, kind)) = dictate("um hi", Some(&cut_off()), since);
        assert_eq!((notice.text, kind), (format!("Ready to copy\nThe window changed meanwhile. Not cleaned up: {CUT_OFF}"), Kind::Error));
        assert_eq!((fake::pasted().len(), fake::text().as_deref()), (1, Some("newer")));
        let Some(Button::CopyHeld(id)) = notice.button else { panic!() };
        assert_eq!(held::copy(TRAY, id, Baseline::now()), Ok("Dictation"));
        assert_eq!(fake::text().as_deref(), Some("um hi"));
    }

    #[test]
    fn a_note_goes_with_a_copy_and_keeps_its_button() {
        fake::set_front(OTHER);
        let note = Problem::new("Not cleaned up: No key.", Button::Settings(crate::base::messages::Page::Refinement));
        let heard = || Heard { text: "um hi".into(), saved: true, target: THERE, since: Baseline::now(), note: Some(note.clone()) };
        let (notice, _) = paste(TRAY, heard());
        assert_eq!((notice.text.as_str(), notice.button), ("Copied\nThe window changed meanwhile. Not cleaned up: No key.", note.button.clone()));
        fake::set_front(EDITOR);
        assert_eq!(paste(TRAY, heard()).0, note);
    }

    #[test]
    fn picked_in_the_window_it_is_only_copied() {
        let since = Baseline::now();
        let pick = |saved| copy_out(TRAY, Picked { text: "um hi".into(), saved, since });
        assert_eq!(pick(false), None);
        assert_eq!((fake::text().as_deref(), fake::pressed(b'V' as u16)), (Some("um hi"), 0));
        assert!(clip::restored() != clip::seq()); // for the history, too
        fake::copies(OTHER, "newer");
        assert!(pick(true).is_some());
        assert_eq!(fake::text().as_deref(), Some("newer"));
    }

    // Once in the histories: as a dictation if that's saved, else as a copy.

    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    type Copies = crate::clipboard::store::Store;

    /// Both lists, in folders of the test's.
    fn histories(name: &str) -> (Temp, Copies, Store) {
        let t = Temp(std::env::temp_dir().join(format!("drawer-test-once-{name}-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&t.0);
        let copies = Copies::open(t.0.join("clipboard"), crate::clipboard::store::Copies).unwrap();
        let dictations = Store::open(t.0.join("dictation"), Dictations).unwrap();
        (t, copies, dictations)
    }

    /// What the clipboard history has once it noticed what's there now, which
    /// `OTHER` put there if Drawer didn't.
    fn noticed(copies: &mut Copies) -> Vec<(String, Origin)> {
        crate::clipboard::notice(copies, "Zed");
        copies.entries().iter().map(|e| (e.content.text().unwrap().unwrap().into_owned(), e.content.origin.clone())).collect()
    }

    fn zed(text: &str) -> (String, Origin) {
        (text.into(), Origin::App("Zed".into()))
    }

    fn unsaved(text: &str) -> (String, Origin) {
        (text.into(), Origin::Dictation)
    }

    #[test]
    fn a_saved_dictation_is_no_copy_and_one_that_was_not_is() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let steps: [(fn() -> Option<TextStep>, &str); 3] = [(|| Some(cleans_to("Hi.")), "Hi."), (|| Some(cut_off()), "um hi"), (|| None, "um hi")];
        for (n, (step, text)) in steps.into_iter().enumerate() {
            for saved in [true, false] {
                let (t, mut copies, mut dictations) = histories(&format!("pasted-{n}-{saved}"));
                // The user copied the same before, and that stays as it is.
                fake::copies(OTHER, text);
                assert_eq!(noticed(&mut copies), [zed(text)]);
                let before = copies.entries().to_vec();
                let id = dictations.new_id();
                dictations.recorded(Entry::new(id.clone(), "Zed".into(), 1, State::Working), None).outcome.whole().unwrap();
                let list = t.0.join("dictation").join("history.jsonl");
                let held = (!saved).then(|| std::fs::File::options().read(true).share_mode(1).open(list).unwrap());
                let dictations = RefCell::new(dictations);
                let save = |f| dictations.borrow_mut().update(&id, f).outcome.whole().is_ok();
                let r = transcribe(save, || Ok("um hi".into()), step().as_ref(), |_| {}).unwrap();
                assert_eq!((r.text.as_str(), r.saved), (text, saved));
                paste(TRAY, Heard { text: r.text, saved: r.saved, target: THERE, since: Baseline::now(), note: None });
                assert_eq!(fake::text().as_deref(), Some(text));
                assert_eq!(noticed(&mut copies), [if saved { zed(text) } else { unsaved(text) }]);
                assert_eq!(copies.entries() == before, saved);
                drop(held);
            }
        }
    }

    #[test]
    fn a_recording_that_could_not_be_saved_leaves_its_text_as_a_copy() {
        let (_t, mut copies, _) = histories("no-entry");
        let r = refine(|f| save(None, f), "um hi".into(), Some(&cleans_to("Hi.")), |_| {});
        paste(TRAY, Heard { text: r.text, saved: r.saved, target: THERE, since: Baseline::now(), note: None });
        assert_eq!(noticed(&mut copies), [unsaved("Hi.")]);
    }

    /// It goes by who put it there, never by what it says.
    #[test]
    fn the_same_text_copied_in_another_program_is_a_copy() {
        let (_t, mut copies, _) = histories("same-text");
        dictate("um hi", None, Baseline::now());
        assert_eq!(noticed(&mut copies), []);
        fake::copies(OTHER, "um hi");
        assert_eq!(noticed(&mut copies), [zed("um hi")]);
        // Also right before it: what's there as the history looks is ours.
        fake::copies(OTHER, "other");
        dictate("um hi", None, Baseline::now());
        assert_eq!(noticed(&mut copies), [zed("um hi")]);
        // Put back after a paste, the user's copy is theirs again.
        let since = Baseline::now();
        fake::copies(OTHER, "newer");
        dictate("um hi", None, since);
        assert_eq!(noticed(&mut copies)[0].0, "newer");
    }

    #[test]
    fn picked_or_held_it_is_decided_as_it_was_saved() {
        for saved in [true, false] {
            let (_t, mut copies, _) = histories(&format!("picked-{saved}"));
            let expected = |text| if saved { vec![] } else { vec![unsaved(text)] };
            let pick = |text: &str, since| copy_out(TRAY, Picked { text: text.into(), saved, since });
            assert_eq!(pick("one", Baseline::now()), None);
            assert_eq!(noticed(&mut copies), expected("one"));
            copies.clear().outcome.whole().unwrap();

            // Each had to wait for its button, a pasted one for another window.
            let since = Baseline::now();
            fake::copies(OTHER, "newer");
            let (picked, _) = pick("two", since).unwrap();
            fake::set_front(OTHER);
            let (pasted, _) = paste(TRAY, Heard { text: "three".into(), saved, target: THERE, since, note: None });
            for (notice, text) in [(picked, "two"), (pasted, "three")] {
                let Some(Button::CopyHeld(id)) = notice.button else { panic!() };
                held::copy(TRAY, id, Baseline::now()).unwrap();
                assert_eq!(fake::text().as_deref(), Some(text));
                assert_eq!(noticed(&mut copies), expected(text));
                copies.clear().outcome.whole().unwrap();
            }
        }
    }

    /// Old text is only replaced by new text that's final.
    #[test]
    fn a_failed_transcribe_again_keeps_the_old_text() {
        for (raw, text) in [("old raw", "Old."), ("old raw", "")] {
            let start = || Noted::new(entry(raw, text, State::Working));
            let list = start();
            assert!(transcribe(|f| list.save(f), || Err("No words were heard.".into()), Some(steps::clean_up()), |_| {}).is_err());
            assert_eq!(list.all(), [noted(raw, text, State::Failed("No words were heard.".into()))]);

            let list = start();
            transcribe(|f| list.save(f), || Ok("new raw".into()), Some(&cut_off()), |_| {}).unwrap();
            assert_eq!(list.all(), [noted(raw, text, State::Working), noted(raw, text, State::Failed(format!("The old text was kept. Not cleaned up: {CUT_OFF}")))]);

            let list = start();
            transcribe(|f| list.save(f), || Ok("new raw".into()), Some(&cleans_to("New.")), |_| {}).unwrap();
            assert_eq!(list.all(), [noted(raw, text, State::Working), noted("new raw", "New.", State::Done)]);

            let list = start();
            transcribe(|f| list.save(f), || Ok("new raw".into()), None, |_| {}).unwrap();
            assert_eq!(list.all(), [noted("new raw", "", State::Done)]);
        }
        // Nothing of it reaches the clipboard.
        assert_eq!((fake::on_clipboard(), fake::pasted()), (vec![], vec![]));
    }

    /// Whether that worked, was cut off or wasn't saved: what's then picked is
    /// what the list on disk has, so it's no copy as well.
    #[test]
    fn after_transcribing_again_what_is_picked_is_what_was_saved() {
        use std::os::windows::fs::OpenOptionsExt as _;
        type Heard = Result<String, Problem>;
        let cases: [(&str, fn() -> Heard, TextStep, bool, &str); 4] = [
            ("done", || Ok("new raw".into()), cleans_to("New."), true, "New."),
            ("not heard", || Err("No words were heard.".into()), cleans_to("New."), true, "Old."),
            ("not cleaned", || Ok("new raw".into()), cut_off(), true, "Old."),
            ("not saved", || Ok("new raw".into()), cleans_to("New."), false, "Old."),
        ];
        for (what, heard, step, writable, text) in cases {
            let (t, mut copies, mut dictations) = histories(&format!("again-{}", what.replace(' ', "-")));
            let id = dictations.new_id();
            dictations.recorded(Entry { raw: "old raw".into(), text: "Old.".into(), ..Entry::new(id.clone(), "Zed".into(), 1, State::Done) }, None).outcome.whole().unwrap();
            dictations.again(&id).outcome.whole().unwrap();
            let list = t.0.join("dictation").join("history.jsonl");
            let held = (!writable).then(|| std::fs::File::options().read(true).share_mode(1).open(list).unwrap());
            let dictations = RefCell::new(dictations);
            let r = transcribe(|f| dictations.borrow_mut().update(&id, f).outcome.whole().is_ok(), heard, Some(&step), |_| {});
            if what == "not saved" {
                assert!(!r.unwrap().saved);
            }
            drop(held);
            let (picked, _) = super::super::picked(&mut dictations.borrow_mut(), &id, false, Baseline::now());
            let Ok(picked) = picked else { panic!("{what}") };
            assert_eq!((picked.text.as_str(), picked.saved), (text, true), "{what}");
            assert_eq!(copy_out(TRAY, picked), None);
            assert_eq!(fake::text().as_deref(), Some(text));
            assert_eq!(noticed(&mut copies), [], "{what}");
        }
    }

    #[test]
    fn a_text_says_whether_it_was_saved() {
        assert!(!refine(|_| false, "um hi".into(), None, |_| {}).saved);
        // The clean-up fails, so the raw text is the one used: whether that
        // was saved counts, not whether the failure was.
        for raw_saved in [true, false] {
            let n = Cell::new(0);
            let save_one = |_: Edit| {
                n.set(n.get() + 1);
                (n.get() == 1) == raw_saved
            };
            assert_eq!(refine(save_one, "um hi".into(), Some(&cut_off()), |_| {}).saved, raw_saved);
            assert_eq!(n.get(), 2);
        }
        // A recording that couldn't be added has no entry to be saved in.
        assert!(!save(None, Box::new(|_| panic!())));
    }

    #[test]
    fn it_says_how_far_the_clean_up_is() {
        let said = RefCell::new(Vec::new());
        refine(|_| true, "um hi".into(), Some(&cleans_to("Hi.")), |s| said.borrow_mut().push(s));
        assert_eq!(said.take(), [Stage::CleaningLocal]);
        let cfg = |on| Settings { dictation_clean: on, ..Settings::default() };
        assert_eq!((cleaner(&cfg(true)).map(|s| s.meta.id.clone()), cleaner(&cfg(false)).is_none()), (Some(steps::CLEAN.into()), true));
    }
}
