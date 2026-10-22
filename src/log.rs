use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

static PATH: OnceLock<PathBuf> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();

pub fn init() {
    START.get_or_init(Instant::now);
    PATH.get_or_init(|| {
        std::env::current_exe()
            .map(|p| p.with_file_name("langswap.log"))
            .unwrap_or_else(|_| PathBuf::from("langswap.log"))
    });
}

pub fn write(msg: &str) {
    let Some(path) = PATH.get() else { return };
    let ms = START.get().map(|s| s.elapsed().as_millis()).unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[{ms:>8}] {msg}");
    }
}

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::write(&format!($($t)*)) };
}
