//! Plays a video or sound file: ffmpeg decodes it, this times it.
//!
//! One ffmpeg for the pictures and one for the sound, each on its own pipe,
//! so that neither can hold up the other. The sound is the clock; without
//! any, the wall clock is.

use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Read};
use std::os::windows::io::AsRawHandle as _;
use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Media::Audio::{
    waveOutClose, waveOutGetPosition, waveOutOpen, waveOutPause, waveOutPrepareHeader, waveOutReset, waveOutRestart, waveOutUnprepareHeader, waveOutWrite, CALLBACK_EVENT, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_MAPPER, WHDR_DONE,
};
use windows_sys::Win32::Media::{MMTIME, MMTIME_0, TIME_SAMPLES};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};

/// More pictures a second than this are thinned out.
const FPS: f64 = 30.;
const RATE: usize = 48_000;
/// 16-bit stereo.
const SAMPLE: usize = 4;
/// 6 of 50 ms: the thread may be held up a quarter second without a gap.
const BUFFERS: usize = 6;
const BUFFER: usize = RATE / 20 * SAMPLE;
/// Decoded and waiting, besides the ones in hand.
const QUEUED: usize = 3;
/// A picture this late isn't shown, unless there was none for [`STILL`].
const LATE: f64 = 0.15;
const STILL: Duration = Duration::from_millis(250);
/// Sound waits to be played for this long and nothing moves: the device is gone.
const GONE: Duration = Duration::from_secs(2);

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// What is known of the file before it's played.
#[derive(Clone, Debug)]
pub struct Source {
    /// Whether there's a picture. The size is only a hint: frames say their
    /// own, turned as the file says.
    pub video: Option<(u32, u32)>,
    /// 0 if unknown.
    pub fps: f64,
    pub audio: bool,
    /// In seconds; 0 if unknown.
    pub length: f64,
}

pub enum Event {
    /// BGRA, top-down, opaque; to be shown now.
    Frame { width: u32, height: u32, bgra: Vec<u8> },
    /// Where it is, in seconds; about 10 times a second.
    #[allow(dead_code)] // the window asks for it instead
    At(f64),
    /// Played to the end. Nothing comes after it.
    End,
    /// Nothing could be played, in short why. Nothing comes after it.
    Failed(String),
}

/// A file being played. Dropped, it stops.
pub struct Player {
    shared: Arc<Shared>,
}

impl Player {
    /// Returns at once; `on` is called from the player's thread, which a slow
    /// one holds up. The first frame comes even while paused, so a paused
    /// player can be replaced by one paused elsewhere in the file.
    pub fn play(ffmpeg: &Path, file: &Path, source: Source, from: f64, max: (u32, u32), on: impl Fn(Event) + Send + Sync + 'static) -> Player {
        let from = if from.is_finite() { from.max(0.) } else { 0. };
        let shared = Arc::new(Shared::new(from, source.length));
        let (s, on) = (shared.clone(), Arc::new(on));
        let (ffmpeg, file, tell) = (ffmpeg.to_path_buf(), file.to_path_buf(), on.clone());
        let thread = std::thread::Builder::new().name("player".into()).spawn(move || {
            let tell = |e| {
                if !s.stopped() {
                    tell(e)
                }
            };
            let r = run(&s, &ffmpeg, &file, &source, from, max, &tell);
            s.hold();
            s.kill();
            match r {
                Ok(()) => tell(Event::End),
                Err(e) => tell(Event::Failed(e)),
            }
        });
        if let Err(e) = thread {
            on(Event::Failed(format!("Could not start playing: {e}")));
        }
        Player { shared }
    }

    pub fn pause(&self, paused: bool) {
        let mut c = self.shared.clock();
        if c.paused != paused {
            // Stands still from now on; going again is up to the sound.
            c.hold();
            c.paused = paused;
            drop(c);
            self.shared.wake();
        }
    }

    pub fn paused(&self) -> bool {
        self.shared.clock().paused
    }

    /// In seconds from the file's start.
    pub fn at(&self) -> f64 {
        let c = self.shared.clock();
        c.at().min(c.end)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // The thread wakes up and stops the sound; nobody waits for it.
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake();
        self.shared.kill();
    }
}

struct Clock {
    at: f64,
    /// Since when it runs on from `at`; none while it stands still.
    since: Option<Instant>,
    paused: bool,
    /// The file's length: the last of the sound is filled up beyond it.
    end: f64,
}

impl Clock {
    fn at(&self) -> f64 {
        self.at + self.since.map_or(0., |t| t.elapsed().as_secs_f64())
    }

    fn hold(&mut self) {
        self.at = self.at();
        self.since = None;
    }
}

struct Handle(HANDLE);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct Shared {
    stop: AtomicBool,
    clock: Mutex<Clock>,
    /// Set for anything the player's thread should look at.
    event: Handle,
    /// Has the ffmpegs, and whatever they start (Scoop's is only a shim).
    job: Handle,
}

impl Shared {
    fn new(from: f64, length: f64) -> Shared {
        let (event, job) = unsafe { (Handle(CreateEventW(std::ptr::null(), 0, 0, std::ptr::null())), Handle(CreateJobObjectW(std::ptr::null(), std::ptr::null()))) };
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe { SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32) };
        Shared { stop: AtomicBool::new(false), clock: Mutex::new(Clock { at: from, since: None, paused: false, end: if length > 0. { length.max(from) } else { f64::INFINITY } }), event, job }
    }

    fn clock(&self) -> MutexGuard<'_, Clock> {
        self.clock.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn hold(&self) {
        self.clock().hold();
    }

    /// Lets the clock run, by the sound's if that's given.
    fn steer(&self, sound: Option<f64>) {
        let mut c = self.clock();
        if c.paused {
            return;
        }
        let mut at = c.at();
        if let Some(sound) = sound {
            // The device's position goes in steps of about 10 ms: those are
            // evened out, anything more is caught up with at once.
            let off = sound - at;
            at += if off.abs() > 0.03 { off } else { off * 0.1 };
        }
        (c.at, c.since) = (at, Some(Instant::now()));
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn wake(&self) {
        unsafe { SetEvent(self.event.0) };
    }

    fn kill(&self) {
        unsafe { TerminateJobObject(self.job.0, 1) };
    }
}

/// A picture, or sound for a buffer.
struct Piece {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

/// One ffmpeg's output, as it comes.
struct Stream {
    rx: Receiver<Result<Piece, Option<String>>>,
    next: Option<Piece>,
    /// How many were taken.
    taken: u64,
    ended: bool,
    failed: Option<String>,
}

impl Stream {
    fn open(shared: &Arc<Shared>, ffmpeg: &Path, args: Vec<OsString>, read: fn(&mut ChildStdout) -> Option<Piece>) -> Result<Stream, String> {
        let mut child = start(shared, ffmpeg, args)?;
        let (Some(mut out), Some(err)) = (child.stdout.take(), child.stderr.take()) else { return Err("Could not read from ffmpeg".into()) };
        let (tx, rx) = sync_channel(QUEUED);
        let s = shared.clone();
        let reader = std::thread::Builder::new().name("player: read".into()).spawn(move || {
            // Read all along: a full pipe would stop ffmpeg.
            let errors = std::thread::Builder::new().name("player: errors".into()).spawn(move || last_line(err));
            while let Some(piece) = read(&mut out) {
                if tx.send(Ok(piece)).is_err() {
                    break;
                }
                s.wake();
            }
            // Nobody listens any more, or it's done anyway.
            drop(out);
            let ok = child.wait().is_ok_and(|s| s.success());
            let why = errors.ok().and_then(|t| t.join().ok()).unwrap_or_default();
            let _ = tx.send(Err((!ok).then_some(why)));
            s.wake();
        });
        reader.map_err(|e| format!("Could not start playing: {e}"))?;
        Ok(Stream { rx, next: None, taken: 0, ended: false, failed: None })
    }

    /// Whether there's a next piece by now.
    fn look(&mut self) -> bool {
        if self.next.is_none() && !self.ended {
            match self.rx.try_recv() {
                Ok(Ok(piece)) => self.next = Some(piece),
                Ok(Err(why)) => (self.ended, self.failed) = (true, why),
                Err(TryRecvError::Disconnected) => self.ended = true,
                Err(TryRecvError::Empty) => {}
            }
        }
        self.next.is_some()
    }

    fn take(&mut self) -> Option<Piece> {
        self.look();
        self.taken += self.next.is_some() as u64;
        self.next.take()
    }

    fn done(&self) -> bool {
        self.ended && self.next.is_none()
    }
}

/// In the job before it runs, or a shim could start the real one outside it.
fn start(shared: &Shared, ffmpeg: &Path, args: Vec<OsString>) -> Result<Child, String> {
    let mut run = Command::new(ffmpeg);
    run.args(args).creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = run.spawn().map_err(|e| format!("Could not start ffmpeg: {e}"))?;
    let h = child.as_raw_handle() as HANDLE;
    if unsafe { AssignProcessToJobObject(shared.job.0, h) == 0 || NtResumeProcess(h) < 0 } {
        let _ = child.kill();
        return Err("Could not start ffmpeg".into());
    }
    // Stopped meanwhile: the drop didn't see this one.
    if shared.stopped() {
        shared.kill();
    }
    Ok(child)
}

/// The last thing ffmpeg said, without which of its parts did.
fn last_line(err: impl Read) -> String {
    let (mut last, mut err) = (String::new(), BufReader::new(err));
    let mut line = Vec::new();
    // A broken file may give endless lines, or an endless one.
    while matches!((&mut err).take(4096).read_until(b'\n', &mut line), Ok(1..)) {
        let s = String::from_utf8_lossy(&line);
        if !s.trim().is_empty() {
            last = s.trim().to_string();
        }
        // What comes after it only says that it stops.
        if last.contains("matches no streams") {
            last = "It has no picture or sound".into();
            let _ = std::io::copy(&mut err, &mut std::io::sink());
            break;
        }
        line.clear();
    }
    let mut s = last.as_str();
    while let Some((_, rest)) = s.strip_prefix('[').and_then(|s| s.split_once("] ")) {
        s = rest;
    }
    let s = s.strip_prefix("Error opening input files: ").unwrap_or(s);
    if s.is_empty() { "ffmpeg stopped without saying why".into() } else { s.chars().take(200).collect() }
}

fn args(file: &Path, from: f64, rest: &[&str]) -> Vec<OsString> {
    // Only local files: a playlist could name anything on the network.
    let mut a: Vec<OsString> = ["-nostdin", "-hide_banner", "-v", "error", "-protocol_whitelist", "file,pipe"].map(Into::into).into();
    if from > 0. {
        a.extend(["-ss".into(), format!("{from:.6}").into()]);
    }
    // Said to be a file, whatever its name looks like.
    let mut name = OsString::from("file:");
    name.push(file);
    a.extend(["-i".into(), name]);
    a.extend(rest.iter().map(Into::into));
    a
}

/// The rate frames come at. Above [`FPS`] every second (third...) one is
/// left, which is smoother than exactly 30 from 50.
fn rate(fps: f64) -> f64 {
    if (0.1..=1000.).contains(&fps) { fps / (fps / (FPS + 0.01)).ceil() } else { FPS }
}

/// Even sizes that fit in `max`, as the picture is meant to be seen: turned
/// (ffmpeg does that before), and with square pixels. Never made larger.
fn filters(rate: f64, max: (u32, u32)) -> String {
    let (w, h) = (max.0.clamp(2, 8192), max.1.clamp(2, 8192));
    let scale = format!("min(min(1,1/sar),min({w}/(iw*sar),{h}/ih))");
    // From 0 on and at an even rate, so that a frame's number is its time.
    // Bottom-up twice (here and in BMP) is top-down.
    format!("fps=fps={rate:.6}:start_time=0,scale=w='max(2,2*trunc(iw*sar*{scale}/2+0.001))':h='max(2,2*trunc(ih*{scale}/2+0.001))':flags=bilinear,format=bgra,vflip")
}

/// A BMP: each frame says its own size, so it can't be read wrong.
fn read_frame(from: &mut ChildStdout) -> Option<Piece> {
    let mut head = [0u8; 54];
    from.read_exact(&mut head).ok()?;
    let int = |i: usize| i32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let (offset, width, height) = (int(10), int(18), int(22));
    let bits = u16::from_le_bytes([head[28], head[29]]);
    if &head[..2] != b"BM" || bits != 32 || !(54..1024).contains(&offset) || !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
        return None;
    }
    from.read_exact(&mut [0u8; 1024][..offset as usize - 54]).ok()?;
    let len = width as usize * height as usize * 4;
    let mut data = Vec::with_capacity(len);
    if from.take(len as u64).read_to_end(&mut data).ok()? != len {
        return None;
    }
    // Some videos have see-through parts.
    data.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    Some(Piece { width: width as u32, height: height as u32, data })
}

/// A buffer's worth, the last one filled up with silence.
fn read_sound(from: &mut ChildStdout) -> Option<Piece> {
    let mut data = Vec::with_capacity(BUFFER);
    let _ = from.take(BUFFER as u64).read_to_end(&mut data);
    if data.is_empty() {
        return None;
    }
    data.resize(BUFFER, 0);
    Some(Piece { width: 0, height: 0, data })
}

/// The sound device, paused at first.
struct Speaker {
    h: HWAVEOUT,
    /// Only through pointers: the driver writes to the headers.
    hdrs: *mut WAVEHDR,
    data: *mut u8,
    written: u64,
    played: u64,
    /// The position as last read, in 32 bits that run over, and in all.
    last: u32,
    samples: u64,
    running: bool,
    /// Whether it has moved since it was let run, and when it last did.
    moved: bool,
    moved_at: Instant,
}

// waveOut takes calls from any thread, and only one has it at a time.
unsafe impl Send for Speaker {}

const HDR: u32 = size_of::<WAVEHDR>() as u32;

impl Speaker {
    fn open(event: HANDLE) -> Option<Speaker> {
        let align = SAMPLE as u16;
        let format = WAVEFORMATEX { wFormatTag: 1, nChannels: 2, nSamplesPerSec: RATE as u32, nAvgBytesPerSec: (RATE * SAMPLE) as u32, nBlockAlign: align, wBitsPerSample: 16, cbSize: 0 };
        let mut h: HWAVEOUT = std::ptr::null_mut();
        unsafe {
            if waveOutOpen(&mut h, WAVE_MAPPER, &format, event as usize, 0, CALLBACK_EVENT) != 0 {
                return None;
            }
            let data = Box::into_raw(vec![0u8; BUFFER * BUFFERS].into_boxed_slice()).cast::<u8>();
            let mut hdrs: Vec<WAVEHDR> = Vec::with_capacity(BUFFERS);
            for i in 0..BUFFERS {
                let mut hdr: WAVEHDR = std::mem::zeroed();
                (hdr.lpData, hdr.dwBufferLength) = (data.add(i * BUFFER), BUFFER as u32);
                hdrs.push(hdr);
            }
            let hdrs = Box::into_raw(hdrs.into_boxed_slice()).cast::<WAVEHDR>();
            let s = Speaker { h, hdrs, data, written: 0, played: 0, last: 0, samples: 0, running: false, moved: false, moved_at: Instant::now() };
            for i in 0..BUFFERS {
                if waveOutPrepareHeader(h, hdrs.add(i), HDR) != 0 {
                    return None;
                }
            }
            (waveOutPause(h) == 0).then_some(s)
        }
    }

    fn queued(&self) -> u64 {
        self.written - self.played
    }

    /// Takes back what was played, and gives it more. False if it's gone.
    fn feed(&mut self, sound: &mut Stream) -> bool {
        unsafe {
            while self.queued() > 0 && (&raw const (*self.hdrs.add(self.played as usize % BUFFERS)).dwFlags).read_unaligned() & WHDR_DONE != 0 {
                self.played += 1;
            }
            while self.queued() < BUFFERS as u64 {
                let Some(piece) = sound.take() else { break };
                let i = self.written as usize % BUFFERS;
                std::ptr::copy_nonoverlapping(piece.data.as_ptr(), self.data.add(i * BUFFER), piece.data.len().min(BUFFER));
                if waveOutWrite(self.h, self.hdrs.add(i), HDR) != 0 {
                    return false;
                }
                self.written += 1;
            }
        }
        !self.running || self.queued() == 0 || self.moved_at.elapsed() < GONE
    }

    /// How much was heard, in seconds.
    fn position(&mut self) -> f64 {
        let mut t = MMTIME { wType: TIME_SAMPLES, u: MMTIME_0 { sample: 0 } };
        if unsafe { waveOutGetPosition(self.h, &mut t, size_of::<MMTIME>() as u32) } == 0 && t.wType == TIME_SAMPLES {
            let now = unsafe { t.u.sample };
            let step = now.wrapping_sub(self.last);
            // Some drivers go back a little.
            if step != 0 && step < u32::MAX / 2 {
                self.samples += step as u64;
                self.last = now;
                (self.moved, self.moved_at) = (true, Instant::now());
            }
        }
        self.samples as f64 / RATE as f64
    }

    fn run(&mut self, on: bool) {
        if on != self.running {
            self.running = on;
            if on {
                // It takes a while to start: the clock waits for it to move.
                self.position();
                (self.moved, self.moved_at) = (false, Instant::now());
                unsafe { waveOutRestart(self.h) };
            } else {
                unsafe { waveOutPause(self.h) };
            }
        }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        unsafe {
            waveOutReset(self.h);
            for i in 0..BUFFERS {
                waveOutUnprepareHeader(self.h, self.hdrs.add(i), HDR);
            }
            // If it doesn't close, it may still use them.
            if waveOutClose(self.h) == 0 {
                drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.hdrs, BUFFERS)));
                drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.data, BUFFER * BUFFERS)));
            }
        }
    }
}

/// The speaker, or none if it can't be had; the event is set then.
fn open_speaker(shared: &Arc<Shared>) -> Result<Receiver<Option<Speaker>>, String> {
    let (tx, rx) = sync_channel(1);
    let s = shared.clone();
    let open = move || {
        let _ = tx.send(Speaker::open(s.event.0));
        s.wake();
    };
    std::thread::Builder::new().name("player: speaker".into()).spawn(open).map_err(|e| format!("Could not start playing: {e}"))?;
    Ok(rx)
}

/// Waits for the event, at most for `time`. By a timer, as waiting with a
/// timeout is only good to 16 ms.
fn wait(event: HANDLE, timer: HANDLE, time: Duration) {
    let due = -(time.as_nanos() as i64 / 100).max(1);
    unsafe {
        if !timer.is_null() && SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0) != 0 {
            WaitForMultipleObjects(2, [event, timer].as_ptr(), 0, 1000);
        } else {
            WaitForSingleObject(event, time.as_millis() as u32 + 1);
        }
    }
}

/// Plays until the end, or until it's stopped.
fn run(shared: &Arc<Shared>, ffmpeg: &Path, file: &Path, source: &Source, from: f64, max: (u32, u32), on: &dyn Fn(Event)) -> Result<(), String> {
    if shared.event.0.is_null() || shared.job.0.is_null() {
        return Err("Could not start playing".into());
    }
    let timer = Handle(unsafe { CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) });
    let rate = rate(source.fps);
    let mut video = match source.video {
        Some(_) => Some(Stream::open(shared, ffmpeg, args(file, from, &["-map", "0:V:0", "-vf", &filters(rate, max), "-fps_mode", "passthrough", "-c:v", "bmp", "-f", "image2pipe", "-"]), read_frame)?),
        None => None,
    };
    let mut sound = match source.audio {
        // Silence where the file has none, or it would run ahead.
        true => Some(Stream::open(shared, ffmpeg, args(file, from, &["-map", "0:a:0", "-af", "aresample=48000:async=1:first_pts=0", "-ac", "2", "-c:a", "pcm_s16le", "-f", "s16le", "-"]), read_sound)?),
        false => None,
    };
    if video.is_none() && sound.is_none() {
        return Err("There is nothing to play".into());
    }
    // A device that sleeps takes a second to open; the first picture doesn't wait.
    let mut opening = sound.as_ref().map(|_| open_speaker(shared)).transpose()?;
    let mut speaker = None::<Speaker>;

    let (mut started, mut shown, mut told) = (false, None::<Instant>, None::<Instant>);
    loop {
        if shared.stopped() {
            return Ok(());
        }
        match opening.as_ref().map(|o| o.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => {}
            Some(got) => {
                (opening, speaker) = (None, got.ok().flatten());
                if speaker.is_none() {
                    sound = None;
                    if video.is_none() {
                        return Err("Could not open the sound device".into());
                    }
                }
            }
        }
        if let (Some(out), Some(s)) = (&mut speaker, &mut sound) {
            if !out.feed(s) {
                // Unplugged, say. The pictures go on without it.
                (speaker, sound) = (None, None);
                if video.is_none() {
                    return Err("The sound device stopped".into());
                }
            }
        }
        if let Some(v) = &mut video {
            // The first one at once, paused or not.
            if v.look() && shown.is_none() {
                if let Some(p) = v.take() {
                    on(Event::Frame { width: p.width, height: p.height, bgra: p.data });
                    shown = Some(Instant::now());
                }
            }
        }
        if !started {
            let video_ready = video.as_ref().is_none_or(|v| v.taken > 0 || v.done());
            let sound_ready = opening.is_none() && sound.as_ref().is_none_or(|s| s.taken >= 2 || s.done());
            started = video_ready && sound_ready;
            let mut streams = [&video, &sound].into_iter().flatten();
            if started && streams.clone().all(|s| s.taken == 0) {
                if let Some(why) = streams.find_map(|s| s.failed.clone()) {
                    return Err(why);
                }
            }
        }

        let going = started && !shared.clock().paused;
        // Once all of it was heard, the wall clock takes over.
        let mut heard = true;
        if let (Some(out), Some(s)) = (&mut speaker, &sound) {
            heard = s.done() && out.queued() == 0;
            out.run(going);
            if going && !heard {
                let at = from + out.position();
                if out.queued() == 0 {
                    // ffmpeg is behind: so is everything.
                    out.moved = false;
                    shared.hold();
                } else if out.moved {
                    shared.steer(Some(at));
                }
            }
        }
        if going && heard {
            shared.steer(None);
        }

        let now = shared.clock().at();
        let mut sleep = if going { Duration::from_millis(20) } else { Duration::from_secs(1) };
        let mut seen = true;
        if let Some(v) = &mut video {
            let due = |n: u64| from + n as f64 / rate;
            let mut show = None;
            while going && v.look() && due(v.taken) <= now {
                let late = now - due(v.taken) > LATE && shown.is_some_and(|t| t.elapsed() < STILL);
                let piece = v.take();
                if !late {
                    show = piece;
                }
            }
            if let Some(p) = show {
                on(Event::Frame { width: p.width, height: p.height, bgra: p.data });
                shown = Some(Instant::now());
            }
            if going {
                sleep = sleep.min(Duration::from_secs_f64((due(v.taken) - shared.clock().at()).clamp(0.0005, 1.)));
            }
            // The last one stays for as long as the others.
            seen = v.done() && due(v.taken) <= now;
            if v.look() || v.done() {
            } else if due(v.taken) <= now {
                // Nothing to show yet; the next one sets the event.
                sleep = Duration::from_millis(20);
            }
        }
        let end = going && heard && seen;
        if end || (going && told.is_none_or(|t| t.elapsed() >= Duration::from_millis(95))) {
            told = Some(Instant::now());
            let end = shared.clock().end;
            on(Event::At(now.min(end)));
        }
        if end {
            return Ok(());
        }
        wait(shared.event.0, timer.0, sleep);
    }
}
