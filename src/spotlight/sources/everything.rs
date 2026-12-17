//! Files and folders from Everything, through its command-line client es.exe.

use crate::spotlight::item::{Item, Query};
use crate::spotlight::source::{Activation, Source};
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// The view that draws these items.
pub const KIND: &str = "file";
const NAME: &str = "everything";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TIMEOUT: Duration = Duration::from_secs(5);

/// What the view shows about a hit.
pub struct FileHit {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
}

pub struct Everything {
    es: PathBuf,
}

/// The es.exe to use: the setting, else next to Everything.exe, else on the
/// current PATH or in winget's folders (`winget install voidtools.Everything.Cli`).
pub fn es_path(s: &crate::settings::Settings) -> PathBuf {
    if !s.es_exe.trim().is_empty() {
        return s.es_exe.trim().trim_matches('"').into();
    }
    let beside = Path::new(&s.everything_exe).with_file_name("es.exe");
    if beside.exists() {
        return beside;
    }
    crate::tools::find_tool("es.exe").unwrap_or_else(|| "es.exe".into())
}

impl Everything {
    pub fn new(es: PathBuf) -> Self {
        Everything { es }
    }

    /// Runs es.exe and returns the paths it found. Results go through an
    /// export file rather than stdout: the file is UTF-8, while piped
    /// output would be in a code page that can't hold every file name.
    fn run_es(&self, query: &Query, cancel: &AtomicBool) -> Result<Vec<String>, String> {
        static N: AtomicU64 = AtomicU64::new(0);
        let out = std::env::temp_dir().join(format!("drawer-es-{}-{}.txt", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        // Not found when the bar started: look again, in case it was installed since.
        let es = if self.es.is_absolute() { self.es.clone() } else { crate::tools::find_tool("es.exe").unwrap_or_else(|| self.es.clone()) };
        let mut child = Command::new(&es)
            .arg("-n")
            .arg(query.limit.to_string())
            .arg("-export-txt")
            .arg(&out)
            .arg("-utf8-bom")
            // Everything's own search syntax, passed through untouched.
            .raw_arg(format!("-search* {}", query.text.trim()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => format!(
                    "es.exe not found ({}). Get Everything's command-line tool from voidtools.com/downloads and put es.exe next to Everything.exe, or set its path in Settings → Tools.",
                    es.display()
                ),
                _ => format!("Could not run es.exe: {e}"),
            })?;
        let start = Instant::now();
        let status = loop {
            if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
                break st;
            }
            if cancel.load(Ordering::Relaxed) || start.elapsed() > TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&out);
                return if cancel.load(Ordering::Relaxed) { Ok(Vec::new()) } else { Err("Everything took too long to answer.".into()) };
            }
            std::thread::sleep(Duration::from_millis(3));
        };
        let bytes = std::fs::read(&out).unwrap_or_default();
        let _ = std::fs::remove_file(&out);
        match status.code() {
            Some(0) => {}
            Some(8) => return Err("Everything isn't running. Start it and try again.".into()),
            Some(4 | 6) => return Err("es.exe didn't understand the search; it may be too old. Update it from voidtools.com.".into()),
            Some(c) => return Err(format!("es.exe failed (exit code {c}).")),
            None => return Err("es.exe was stopped.".into()),
        }
        let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned();
        Ok(text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
    }
}

impl Source for Everything {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, query: &Query, cancel: &AtomicBool) -> Result<Vec<Item>, String> {
        if query.text.trim().is_empty() {
            return Ok(Vec::new());
        }
        let paths = self.run_es(query, cancel)?;
        let mut items = Vec::with_capacity(paths.len());
        for (rank, p) in paths.into_iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let path = PathBuf::from(&p);
            let meta = std::fs::metadata(&path).ok();
            let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
            let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone());
            let subtitle = path.parent().map(|d| d.display().to_string()).unwrap_or_default();
            let hit = FileHit {
                size: meta.as_ref().filter(|m| m.is_file()).map(|m| m.len()),
                modified: meta.as_ref().and_then(|m| m.modified().ok()),
                is_dir,
                path,
            };
            items.push(Item { source: NAME, kind: KIND, id: p, title, subtitle, source_rank: rank, score: 0., data: Arc::new(hit) });
        }
        Ok(items)
    }

    fn activate(&self, item: &Item, how: Activation) -> Result<(), String> {
        let hit = item.data::<FileHit>().ok_or("not a file")?;
        match how {
            Activation::Open => open(&hit.path),
            Activation::Reveal => Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{}\"", hit.path.display()))
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("Could not open Explorer: {e}")),
        }
    }
}

/// Opens a file or folder the way double-clicking it in Explorer would.
fn open(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let w = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let file = w(&path.display().to_string());
    let dir = w(&path.parent().map(|d| d.display().to_string()).unwrap_or_default());
    let verb = w("open");
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), dir.as_ptr(), SW_SHOWNORMAL) };
    if r as isize > 32 { Ok(()) } else { Err(format!("Could not open {} (error {})", path.display(), r as isize)) }
}
