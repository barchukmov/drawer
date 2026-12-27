//! A recording as a file: 16 kHz, one channel, 16 bits, the only kind
//! written and read here. And whether there's anything to hear in one.

use std::io::Write as _;
use std::path::Path;

pub const RATE: u32 = 16_000;
const HEADER: usize = 44;

pub fn ms(samples: &[i16]) -> u64 {
    samples.len() as u64 * 1000 / RATE as u64
}

pub fn bytes(samples: &[i16]) -> Vec<u8> {
    let data = samples.len() as u32 * 2;
    let mut b = Vec::with_capacity(HEADER + data as usize);
    b.extend(b"RIFF");
    b.extend((data + 36).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes()); // PCM
    b.extend(1u16.to_le_bytes()); // channels
    b.extend(RATE.to_le_bytes());
    b.extend((RATE * 2).to_le_bytes()); // bytes a second
    b.extend(2u16.to_le_bytes()); // bytes a sample
    b.extend(16u16.to_le_bytes()); // bits
    b.extend(b"data");
    b.extend(data.to_le_bytes());
    b.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    b
}

/// The samples of a file's bytes. Chunks we don't know are skipped.
pub fn parse(b: &[u8]) -> Option<Vec<i16>> {
    if b.get(0..4)? != b"RIFF" || b.get(8..12)? != b"WAVE" {
        return None;
    }
    let (mut at, mut ours) = (12, false);
    loop {
        let len = u32::from_le_bytes(b.get(at + 4..at + 8)?.try_into().ok()?) as usize;
        let start = at + 8;
        match b.get(at..at + 4)? {
            b"fmt " => {
                let f = b.get(start..start + 16)?;
                ours = f[0..4] == [1, 0, 1, 0] && f[4..8] == RATE.to_le_bytes() && f[14..16] == [16, 0];
            }
            b"data" => {
                // A cut-off file still gives what it has.
                let data = &b[start..b.len().min(start.saturating_add(len))];
                return ours.then(|| data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect());
            }
            _ => {}
        }
        at = start.checked_add(len)?.checked_add(len % 2)?;
    }
}

/// Renamed into place, so a recording is there whole or not at all. It's on
/// disk before the list that names it.
pub fn write(path: &Path, samples: &[i16]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let whole = || {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&bytes(samples))?;
        file.sync_all()
    };
    whole().and_then(|()| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub fn read(path: &Path) -> Result<Vec<i16>, String> {
    let b = std::fs::read(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "The recording is gone.".to_string(),
        _ => format!("Could not read the recording: {e}"),
    })?;
    parse(&b).ok_or_else(|| "The recording can't be read.".into())
}

/// 20 ms, the piece loudness is measured over.
const FRAME: usize = RATE as usize / 50;
/// About -60 dB. Speech into a quiet microphone is ten times this; a muted
/// or blocked one gives zeros.
const QUIET: f32 = 33.;

/// How loud each 20 ms is, without a microphone's constant offset.
fn loudness(samples: &[i16]) -> Vec<f32> {
    let mean = samples.iter().map(|&s| s as f64).sum::<f64>() / samples.len().max(1) as f64;
    samples.chunks(FRAME).map(|f| (f.iter().map(|&s| (s as f64 - mean).powi(2)).sum::<f64>() / f.len() as f64).sqrt() as f32).collect()
}

/// Nothing to hear: less than a tenth of a second above the quiet.
pub fn silent(samples: &[i16]) -> bool {
    loudness(samples).iter().filter(|&&l| l > QUIET).count() < 5
}

/// The engine's time and memory grow with the square of the length (5 GB for
/// five minutes), so a long recording goes in pieces of `LONGEST` at most,
/// cut where it's quietest: between words.
const LONGEST: usize = 40 * RATE as usize;
const SHORTEST: usize = 20 * RATE as usize;

pub fn pieces(samples: &[i16]) -> Vec<&[i16]> {
    let mut out = Vec::new();
    let mut rest = samples;
    while rest.len() > LONGEST {
        // Leave the last piece long enough to make sense of.
        let to = LONGEST.min(rest.len() - SHORTEST / 2);
        let l = loudness(&rest[SHORTEST..to]);
        let quiet = |i: usize| l[i..(i + 15).min(l.len())].iter().sum::<f32>(); // over 0.3 s
        let best = (0..l.len().saturating_sub(14)).min_by(|&a, &b| quiet(a).total_cmp(&quiet(b))).unwrap_or(0);
        let (piece, more) = rest.split_at(SHORTEST + (best + 7) * FRAME);
        out.push(piece);
        rest = more;
    }
    out.push(rest);
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// `ms` of a 220 Hz tone.
    pub fn tone(ms: usize, loud: f32) -> Vec<i16> {
        (0..ms * RATE as usize / 1000).map(|i| ((i as f32 * 220. * std::f32::consts::TAU / RATE as f32).sin() * loud) as i16).collect()
    }

    #[test]
    fn written_and_read_back() {
        let s = vec![0, 1, -1, i16::MAX, i16::MIN, 300];
        let b = bytes(&s);
        assert_eq!(b.len(), 44 + 12);
        assert_eq!(parse(&b), Some(s.clone()));
        assert_eq!(parse(&b[..50]).map(|s| s.len()), Some(3)); // cut off
        // another program's, with a chunk more (of odd length)
        let mut other = b[..36].to_vec();
        other.extend(b"LIST\x03\0\0\0abc\0");
        other.extend(&b[36..]);
        assert_eq!(parse(&other), Some(s));
        let mut stereo = b.clone();
        stereo[22] = 2;
        assert_eq!(parse(&stereo), None);
        assert_eq!((parse(b""), parse(b"RIFFxxxxWAVE"), parse(&[0xFF; 80])), (None, None, None));
    }

    #[test]
    fn silence() {
        assert!(silent(&[]));
        assert!(silent(&vec![0; 16000]));
        assert!(silent(&vec![500; 16000])); // an offset isn't a sound
        assert!(silent(&tone(1000, 20.)));
        assert!(!silent(&tone(1000, 200.)));
        // one word in a long pause
        let mut s = vec![0; 160_000];
        s.extend(tone(200, 400.));
        assert!(!silent(&s));
        // a click isn't one
        let mut s = vec![0; 16000];
        s.extend(tone(30, 9000.));
        assert!(silent(&s));
    }

    #[test]
    fn long_ones_are_cut_in_the_pauses() {
        assert_eq!(pieces(&tone(39_000, 500.)).len(), 1);
        let mut s = tone(30_000, 500.);
        s.extend(vec![0; 16_000]); // a pause, from 30 to 31 s
        s.extend(tone(40_000, 500.));
        let p = pieces(&s);
        assert_eq!(p.concat(), s); // nothing lost
        assert!((30_000..=31_000).contains(&ms(p[0])), "{}", ms(p[0]));
        let long = tone(600_000, 500.);
        let p = pieces(&long);
        assert_eq!(p.concat(), long);
        assert!(p.iter().all(|x| x.len() <= LONGEST && x.len() >= SHORTEST / 2));
    }
}
