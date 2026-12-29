//! Records a microphone, on a thread of its own: the one that's chosen, or
//! Windows' default.
//!
//! waveIn rather than WASAPI: it converts whatever the device gives to
//! 16 kHz mono itself, and follows the default device.

use crate::platform::wide;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// Samples a second: what the speech engine takes.
pub const RATE: u32 = 16_000;
/// Recorded on after the stop: people let go on the last syllable.
const TAIL: Duration = Duration::from_millis(150);
/// Without a sound buffer for this long, the microphone is gone.
const GONE: Duration = Duration::from_secs(2);
/// 16 of 50 ms: the thread may be held up most of a second without a gap.
const BUFFERS: usize = 16;
const BUFFER: usize = RATE as usize / 20;

// windows-sys gates these behind its multimedia feature, and turning a
// feature on rebuilds GPUI.
#[repr(C, packed)]
struct WaveFormat {
    tag: u16,
    channels: u16,
    rate: u32,
    bytes_per_sec: u32,
    align: u16,
    bits: u16,
    extra: u16,
}

#[repr(C)]
struct WaveHdr {
    data: *mut i16,
    len: u32,
    recorded: u32,
    user: usize,
    flags: u32,
    loops: u32,
    next: *mut WaveHdr,
    reserved: usize,
}

const WAVE_MAPPER: u32 = u32::MAX;
const CALLBACK_EVENT: u32 = 0x5_0000;
const WHDR_DONE: u32 = 1;
const BAD_DEVICE: u32 = 2;
const NO_DRIVER: u32 = 6;
/// Messages: a device's endpoint id and its size in bytes, and which device is
/// the default.
const ENDPOINT_ID: u32 = 0x811;
const ENDPOINT_ID_SIZE: u32 = 0x812;
const PREFERRED: u32 = 0x2015;

#[link(name = "winmm", kind = "raw-dylib")]
extern "system" {
    fn waveInGetNumDevs() -> u32;
    fn waveInMessage(device: HANDLE, message: u32, a: usize, b: usize) -> u32;
    fn waveInOpen(h: *mut HANDLE, device: u32, format: *const WaveFormat, callback: usize, instance: usize, flags: u32) -> u32;
    fn waveInPrepareHeader(h: HANDLE, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveInUnprepareHeader(h: HANDLE, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveInAddBuffer(h: HANDLE, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveInStart(h: HANDLE) -> u32;
    fn waveInReset(h: HANDLE) -> u32;
    fn waveInClose(h: HANDLE) -> u32;
}

/// A microphone, or another input.
#[derive(Clone, PartialEq, Debug)]
pub struct Device {
    /// Windows' endpoint id: the same after a restart, or in another port's order.
    pub id: String,
    pub name: String,
}

/// waveIn knows a device by its number, which changes as others come and go.
fn id_of(number: u32) -> Option<String> {
    let device = number as usize as HANDLE;
    let mut bytes = 0u32;
    unsafe {
        if waveInMessage(device, ENDPOINT_ID_SIZE, &raw mut bytes as usize, 0) != 0 || bytes == 0 {
            return None;
        }
        let mut id = vec![0u16; (bytes as usize).div_ceil(2)];
        if waveInMessage(device, ENDPOINT_ID, id.as_mut_ptr() as usize, bytes as usize) != 0 {
            return None;
        }
        let len = id.iter().position(|&c| c == 0).unwrap_or(id.len());
        Some(String::from_utf16_lossy(&id[..len]))
    }
}

fn number_of(id: &str) -> Option<u32> {
    (0..unsafe { waveInGetNumDevs() }).find(|&n| id_of(n).is_some_and(|i| i.eq_ignore_ascii_case(id)))
}

/// Those that are connected.
pub fn devices() -> Vec<Device> {
    (0..unsafe { waveInGetNumDevs() }).filter_map(id_of).map(|id| Device { name: name_of(&id), id }).collect()
}

/// What Windows calls a device, also while it isn't connected. waveIn itself
/// cuts names off at 31 characters.
pub fn name_of(id: &str) -> String {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    // {0.0.1.00000000}.{its key}
    let own = id.rsplit_once('.').map_or(id, |(_, own)| own);
    let key = wide(&format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture\{own}\Properties"));
    let read = |name: &str| {
        let mut text = [0u16; 512];
        let mut bytes = std::mem::size_of_val(&text) as u32;
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), wide(name).as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), text.as_mut_ptr().cast(), &mut bytes) };
        let len = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        (r == 0 && len > 0).then(|| String::from_utf16_lossy(&text[..len]))
    };
    // What it is, and what it's part of.
    match (read("{a45c254e-df1c-4efd-8020-67d146a850e0},2"), read("{b3f8fa53-0004-438e-9003-51a46e139bfc},6")) {
        (Some(what), Some(of)) => format!("{what} ({of})"),
        (Some(name), None) | (None, Some(name)) => name,
        (None, None) => "Microphone".into(),
    }
}

/// The name of the one Windows has as its default, if there is any.
pub fn default_name() -> Option<String> {
    let (mut number, mut status) = (WAVE_MAPPER, 0u32);
    let r = unsafe { waveInMessage(WAVE_MAPPER as usize as HANDLE, PREFERRED, &raw mut number as usize, &raw mut status as usize) };
    if r != 0 || number == WAVE_MAPPER {
        return None;
    }
    id_of(number).map(|id| name_of(&id))
}

/// Of the one that's recorded for `device` (see [`Mic::open`]).
pub fn name(device: &str) -> Option<String> {
    if device.is_empty() { default_name() } else { Some(name_of(device)) }
}

/// Nothing comes from the device itself: even a silent room is louder. Muted, or an
/// input with nothing on it, may still flicker by a step or two.
pub fn no_sound(samples: &[i16]) -> bool {
    let (low, high) = samples.iter().fold((i16::MAX, i16::MIN), |(l, h), &s| (l.min(s), h.max(s)));
    samples.is_empty() || high as i32 - low as i32 <= 4
}

/// Why a recording ended.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum End {
    Stopped,
    TooLong,
    /// Unplugged, say; what came before is there.
    Gone,
}

/// How loud the last buffer was, 0 to 1000: for the toast.
static LOUD: AtomicU32 = AtomicU32::new(0);

pub fn loudness() -> f32 {
    LOUD.load(Ordering::Relaxed) as f32 / 1000.
}

/// From a quiet room (0) to talking up (1), as ears take it.
fn loudness_of(samples: &[i16]) -> f32 {
    let sum: f64 = samples.iter().map(|&s| (s as f64).powi(2)).sum();
    let rms = (sum / samples.len().max(1) as f64).sqrt() / 32768.;
    ((20. * rms.max(1e-6).log10() + 52.) / 34.).clamp(0., 1.) as f32
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// Anything came that isn't [`no_sound`].
    sound: AtomicBool,
    samples: Mutex<Vec<i16>>,
}

/// A recording under way.
pub struct Mic {
    device: String,
    shared: Arc<Shared>,
    end: Receiver<Result<End, Failure>>,
}

pub enum News {
    /// It hears now.
    Started,
    /// It ended without being told to.
    Ended,
}

impl Mic {
    /// `device`: a [`Device::id`], or empty for Windows' default.
    /// Returns at once. After `longest` it stops by itself. `news` is called on the recording's thread.
    pub fn open(device: &str, longest: Duration, news: impl Fn(News) + Send + 'static) -> Result<Mic, String> {
        let shared = Arc::new(Shared::default());
        let (tx, end) = channel();
        let s = shared.clone();
        let id = device.to_string();
        std::thread::Builder::new()
            .name("microphone".into())
            .spawn(move || {
                let r = record(&s, &id, longest, || news(News::Started));
                let by_itself = r != Ok(End::Stopped);
                let _ = tx.send(r);
                if by_itself {
                    news(News::Ended);
                }
            })
            .map_err(|e| format!("Could not start recording: {e}"))?;
        Ok(Mic { device: device.into(), shared, end })
    }

    /// One that hears nothing, and uses no device.
    #[cfg(test)]
    pub fn fake() -> Mic {
        Mic { device: String::new(), shared: Arc::default(), end: channel().1 }
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    /// Whether any sound came so far.
    pub fn has_sound(&self) -> bool {
        self.shared.sound.load(Ordering::Relaxed)
    }

    /// Only asks; [`Mic::finish`] gets what was recorded.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
    }

    /// Waits for the last buffers. Blocks: not on the tray's thread.
    pub fn finish(self) -> Result<(Vec<i16>, End), Failure> {
        self.stop();
        // A driver that hangs doesn't take what it gave before with it.
        let end = self.end.recv_timeout(Duration::from_secs(5)).unwrap_or(Ok(End::Gone))?;
        let samples = std::mem::take(&mut *self.shared.samples.lock().unwrap_or_else(|p| p.into_inner()));
        Ok((samples, end))
    }
}

/// Nobody can stop it any more, so it isn't left recording.
impl Drop for Mic {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    NoDevice,
    /// The chosen one, by name.
    NotConnected(String),
    Driver(u32),
}

fn problem(what: &str, code: u32) -> Failure {
    crate::log!("microphone: {what} failed ({code})");
    if code == BAD_DEVICE || code == NO_DRIVER || unsafe { waveInGetNumDevs() } == 0 {
        return Failure::NoDevice;
    }
    Failure::Driver(code)
}

/// Records into `shared` until told to stop.
fn record(shared: &Shared, device: &str, longest: Duration, started: impl FnOnce()) -> Result<End, Failure> {
    struct Event(HANDLE);
    impl Drop for Event {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
    const SIZE: u32 = std::mem::size_of::<WaveHdr>() as u32;
    let number = match device {
        "" => WAVE_MAPPER,
        id => number_of(id).ok_or_else(|| {
            crate::log!("microphone: the chosen one isn't connected");
            Failure::NotConnected(name_of(id))
        })?,
    };
    let format = WaveFormat { tag: 1, channels: 1, rate: RATE, bytes_per_sec: RATE * 2, align: 2, bits: 16, extra: 0 };
    let mut data = vec![0i16; BUFFER * BUFFERS];
    let base = data.as_mut_ptr();
    let mut hdrs: Vec<WaveHdr> = (0..BUFFERS)
        .map(|i| WaveHdr { data: unsafe { base.add(i * BUFFER) }, len: BUFFER as u32 * 2, recorded: 0, user: 0, flags: 0, loops: 0, next: std::ptr::null_mut(), reserved: 0 })
        .collect();
    // The driver writes to these behind the compiler's back: only through
    // pointers, and volatile.
    let hdr = hdrs.as_mut_ptr();
    unsafe {
        let event = Event(CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()));
        let mut h: HANDLE = std::ptr::null_mut();
        let r = waveInOpen(&mut h, number, &format, event.0 as usize, 0, CALLBACK_EVENT);
        if r != 0 {
            return Err(problem("opening", r));
        }
        for i in 0..BUFFERS {
            waveInPrepareHeader(h, hdr.add(i), SIZE);
            waveInAddBuffer(h, hdr.add(i), SIZE);
        }
        let done = |i: usize| (&raw const (*hdr.add(i)).flags).read_volatile() & WHDR_DONE != 0;
        let take = |i: usize| {
            let n = (&raw const (*hdr.add(i)).recorded).read_volatile() as usize / 2;
            let new = std::slice::from_raw_parts((*hdr.add(i)).data, n.min(BUFFER));
            LOUD.store((loudness_of(new) * 1000.) as u32, Ordering::Relaxed);
            if !no_sound(new) {
                shared.sound.store(true, Ordering::Relaxed);
            }
            shared.samples.lock().unwrap_or_else(|p| p.into_inner()).extend_from_slice(new);
        };
        let r = waveInStart(h);
        let mut next = 0;
        let mut result = if r == 0 { Ok(End::Stopped) } else { Err(problem("starting", r)) };
        LOUD.store(0, Ordering::Relaxed);
        if r == 0 {
            started();
            let (t0, mut heard) = (Instant::now(), Instant::now());
            let mut stop_at = None;
            loop {
                WaitForSingleObject(event.0, 20);
                while done(next) {
                    take(next);
                    heard = Instant::now();
                    // Prepared once, a buffer can go round again. Emptied, or
                    // the last round could count what's left in it again.
                    (&raw mut (*hdr.add(next)).recorded).write_volatile(0);
                    waveInAddBuffer(h, hdr.add(next), SIZE);
                    next = (next + 1) % BUFFERS;
                }
                if shared.stop.load(Ordering::SeqCst) && Instant::now() >= *stop_at.get_or_insert_with(|| Instant::now() + TAIL) {
                    break;
                }
                if t0.elapsed() >= longest {
                    result = Ok(End::TooLong);
                    break;
                }
                if heard.elapsed() >= GONE {
                    crate::log!("microphone: nothing comes any more after {} ms", t0.elapsed().as_millis());
                    result = Ok(End::Gone);
                    break;
                }
            }
        }
        // Gives every buffer back, the one being filled with what it has.
        waveInReset(h);
        for i in (0..BUFFERS).map(|i| (next + i) % BUFFERS).take_while(|&i| done(i)) {
            take(i);
        }
        for i in 0..BUFFERS {
            waveInUnprepareHeader(h, hdr.add(i), SIZE);
        }
        if waveInClose(h) != 0 {
            // It may still write to them.
            crate::log!("microphone: could not close");
            std::mem::forget((data, hdrs));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laid_out_as_windows_has_them() {
        assert_eq!((std::mem::size_of::<WaveFormat>(), std::mem::size_of::<WaveHdr>()), (18, 48));
    }

    #[test]
    fn a_dead_input_is_not_a_quiet_room() {
        // As a USB interface with nothing plugged in gives it.
        assert!(no_sound(&[]) && no_sound(&[0; 800]) && no_sound(&[-1, 0, 1, 0]) && no_sound(&[300; 800]));
        assert!(!no_sound(&[0, 12, -9, 4]) && !no_sound(&[i16::MIN, i16::MAX]));
    }

    #[test]
    fn a_microphone_that_is_gone_is_not_swapped_for_another() {
        let id = "{0.0.1.00000000}.{00000000-0000-0000-0000-000000000000}";
        let r = record(&Shared::default(), id, Duration::ZERO, || panic!("it recorded"));
        assert_eq!(r, Err(Failure::NotConnected("Microphone".into())));
    }

    /// Whatever this PC has, each is found again by its id.
    #[test]
    fn devices_are_found_by_id() {
        for d in devices() {
            assert!(number_of(&d.id).is_some() && !d.name.is_empty(), "{d:?}");
        }
    }

    #[test]
    fn a_hanging_driver_keeps_what_came_before() {
        let (tx, end) = channel();
        let shared = Arc::new(Shared::default());
        shared.samples.lock().unwrap().extend([1, 2, 3]);
        drop(tx); // no answer
        assert_eq!(Mic { device: String::new(), shared, end }.finish(), Ok((vec![1, 2, 3], End::Gone)));
    }
}
