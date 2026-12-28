//! Plays a dictation's recording: one at a time, or none.

use futures::channel::oneshot;
use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};

/// What plays, as the window has it. It's stopped by asking for the same one
/// again; another one takes its place.
pub struct Playback {
    to: mpsc::Sender<Order>,
    playing: Option<Playing>,
    turn: u64,
}

struct Playing {
    /// The dictation's `Row::id`.
    row: String,
    /// The same recording can be played again: the end of the first time isn't
    /// that of the second.
    turn: u64,
}

/// It was asked to play. Nothing says when it ends, but the entry says how long
/// it is: whoever waits that long tells [`Playback::ended`].
pub struct Started {
    pub turn: u64,
    /// Whether it could be played.
    pub heard: oneshot::Receiver<Result<(), String>>,
}

impl Playback {
    pub fn new() -> Playback {
        Playback::on(sound().clone())
    }

    fn on(to: mpsc::Sender<Order>) -> Playback {
        Playback { to, playing: None, turn: 0 }
    }

    /// The `Row::id` of what's playing.
    pub fn playing(&self) -> Option<&str> {
        self.playing.as_ref().map(|p| p.row.as_str())
    }

    /// Plays the recording of this row, or stops it if it's the one playing.
    pub fn toggle(&mut self, row: &str, file: PathBuf) -> Option<Started> {
        if self.playing() == Some(row) {
            self.stop();
            return None;
        }
        let (done, heard) = oneshot::channel();
        let _ = self.to.send((Some(file), Some(done)));
        self.turn += 1;
        self.playing = Some(Playing { row: row.into(), turn: self.turn });
        Some(Started { turn: self.turn, heard })
    }

    pub fn stop(&mut self) {
        if self.playing.take().is_some() {
            let _ = self.to.send((None, None));
        }
    }

    /// That one is over, or never began. False if it isn't what's playing.
    pub fn ended(&mut self, turn: u64) -> bool {
        self.playing.take_if(|p| p.turn == turn).is_some()
    }
}

/// A file to play, or none to stop; and who waits to hear how it went.
type Order = (Option<PathBuf>, Option<oneshot::Sender<Result<(), String>>>);

/// The one thread that plays: opening a file may block, and a stop must not
/// get ahead of the play before it.
fn sound() -> &'static mpsc::Sender<Order> {
    static SOUND: OnceLock<mpsc::Sender<Order>> = OnceLock::new();
    SOUND.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Order>();
        std::thread::spawn(move || {
            for (file, done) in rx {
                let result = play_now(file);
                if let Some(done) = done {
                    let _ = done.send(result);
                }
            }
        });
        tx
    })
}

/// Starts `file` and returns while it plays; none stops what's playing.
fn play_now(file: Option<PathBuf>) -> Result<(), String> {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    let Some(file) = file else {
        unsafe { PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0) };
        return Ok(());
    };
    // Asked first: playing in the background, it may not say.
    if !file.is_file() {
        return Err("The recording is gone.".into());
    }
    let name = crate::platform::wide(&file);
    if unsafe { PlaySoundW(name.as_ptr(), std::ptr::null_mut(), SND_FILENAME | SND_ASYNC | SND_NODEFAULT) } == 0 {
        return Err("The recording couldn't be played.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the thread was asked for since: a file, or "-" to stop.
    fn asked(rx: &mpsc::Receiver<Order>) -> Vec<String> {
        rx.try_iter().map(|(file, _)| file.map_or("-".into(), |f| f.to_string_lossy().into_owned())).collect()
    }

    #[test]
    fn one_plays_at_a_time() {
        let (tx, rx) = mpsc::channel();
        let mut p = Playback::on(tx);
        p.stop();
        assert_eq!((p.playing(), asked(&rx)), (None, vec![]));
        let first = p.toggle("dictation:1", "1.wav".into()).unwrap();
        assert_eq!((p.playing(), asked(&rx)), (Some("dictation:1"), vec!["1.wav".into()]));
        // The same again stops it.
        assert!(p.toggle("dictation:1", "1.wav".into()).is_none());
        assert_eq!((p.playing(), asked(&rx)), (None, vec!["-".into()]));

        // Another one takes its place: that isn't stopped as the first would end.
        let again = p.toggle("dictation:1", "1.wav".into()).unwrap();
        let second = p.toggle("dictation:2", "2.wav".into()).unwrap();
        assert_eq!(asked(&rx), ["1.wav", "2.wav"]);
        assert!(!p.ended(first.turn) && !p.ended(again.turn));
        assert_eq!(p.playing(), Some("dictation:2"));
        assert!(p.ended(second.turn));
        assert_eq!((p.playing(), asked(&rx)), (None, vec![]));
    }

    #[test]
    fn a_recording_that_is_gone_says_so() {
        let gone = std::env::temp_dir().join(format!("drawer-test-no-recording-{}.wav", std::process::id()));
        assert_eq!(play_now(Some(gone)), Err("The recording is gone.".into()));
    }
}
