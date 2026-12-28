//! Records the default microphone, on a thread of its own.
//!
//! waveIn rather than WASAPI: it converts whatever the device gives to
//! 16 kHz mono itself, and follows the default device.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// Samples a second: what the speech engine takes.
pub const RATE: u32 = 16_000;
/// Longer recordings stop here, and are turned into text.
const LONGEST: Duration = Duration::from_secs(10 * 60);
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

#[link(name = "winmm", kind = "raw-dylib")]
extern "system" {
    fn waveInGetNumDevs() -> u32;
    fn waveInOpen(h: *mut HANDLE, device: u32, format: *const WaveFormat, callback: usize, instance: usize, flags: u32) -> u32;
    fn waveInPrepareHeader(h: HANDLE, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveInUnprepareHeader(h: HANDLE, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveInAddBuffer(h: HANDLE, hdr: *mut WaveHdr, size: u32) -> u32;
    fn waveInStart(h: HANDLE) -> u32;
    fn waveInReset(h: HANDLE) -> u32;
    fn waveInClose(h: HANDLE) -> u32;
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
    samples: Mutex<Vec<i16>>,
}

/// A recording under way.
pub struct Mic {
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
    /// Returns at once; `news` is called on the recording's thread.
    pub fn open(news: impl Fn(News) + Send + 'static) -> Result<Mic, String> {
        let shared = Arc::new(Shared::default());
        let (tx, end) = channel();
        let s = shared.clone();
        std::thread::Builder::new()
            .name("microphone".into())
            .spawn(move || {
                let r = record(&s, || news(News::Started));
                let by_itself = r != Ok(End::Stopped);
                let _ = tx.send(r);
                if by_itself {
                    news(News::Ended);
                }
            })
            .map_err(|e| format!("Could not start recording: {e}"))?;
        Ok(Mic { shared, end })
    }

    /// One that hears nothing, and uses no device.
    #[cfg(test)]
    pub fn fake() -> Mic {
        Mic { shared: Arc::default(), end: channel().1 }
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

#[derive(Debug, PartialEq)]
pub enum Failure {
    NoDevice,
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
fn record(shared: &Shared, started: impl FnOnce()) -> Result<End, Failure> {
    struct Event(HANDLE);
    impl Drop for Event {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
    const SIZE: u32 = std::mem::size_of::<WaveHdr>() as u32;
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
        let r = waveInOpen(&mut h, WAVE_MAPPER, &format, event.0 as usize, 0, CALLBACK_EVENT);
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
                if t0.elapsed() >= LONGEST {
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
    fn loudness_goes_from_silence_to_speech() {
        assert_eq!((loudness_of(&[]), loudness_of(&[0; 800])), (0., 0.));
        let (quiet, loud) = (loudness_of(&[600; 800]), loudness_of(&[4000; 800]));
        assert!(0. < quiet && quiet < loud && loud < 1.0001, "{quiet} {loud}");
    }

    #[test]
    fn laid_out_as_windows_has_them() {
        assert_eq!((std::mem::size_of::<WaveFormat>(), std::mem::size_of::<WaveHdr>()), (18, 48));
    }

    #[test]
    fn a_hanging_driver_keeps_what_came_before() {
        let (tx, end) = channel();
        let shared = Arc::new(Shared::default());
        shared.samples.lock().unwrap().extend([1, 2, 3]);
        drop(tx); // no answer
        assert_eq!(Mic { shared, end }.finish(), Ok((vec![1, 2, 3], End::Gone)));
    }
}
