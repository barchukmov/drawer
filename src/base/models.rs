//! Where the speech engine and the models are when none is chosen: next to
//! drawer.exe, or where FluidVoice puts them. Drawer brings none of them.

use std::io::Read as _;
use std::path::{Path, PathBuf};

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
fn is_speech_model(path: &Path) -> bool {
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
pub fn speech_engine() -> Option<PathBuf> {
    let ours = beside("parakeet").join("parakeet.dll");
    if ours.is_file() { Some(ours) } else { newest_dll(&env("LOCALAPPDATA").join(r"FluidVoice\Runtimes\parakeet-cpp")) }
}

/// The same for the speech model (`models\`).
pub fn speech_model() -> Option<PathBuf> {
    let theirs = env("APPDATA").join(r"com.altic.fluidvoice.windows\models");
    model_in(&beside("models")).or_else(|| model_in(&theirs.join("fluid-speech-mini"))).or_else(|| list(&theirs).iter().find_map(|d| model_in(d)))
}

/// The clean-up model FluidVoice brings.
pub fn default_cleanup_model() -> String {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_default();
    format!("{base}\\FluidVoice\\FluidIntelligence\\Models\\fluid-1.1-pico-q4_k_m.gguf")
}

/// The GGUF model to serve when none is chosen: FluidVoice's, else the first
/// `.gguf` in a `models` folder next to drawer.exe (where the installer puts one).
pub fn cleanup_model() -> Option<PathBuf> {
    let theirs = PathBuf::from(default_cleanup_model());
    if theirs.is_file() {
        return Some(theirs);
    }
    let dir = std::env::current_exe().ok()?.with_file_name("models");
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gguf")) && !is_speech_model(p))
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
