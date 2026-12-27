//! Speech to text: parakeet.cpp (MIT), as the DLL that comes with
//! FluidVoice, and FluidVoice's model for it.
//!
//! Neither is ever shipped with drawer, like the cleanup model (`cleanup`):
//! the paths come from the settings, or from where FluidVoice puts them.
//!
//! The DLL runs in a process of its own, `drawer.exe --speech-engine <dll>
//! <model>` ([`child_main`]), so a crash in it can't take the shortcuts down
//! and the model's memory is freed with it. Requests go through its stdin;
//! answers come through a pipe the tray hands it, as the DLL may print to
//! stdout. Everything but [`idle_check`] and [`stop`] blocks.
//!
//! A request is a length in bytes (u32) and that much 16 kHz 16-bit sound.
//! An answer is a status byte, a length (u32) and that much UTF-8: the text,
//! or what went wrong. The first answer says whether the model loaded.

use crate::base::{messages::Page, notices::{Button, Problem}};
use crate::platform::wide;
use super::wav;
use crate::programs;
use crate::settings::Settings;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, CREATE_NO_WINDOW};

pub const FLAG: &str = "--speech-engine";
const OK: u8 = b'+';
const FAILED: u8 = b'-';
const PROGRAMS: u8 = b'P';
/// More than this isn't a message of ours.
const MAX: usize = 64 << 20;
const LOADING: Duration = Duration::from_secs(60);

// ------------------------------------------------------------ files ----

/// The numbers in a version folder's name, to find the newest.
fn version(name: &str) -> Vec<u64> {
    name.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}

fn list(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

/// In FluidVoice's folder of engines, the newest. The processor's: it loads
/// faster than the graphics card's, and is as fast for a few sentences.
fn newest_dll(dir: &Path) -> Option<PathBuf> {
    let mut versions = list(dir);
    versions.sort_by_key(|p| p.file_name().map(|n| version(&n.to_string_lossy())));
    let dll = |kind: &str| versions.iter().rev().map(|v| v.join(kind).join("parakeet.dll")).find(|p| p.is_file());
    dll("cpu").or_else(|| dll("cuda"))
}

/// Whether a file is a model for this engine: its header says so near the
/// start. The cleanup model is a `.gguf` too, and may be in the same folder.
pub fn is_speech_model(path: &Path) -> bool {
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| f.take(256).read_to_end(&mut head));
    read.is_ok() && head.starts_with(b"GGUF") && head.windows(8).any(|w| w == b"parakeet")
}

fn model_in(dir: &Path) -> Option<PathBuf> {
    let gguf = |p: &PathBuf| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gguf"));
    list(dir).into_iter().find(|p| gguf(p) && is_speech_model(p))
}

fn beside(name: &str) -> PathBuf {
    std::env::current_exe().map(|e| e.with_file_name(name)).unwrap_or_default()
}

fn env(name: &str) -> PathBuf {
    std::env::var_os(name).unwrap_or_default().into()
}

/// The DLL when none is chosen: the one next to drawer.exe (`parakeet\`),
/// else FluidVoice's.
pub fn own_dll() -> Option<PathBuf> {
    let ours = beside("parakeet").join("parakeet.dll");
    if ours.is_file() { Some(ours) } else { newest_dll(&env("LOCALAPPDATA").join(r"FluidVoice\Runtimes\parakeet-cpp")) }
}

/// The same for the model (`models\`).
pub fn own_model() -> Option<PathBuf> {
    let theirs = env("APPDATA").join(r"com.altic.fluidvoice.windows\models");
    model_in(&beside("models")).or_else(|| model_in(&theirs.join("fluid-speech-mini"))).or_else(|| list(&theirs).iter().find_map(|d| model_in(d)))
}

/// The DLL and the model.
pub fn paths(cfg: &Settings) -> Result<(PathBuf, PathBuf), Problem> {
    Ok((programs::SPEECH_ENGINE.find(cfg)?, programs::SPEECH_MODEL.find(cfg)?))
}

// --------------------------------------------------------- messages ----

fn send(to: &mut impl Write, status: Option<u8>, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(s) = status {
        to.write_all(&[s])?;
    }
    to.write_all(&(bytes.len() as u32).to_le_bytes())?;
    to.write_all(bytes)?;
    to.flush()
}

/// A length and that many bytes; None at the end, or for nonsense.
fn receive(from: &mut impl Read) -> Option<Vec<u8>> {
    let mut n = [0; 4];
    from.read_exact(&mut n).ok()?;
    let n = u32::from_le_bytes(n) as usize;
    if n > MAX {
        return None;
    }
    let mut b = vec![0; n];
    from.read_exact(&mut b).ok()?;
    Some(b)
}

type Answer = Result<String, Problem>;

fn answer(from: &mut impl Read) -> Option<Answer> {
    let mut status = [0];
    from.read_exact(&mut status).ok()?;
    let text = String::from_utf8_lossy(&receive(from)?).into_owned();
    match status[0] {
        OK => Some(Ok(text)),
        FAILED => Some(Err(text.into())),
        PROGRAMS => Some(Err(Problem::new(text, Button::Settings(Page::Programs)))),
        _ => None,
    }
}

// ----------------------------------------------------- the tray's side ----

/// A failure of the process rather than of one recording: worth a restart.
struct Died(String);

struct Engine {
    child: Child,
    answers: Receiver<Answer>,
    ready: bool,
    files: (PathBuf, PathBuf),
    used: Instant,
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        crate::log!("speech engine stopped (pid {})", self.child.id());
    }
}

impl Engine {
    /// Starts loading; [`Engine::wait_ready`] waits for it.
    fn start(exe: &Path, files: (PathBuf, PathBuf)) -> Result<Engine, String> {
        let failed = |e: std::io::Error| format!("Could not start the speech engine: {e}");
        let (mut reader, writer) = std::io::pipe().map_err(failed)?;
        let mut child = Command::new(exe)
            .arg(FLAG)
            .args([&files.0, &files.1])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(failed)?;
        // The answers' end goes to that process alone. Inherited, another
        // program started just now would hold it too, and we'd never hear
        // that the engine is gone.
        let mut theirs: HANDLE = std::ptr::null_mut();
        let process = child.as_raw_handle() as HANDLE;
        let given = unsafe {
            AssignProcessToJobObject(crate::cleanup::job(), process);
            DuplicateHandle(GetCurrentProcess(), writer.as_raw_handle() as HANDLE, process, &mut theirs, 0, 0, DUPLICATE_SAME_ACCESS)
        };
        drop(writer);
        let sent = child.stdin.as_mut().is_some_and(|i| i.write_all(&(theirs as u64).to_le_bytes()).and_then(|()| i.flush()).is_ok());
        let (tx, answers) = channel();
        let e = Engine { child, answers, ready: false, files, used: Instant::now() };
        if given == 0 || !sent {
            return Err("Could not start the speech engine: it closed at once.".into());
        }
        std::thread::spawn(move || {
            while let Some(a) = answer(&mut reader) {
                if tx.send(a).is_err() {
                    break;
                }
            }
        });
        crate::log!("speech engine starting (pid {})", e.child.id());
        Ok(e)
    }

    fn next(&self, wait: Duration) -> Result<Answer, Died> {
        use std::sync::mpsc::RecvTimeoutError::*;
        self.answers.recv_timeout(wait).map_err(|e| {
            Died(match e {
                Timeout => format!("The speech engine didn't answer within {} s.", wait.as_secs()),
                Disconnected => "The speech engine stopped unexpectedly.".into(),
            })
        })
    }

    fn wait_ready(&mut self) -> Result<Result<(), Problem>, Died> {
        if !self.ready {
            let t = self.used;
            if let Err(e) = self.next(LOADING)? {
                return Ok(Err(e));
            }
            self.ready = true;
            crate::log!("speech engine ready after {} ms", t.elapsed().as_millis());
        }
        self.used = Instant::now();
        Ok(Ok(()))
    }

    fn transcribe(&mut self, samples: &[i16]) -> Result<Answer, Died> {
        if let Err(e) = self.wait_ready()? {
            return Ok(Err(e));
        }
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let sent = self.child.stdin.as_mut().map(|i| send(i, None, &bytes));
        if !matches!(sent, Some(Ok(()))) {
            return Err(Died("The speech engine stopped unexpectedly.".into()));
        }
        // Many times what it takes, on a busy PC too.
        let r = self.next(Duration::from_secs(60) + Duration::from_millis(wav::ms(samples) * 4));
        self.used = Instant::now();
        r
    }
}

/// One at a time: the DLL isn't made for more.
static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

fn running<'a>(slot: &'a mut Option<Engine>, exe: &Path, files: &(PathBuf, PathBuf)) -> Result<&'a mut Engine, String> {
    if slot.as_mut().is_some_and(|e| e.files != *files || e.child.try_wait().is_ok_and(|s| s.is_some())) {
        *slot = None;
    }
    if slot.is_none() {
        *slot = Some(Engine::start(exe, files.clone())?);
    }
    Ok(slot.as_mut().unwrap())
}

fn our_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("Could not start the speech engine: {e}"))
}

/// Has the model loaded by the time there's something to transcribe.
pub fn warm(cfg: &Settings) -> Result<(), Problem> {
    let files = paths(cfg)?;
    let mut slot = ENGINE.lock().unwrap_or_else(|p| p.into_inner());
    let r = running(&mut slot, &our_exe()?, &files)?.wait_ready();
    let r = r.unwrap_or_else(|Died(e)| Err(e.into()));
    if r.is_err() {
        *slot = None;
    }
    r
}

/// The words in a recording, as heard; empty if there are none.
pub fn transcribe(samples: &[i16], cfg: &Settings) -> Answer {
    transcribe_with(&our_exe()?, samples, &paths(cfg)?)
}

fn transcribe_with(exe: &Path, samples: &[i16], files: &(PathBuf, PathBuf)) -> Answer {
    let mut slot = ENGINE.lock().unwrap_or_else(|p| p.into_inner());
    let mut text = String::new();
    for piece in wav::pieces(samples) {
        let mut tries = 0;
        let heard = loop {
            tries += 1;
            match running(&mut slot, exe, files)?.transcribe(piece) {
                Ok(Ok(t)) => break t,
                Ok(Err(e)) => {
                    // Perhaps it can't load: start afresh next time.
                    *slot = None;
                    return Err(e);
                }
                Err(Died(e)) => {
                    crate::log!("speech engine stopped responding");
                    *slot = None;
                    if tries == 2 {
                        return Err(e.into());
                    }
                }
            }
        };
        let heard = heard.trim();
        if !text.is_empty() && !heard.is_empty() {
            text.push(' ');
        }
        text.push_str(heard);
    }
    Ok(text)
}

/// Frees the model's memory after as long without use as the cleanup model's.
pub fn idle_check(cfg: &Settings) {
    let Ok(mut slot) = ENGINE.try_lock() else { return }; // in use
    let limit = Duration::from_secs(cfg.fluid_idle_min as u64 * 60);
    if !limit.is_zero() && slot.as_ref().is_some_and(|e| e.used.elapsed() >= limit) {
        *slot = None;
    }
}

/// Drawer is quitting. In use, it goes with the job object.
pub fn stop() {
    if let Ok(mut slot) = ENGINE.try_lock() {
        *slot = None;
    }
}

// -------------------------------------------------- the engine's side ----

type Ctx = *mut core::ffi::c_void;

// Its windows-sys feature isn't on, and turning one on rebuilds GPUI.
#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn SetErrorMode(mode: u32) -> u32;
}
const FAIL_CRITICAL_ERRORS: u32 = 1;
const NO_CRASH_BOX: u32 = 2;

/// The few functions of the DLL we use, the same since its version 3.
struct Dll {
    free_string: unsafe extern "C" fn(*mut core::ffi::c_char),
    last_error: unsafe extern "C" fn(Ctx) -> *const core::ffi::c_char,
    transcribe: unsafe extern "C" fn(Ctx, *const f32, i32, i32, i32) -> *mut core::ffi::c_char,
    ctx: Ctx,
}

const VERSIONS: std::ops::RangeInclusive<i32> = 3..=5;

/// The model's path for a C library that may take it for the PC's own code
/// page: its short name if it isn't plain ASCII.
fn plain(p: &Path) -> std::ffi::CString {
    let mut s = p.to_string_lossy().into_owned();
    if !s.is_ascii() {
        let mut buf = [0u16; 1024];
        let n = unsafe { windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(wide(p).as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if (1..buf.len()).contains(&n) {
            s = String::from_utf16_lossy(&buf[..n]);
        }
    }
    std::ffi::CString::new(s).unwrap_or_default()
}

fn incompatible(version: i32) -> Problem {
    Problem::new(format!("Drawer can't use this version of the speech engine ({version}). Choose another parakeet.dll."), Button::Settings(Page::Programs))
}

impl Dll {
    fn load(dll: &Path, model: &Path) -> Result<Dll, Problem> {
        unsafe {
            // Its own folder too, for the DLLs it needs.
            let h = LoadLibraryExW(wide(dll).as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
            if h.is_null() {
                return Err(format!("Could not load the speech engine {} (error {})", dll.display(), GetLastError()).into());
            }
            let f = |name: &std::ffi::CStr| GetProcAddress(h, name.as_ptr().cast()).ok_or_else(|| format!("{} isn't a speech engine Drawer can use (no {}).", dll.display(), name.to_string_lossy()));
            let version = std::mem::transmute::<_, unsafe extern "C" fn() -> i32>(f(c"parakeet_capi_abi_version")?)();
            if !VERSIONS.contains(&version) {
                return Err(incompatible(version));
            }
            let load = std::mem::transmute::<_, unsafe extern "C" fn(*const core::ffi::c_char) -> Ctx>(f(c"parakeet_capi_load")?);
            let mut d = Dll {
                free_string: std::mem::transmute(f(c"parakeet_capi_free_string")?),
                last_error: std::mem::transmute(f(c"parakeet_capi_last_error")?),
                transcribe: std::mem::transmute(f(c"parakeet_capi_transcribe_pcm")?),
                ctx: std::ptr::null_mut(),
            };
            d.ctx = load(plain(model).as_ptr());
            if d.ctx.is_null() {
                return Err(format!("The speech model could not be loaded: {}", model.display()).into());
            }
            Ok(d)
        }
    }

    fn transcribe(&self, sound: &[u8]) -> Answer {
        let samples: Vec<f32> = sound.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.).collect();
        let text = |p: *const core::ffi::c_char| unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe {
            let p = (self.transcribe)(self.ctx, samples.as_ptr(), samples.len() as i32, wav::RATE as i32, 0);
            if p.is_null() {
                let e = (self.last_error)(self.ctx);
                return Err(format!("The speech engine failed: {}", if e.is_null() { String::new() } else { text(e) }).into());
            }
            let s = text(p);
            (self.free_string)(p);
            Ok(s)
        }
    }
}

/// The process of `--speech-engine`: loads the DLL and answers until the
/// tray closes its end. `args` are the DLL and the model.
pub fn child_main(args: &[String]) -> i32 {
    // A crash should just end it, without a box for someone to close.
    unsafe { SetErrorMode(FAIL_CRITICAL_ERRORS | NO_CRASH_BOX) };
    let mut input = std::io::stdin().lock();
    let mut handle = [0; 8];
    if input.read_exact(&mut handle).is_err() {
        return 1; // not started by the tray
    }
    let mut out = unsafe { std::fs::File::from_raw_handle(u64::from_le_bytes(handle) as *mut _) };
    let ok = match args {
        [dll, model] => serve(&mut input, &mut out, || Dll::load(Path::new(dll), Path::new(model)).map(|d| move |b: &[u8]| d.transcribe(b))),
        _ => return 1,
    };
    // Whatever the DLL would still do on unloading isn't needed.
    let _ = out.into_raw_handle();
    if ok { 0 } else { 1 }
}

fn serve<F: Fn(&[u8]) -> Answer>(input: &mut impl Read, out: &mut impl Write, load: impl FnOnce() -> Result<F, Problem>) -> bool {
    let mut say = |a: Answer| match a {
        Ok(t) => send(out, Some(OK), t.as_bytes()).is_ok(),
        Err(e) => {
            let status = if e.button == Some(Button::Settings(Page::Programs)) { PROGRAMS } else { FAILED };
            send(out, Some(status), e.text.as_bytes()).is_ok()
        }
    };
    let f = match load() {
        Ok(f) => f,
        Err(e) => {
            say(Err(e));
            return false;
        }
    };
    if !say(Ok(String::new())) {
        return false;
    }
    while let Some(sound) = receive(input) {
        if !say(f(&sound)) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asked_and_answered() {
        let mut asked = Vec::new();
        send(&mut asked, None, &[1, 0, 2, 0]).unwrap();
        send(&mut asked, None, &[]).unwrap();
        asked.extend([9, 0, 0, 0, 1]); // cut off
        let mut out = Vec::new();
        let count = |b: &[u8]| if b.is_empty() { Err("ריק".into()) } else { Ok(format!("{} é", b.len())) };
        assert!(serve(&mut asked.as_slice(), &mut out, || Ok(count)));
        let mut from = out.as_slice();
        assert_eq!(answer(&mut from), Some(Ok(String::new()))); // ready
        assert_eq!(answer(&mut from), Some(Ok("4 é".into())));
        assert_eq!(answer(&mut from), Some(Err("ריק".into())));
        assert_eq!(answer(&mut from), None);
        // nonsense ends it, rather than ask for 4 GB
        assert_eq!(answer(&mut [OK, 255, 255, 255, 255, 1].as_slice()), None);
        assert_eq!(answer(&mut b"loading model...\n".as_slice()), None);
    }

    #[test]
    fn incompatible_engine_keeps_its_button_across_the_pipe() {
        let mut out = Vec::new();
        assert!(!serve(&mut [].as_slice(), &mut out, || Err::<fn(&[u8]) -> Answer, _>(incompatible(100))));
        let error = answer(&mut out.as_slice()).unwrap().unwrap_err();
        assert_eq!(error.button, Some(Button::Settings(Page::Programs)));
        assert!(error.to_string().contains("Settings → Programs"));
    }

    #[test]
    fn a_model_that_does_not_load_says_so() {
        let mut out = Vec::new();
        assert!(!serve(&mut [].as_slice(), &mut out, || Err::<fn(&[u8]) -> Answer, _>("no".into())));
        assert_eq!(answer(&mut out.as_slice()), Some(Err("no".into())));
        let e = Dll::load(Path::new(r"C:\nowhere\parakeet.dll"), Path::new("x")).err().unwrap();
        assert!(e.text.contains("Could not load"), "{e}");
    }

    #[test]
    fn finds_the_newest_engine_and_only_speech_models() {
        let dir = std::env::temp_dir().join(format!("drawer-test-engine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for p in ["parakeet-v0.9.0/cpu", "parakeet-v0.10.1/cpu", "parakeet-v0.11.0/other", "m"] {
            std::fs::create_dir_all(dir.join(p)).unwrap();
        }
        for p in ["parakeet-v0.9.0/cpu", "parakeet-v0.10.1/cpu"] {
            std::fs::write(dir.join(p).join("parakeet.dll"), "").unwrap();
        }
        assert_eq!(newest_dll(&dir), Some(dir.join("parakeet-v0.10.1").join("cpu").join("parakeet.dll")));
        let m = dir.join("m");
        std::fs::write(m.join("a.gguf"), b"GGUF\x03\0\0\0general.architecture\x08qwen2").unwrap();
        assert_eq!(model_in(&m), None);
        std::fs::write(m.join("b.gguf"), b"GGUF\x03\0\0\0general.architecture\x08parakeet").unwrap();
        assert_eq!(model_in(&m), Some(m.join("b.gguf")));
        let mut s = Settings::default();
        s.speech_dll = m.join("gone.dll").display().to_string();
        assert_eq!(paths(&s).unwrap_err().button, Some(Button::Settings(Page::Programs)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The real engine in a real process, on recordings FluidVoice has. Needs
    /// `cargo build` first (a test's own exe has no `--speech-engine`).
    /// Prints lengths and times, never what was said.
    /// Run: cargo test real_engine -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_engine() {
        let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"target\debug\drawer.exe");
        let files = paths(&Settings::default()).unwrap();
        let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(r"com.altic.fluidvoice.windows\DictationAudioHistory");
        let all: Vec<_> = list(&dir).into_iter().filter_map(|p| wav::read(&p).ok()).collect();
        let short = all.iter().filter(|s| wav::ms(s) > 8_000).min_by_key(|s| s.len()).unwrap();
        let long = all.iter().max_by_key(|s| s.len()).unwrap();
        let run = |what: &str, s: &[i16]| {
            let t = Instant::now();
            let text = transcribe_with(&exe, s, &files).unwrap();
            println!("{what}: {} ms of sound in {} pieces -> {} words, {} characters in {} ms", wav::ms(s), wav::pieces(s).len(), text.split_whitespace().count(), text.chars().count(), t.elapsed().as_millis());
            text
        };
        let first = run("cold", short);
        assert!(!first.is_empty() && !first.contains('\u{FFFD}'));
        assert_eq!(run("warm", short), first);
        // Killed: started again, and none the worse.
        ENGINE.lock().unwrap().as_mut().unwrap().child.kill().unwrap();
        assert_eq!(run("after a crash", short), first);
        run("long", long);
        // A file that isn't an engine, through the process too.
        let e = transcribe_with(&exe, short, &(PathBuf::from(r"C:\Windows\System32\version.dll"), files.1.clone())).unwrap_err();
        println!("{e}");
        assert!(e.text.contains("isn't a speech engine"));
        assert!(ENGINE.lock().unwrap().is_none());
    }
}
