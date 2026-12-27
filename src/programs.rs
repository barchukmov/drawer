//! Every program (and engine or model file) Drawer uses but doesn't bring:
//! one list, for finding them, for saying one is missing, and for choosing
//! them in Settings, where the Programs page shows them all. Needing another
//! one is adding a [`Program`] here and to [`ALL`], and its place in `settings`.
//!
//! Each has a path in the settings. Empty means Drawer looks for it itself;
//! a path that's set is used as it is, so a wrong one is an error, never
//! quietly something else.

use crate::base::{messages::Page, notices::{Button, Problem}};
use crate::settings::{self, Settings};
use crate::tools::find_tool;
use std::path::{Path, PathBuf};

pub struct Program {
    pub name: &'static str,
    /// The file to choose, or what kind of file.
    pub file: &'static str,
    /// The extension a chosen file must have.
    pub ext: &'static str,
    pub get: fn(&Settings) -> &String,
    pub set: fn(&mut Settings, String),
    /// Where it is when no path is set.
    auto: fn() -> Option<PathBuf>,
    /// How to get it, when it's nowhere.
    install: &'static str,
}

pub static EVERYTHING: Program = Program {
    name: "Everything",
    file: "Everything.exe",
    ext: "exe",
    get: |s| &s.everything_exe,
    set: |s, v| s.everything_exe = v,
    auto: || first([default_everything(), under("ProgramFiles(x86)", r"Everything\Everything.exe")]).or_else(|| find_tool("Everything.exe")),
    install: "In a terminal: winget install voidtools.Everything",
};

pub static SEVEN_ZIP: Program = Program {
    name: "7-Zip",
    file: "7zG.exe",
    ext: "exe",
    get: |s| &s.seven_zip,
    set: |s, v| s.seven_zip = v,
    auto: || first([default_seven_zip(), under("ProgramFiles(x86)", r"7-Zip\7zG.exe")]).or_else(|| find_tool("7zG.exe")),
    install: "In a terminal: winget install 7zip.7zip",
};

pub static ZED: Program = Program {
    name: "Zed",
    file: "Zed.exe",
    ext: "exe",
    get: |s| &s.zed_exe,
    set: |s, v| s.zed_exe = v,
    // Not on PATH: the zed.exe there is its command line tool.
    auto: || first([default_zed(), under("ProgramFiles", r"Zed\Zed.exe")]),
    install: "In a terminal: winget install ZedIndustries.Zed",
};

pub static FFMPEG: Program = Program {
    name: "FFmpeg",
    file: "ffmpeg.exe",
    ext: "exe",
    get: |s| &s.ffmpeg_exe,
    set: |s, v| s.ffmpeg_exe = v,
    auto: || find_tool("ffmpeg.exe"),
    install: "In a terminal: winget install Gyan.FFmpeg",
};

pub static YT_DLP: Program = Program {
    name: "yt-dlp",
    file: "yt-dlp.exe",
    ext: "exe",
    get: |s| &s.yt_dlp_exe,
    set: |s, v| s.yt_dlp_exe = v,
    auto: || find_tool("yt-dlp.exe"),
    install: "In a terminal: winget install yt-dlp.yt-dlp",
};

pub static NODE: Program = Program {
    name: "Node.js",
    file: "node.exe",
    ext: "exe",
    get: |s| &s.node_exe,
    set: |s, v| s.node_exe = v,
    auto: || find_tool("node.exe"),
    install: "In a terminal: winget install OpenJS.NodeJS.LTS",
};

pub static LLAMA_SERVER: Program = Program {
    name: "llama.cpp",
    file: "llama-server.exe",
    ext: "exe",
    get: |s| &s.llama_server,
    set: |s, v| s.llama_server = v,
    auto: || first([beside_us(r"llama\llama-server.exe")]).or_else(|| find_tool("llama-server.exe")),
    install: "In a terminal: winget install ggml.llamacpp",
};

pub static CLEANUP_MODEL: Program = Program {
    name: "Cleanup model",
    file: ".gguf",
    ext: "gguf",
    get: |s| &s.fluid_model,
    set: |s, v| s.fluid_model = v,
    auto: crate::cleanup::own_model,
    install: "Choose its .gguf file",
};

pub static SPEECH_ENGINE: Program = Program {
    name: "Speech engine",
    file: "parakeet.dll",
    ext: "dll",
    get: |s| &s.speech_dll,
    set: |s, v| s.speech_dll = v,
    auto: crate::dictation::engine::own_dll,
    install: "Install FluidVoice, or choose a parakeet.dll",
};

pub static SPEECH_MODEL: Program = Program {
    name: "Speech model",
    file: ".gguf",
    ext: "gguf",
    get: |s| &s.speech_model,
    set: |s, v| s.speech_model = v,
    auto: crate::dictation::engine::own_model,
    install: "Get one in FluidVoice, or choose its .gguf file",
};

/// As the Programs page lists them.
pub static ALL: [(&str, &[&Program]); 2] = [
    ("Programs", &[&EVERYTHING, &SEVEN_ZIP, &ZED, &FFMPEG, &YT_DLP, &NODE, &LLAMA_SERVER]),
    ("Engines and models", &[&CLEANUP_MODEL, &SPEECH_ENGINE, &SPEECH_MODEL]),
];

impl Program {
    /// What Settings calls it.
    pub fn title(&self) -> String {
        format!("{} ({})", self.name, self.file)
    }

    /// The path that's set, without the quotes of Explorer's "Copy as path".
    fn chosen(&self, s: &Settings) -> Option<PathBuf> {
        let p = (self.get)(s).trim().trim_matches('"');
        (!p.is_empty()).then(|| p.into())
    }

    /// The file to use. The error is for the user, and says where to fix it.
    /// It may look through many folders: not for a UI thread.
    pub fn find(&self, s: &Settings) -> Result<PathBuf, Problem> {
        match self.chosen(s) {
            Some(p) if p.is_file() => Ok(p),
            Some(p) => Err(Problem::new(format!("{} not found: {}.", self.name, p.display()), Button::Settings(Page::Programs))),
            None => (self.auto)().ok_or_else(|| Problem::new(format!("{} isn't installed\n{}.", self.name, self.install), Button::Settings(Page::Programs))),
        }
    }

    /// [`find`](Self::find) with the settings as saved, for where they aren't
    /// at hand. Works in every one of our processes.
    pub fn locate(&self) -> Result<PathBuf, Problem> {
        self.find(&settings::load())
    }
}

/// ffprobe, which comes with FFmpeg: the one beside it, else any.
pub fn ffprobe() -> Result<PathBuf, Problem> {
    let beside = FFMPEG.locate()?.with_file_name("ffprobe.exe");
    if beside.is_file() {
        return Ok(beside);
    }
    find_tool("ffprobe.exe").ok_or_else(|| Problem::new(format!("ffprobe.exe not found next to FFmpeg: {}.", beside.display()), Button::Settings(Page::Programs)))
}

/// Everything's path, also when it isn't there: a shortcut to it is saved
/// by path. It may look through many folders.
pub fn everything_path(s: &Settings) -> PathBuf {
    chosen_everything(s).unwrap_or_else(find_everything)
}

/// The path that's set for it. Looks at nothing but the settings.
pub fn chosen_everything(s: &Settings) -> Option<PathBuf> {
    EVERYTHING.chosen(s)
}

/// Where it is when no path is set, or would be.
pub fn find_everything() -> PathBuf {
    (EVERYTHING.auto)().unwrap_or_else(default_everything)
}

/// A saved path, or nothing when it's only where the program is by default:
/// Drawer used to save those as if they had been chosen.
pub fn saved_path(v: &str, default: &Path) -> String {
    if Path::new(v).as_os_str().eq_ignore_ascii_case(default) { String::new() } else { v.into() }
}

pub fn default_everything() -> PathBuf {
    under("ProgramFiles", r"Everything\Everything.exe")
}

pub fn default_seven_zip() -> PathBuf {
    under("ProgramFiles", r"7-Zip\7zG.exe")
}

pub fn default_zed() -> PathBuf {
    under("LOCALAPPDATA", r"Programs\Zed\Zed.exe")
}

/// In the folder an environment variable names.
fn under(var: &str, rest: &str) -> PathBuf {
    let folder = std::env::var_os(var).unwrap_or_else(|| if var == "ProgramFiles" { r"C:\Program Files".into() } else { Default::default() });
    Path::new(&folder).join(rest)
}

fn beside_us(rest: &str) -> PathBuf {
    std::env::current_exe().map(|e| e.with_file_name(rest)).unwrap_or_default()
}

fn first<const N: usize>(paths: [PathBuf; N]) -> Option<PathBuf> {
    paths.into_iter().find(|p| p.is_absolute() && p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> impl Iterator<Item = &'static Program> {
        ALL.iter().flat_map(|(_, programs)| programs.iter().copied())
    }

    #[test]
    fn a_chosen_path_is_used_as_it_is() {
        let me = std::env::current_exe().unwrap();
        for p in all() {
            let mut s = Settings::default();
            assert!((p.get)(&s).is_empty(), "{}", p.name);
            (p.set)(&mut s, format!("\"{}\"", me.display()));
            assert_eq!(p.find(&s).as_ref(), Ok(&me), "{}", p.name);
            // Never another one instead of a wrong path.
            (p.set)(&mut s, r"C:\gone\x.exe".into());
            let error = p.find(&s).unwrap_err();
            assert_eq!(error.button, Some(Button::Settings(Page::Programs)));
            assert_eq!(error.to_string(), format!(r"{} not found: C:\gone\x.exe. See Settings → Programs.", p.name));
        }
    }

    #[test]
    fn each_has_its_own_setting() {
        let mut s = Settings::default();
        for p in all() {
            (p.set)(&mut s, p.title());
        }
        for p in all() {
            assert_eq!((p.get)(&s), &p.title());
        }
    }

    /// Run: cargo test finds_what_is_here -- --ignored --nocapture
    #[test]
    #[ignore = "prints what this PC has"]
    fn finds_what_is_here() {
        for p in all() {
            println!("{}: {:?}", p.title(), p.find(&Settings::default()));
        }
        println!("ffprobe: {:?}", ffprobe());
    }
}
