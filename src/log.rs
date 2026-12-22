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
            .map(|p| p.with_file_name("drawer.log"))
            .unwrap_or_else(|_| PathBuf::from("drawer.log"))
    });
}

/// Panics abort (`panic = "abort"`) and there is no console for the message:
/// it goes to the log, with the thread, the process's arguments and a backtrace.
pub fn catch_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let args: Vec<String> = std::env::args().skip(1).collect();
        let bt = std::backtrace::Backtrace::force_capture();
        write(&format!("PANIC in thread '{}' ({}): {info}\n{bt}", thread.name().unwrap_or("?"), args.join(" ")));
        default(info);
    }));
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
