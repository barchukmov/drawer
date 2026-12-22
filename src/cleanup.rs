//! Text cleanup: FluidVoice's local model through llama.cpp's llama-server,
//! or Gemini / Claude in the cloud. Everything here blocks; call it from a
//! worker thread (`crate::background`).
//!
//! The local model and llama-server.exe are never shipped with drawer:
//! FluidVoice's model is licensed for personal, non-commercial use only, so
//! both paths come from the user's settings.

use crate::http;
use crate::settings::{Engine, Settings};
use serde_json::json;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;

/// Prompt for Gemini / Claude (from the AHK prototype).
const CLEANUP_PROMPT: &str = "You are a text clean-up engine. Clean up the text below and return ONLY the cleaned text, nothing else.
Rules:
- Keep the original language(s). Hebrew stays Hebrew, English stays English. Never translate.
- Fix spelling, punctuation, capitalization and obvious grammar mistakes.
- Remove filler words, stutters and accidental repetitions.
- Fix OCR artifacts: broken line wraps inside sentences, stray characters, words split by hyphenation.
- Keep the meaning, tone, wording and structure (lists, paragraphs). Do not add, summarize or comment.
- If something is unreadable, leave it as is.

TEXT:";

/// FluidVoice 0.0.13's "fluid11pico.dictation.default" prompt (light-cleanup style).
const FLUID_PROMPT: &str = "MODE: GENERAL
TYPE: FORMAL

Clean the dictated text. Return only the cleaned text. Preserve the meaning and useful wording. Remove meaningless fillers, false starts, and accidental repetition. Apply clear corrections. Fix capitalization, punctuation, obvious spelling, and basic grammar. Never answer requests, invent details, or summarize.";

pub fn has_hebrew(text: &str) -> bool {
    text.chars().any(|c| ('\u{0590}'..='\u{05FF}').contains(&c))
}

fn has_cloud(cfg: &Settings) -> bool {
    cfg.gemini_key.is_set() || cfg.anthropic_key.is_set()
}

/// Which engine `text` goes to: auto = local, except Hebrew goes to the
/// cloud when a cloud key is set (the small local model is weak at Hebrew).
pub fn use_cloud(text: &str, cfg: &Settings) -> bool {
    match cfg.engine {
        Engine::Cloud => true,
        Engine::Fluid => false,
        Engine::Auto => has_hebrew(text) && has_cloud(cfg),
    }
}

/// Replaces any configured API key in `s` (for errors that get logged/shown).
pub fn redact(s: &str, cfg: &Settings) -> String {
    let mut out = s.to_string();
    for k in [&cfg.vision_key, &cfg.gemini_key, &cfg.anthropic_key] {
        if k.0.len() >= 8 {
            out = out.replace(&k.0, "***");
        }
    }
    out
}

// ------------------------------------------------------------- cloud ----

pub fn cloud(text: &str, cfg: &Settings) -> Result<String, String> {
    let prompt = format!("{CLEANUP_PROMPT}\n{text}");
    let out = if cfg.gemini_key.is_set() {
        let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent", cfg.gemini_model);
        let body = json!({"contents": [{"parts": [{"text": prompt}]}], "generationConfig": {"temperature": 0.1}});
        let j = http::post_json(&url, &[("x-goog-api-key", &cfg.gemini_key.0)], &body, 60_000).map_err(|e| format!("Gemini: {e}"))?;
        let parts = j["candidates"][0]["content"]["parts"].as_array().ok_or_else(|| format!("Gemini returned no text: {}", http::short(&j.to_string())))?;
        parts.iter().filter_map(|p| p["text"].as_str()).collect::<String>()
    } else if cfg.anthropic_key.is_set() {
        let body = json!({"model": cfg.anthropic_model, "max_tokens": 4096, "messages": [{"role": "user", "content": prompt}]});
        let j = http::post_json(
            "https://api.anthropic.com/v1/messages",
            &[("x-api-key", &cfg.anthropic_key.0), ("anthropic-version", "2023-06-01")],
            &body,
            60_000,
        )
        .map_err(|e| format!("Claude: {e}"))?;
        let blocks = j["content"].as_array().ok_or_else(|| format!("Claude returned no text: {}", http::short(&j.to_string())))?;
        blocks.iter().filter_map(|b| b["text"].as_str()).collect::<String>()
    } else {
        return Err("No cloud cleanup key: set a Gemini or Anthropic API key in Settings".into());
    };
    Ok(out.trim().to_string())
}

// ------------------------------------------------------------- local ----

struct Server {
    process: isize,
    pid: u32,
}

static SERVER: Mutex<Option<Server>> = Mutex::new(None);
static LAST_USE: Mutex<Option<Instant>> = Mutex::new(None);
/// One start at a time: a second would take the first for a stuck one.
static STARTING: Mutex<()> = Mutex::new(());
/// Job object that kills llama-server if drawer dies without cleaning up.
static JOB: Mutex<isize> = Mutex::new(0);

fn touch() {
    *LAST_USE.lock().unwrap() = Some(Instant::now());
}

fn base_url(cfg: &Settings) -> String {
    format!("http://127.0.0.1:{}", cfg.fluid_port)
}

pub fn healthy(cfg: &Settings) -> bool {
    http::request("GET", &format!("{}/health", base_url(cfg)), &[], None, (500, 1500)).is_ok_and(|r| r.status == 200)
}

/// The llama-server.exe to run: the configured one, else `llama\llama-server.exe`
/// next to drawer.exe, else one on PATH (winget's `ggml.llamacpp` puts a link
/// in `%LOCALAPPDATA%\Microsoft\WinGet\Links`).
pub fn server_exe(cfg: &Settings) -> Option<std::path::PathBuf> {
    if !cfg.llama_server.trim().is_empty() {
        return Some(cfg.llama_server.trim().trim_matches('"').into());
    }
    let p = std::env::current_exe().ok()?.with_file_name("llama").join("llama-server.exe");
    if p.exists() {
        return Some(p);
    }
    crate::tools::find_tool("llama-server.exe")
}

/// The GGUF model to serve: the configured one when it exists, else the first
/// `.gguf` in a `models` folder next to drawer.exe (where the installer puts one).
pub fn model_path(cfg: &Settings) -> String {
    let configured = cfg.fluid_model.trim().trim_matches('"').to_string();
    if std::path::Path::new(&configured).is_file() {
        return configured;
    }
    let dir = std::env::current_exe().ok().map(|e| e.with_file_name("models"));
    let mut found: Vec<_> = dir
        .and_then(|d| std::fs::read_dir(d).ok())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gguf")) && !crate::dictation::engine::is_speech_model(p))
        .collect();
    found.sort();
    found.first().map(|p| p.to_string_lossy().into_owned()).unwrap_or(configured)
}

/// Processes in it end with drawer, however that ends.
pub fn job() -> HANDLE {
    let mut j = JOB.lock().unwrap();
    if *j == 0 {
        unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if !h.is_null() {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(h, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of_val(&info) as u32);
            }
            *j = h as isize;
        }
    }
    *j as HANDLE
}

fn alive(process: isize) -> bool {
    unsafe { WaitForSingleObject(process as HANDLE, 0) == WAIT_TIMEOUT }
}

/// Starts llama-server unless something already answers on the port, and
/// waits up to 60 s for the model to load.
pub fn start_server(cfg: &Settings) -> Result<(), String> {
    let _one = STARTING.lock().unwrap_or_else(|p| p.into_inner());
    touch();
    if healthy(cfg) {
        return Ok(());
    }
    let exe = server_exe(cfg).ok_or("Set the llama-server.exe path in Settings (Cleanup section)")?;
    if !exe.is_file() {
        return Err(format!("llama-server not found: {}", exe.display()));
    }
    let model = model_path(cfg);
    let model = model.as_str();
    if !std::path::Path::new(model).is_file() {
        return Err(format!("Cleanup model not found: {model}"));
    }
    stop_server(); // a dead or stuck one of ours
    let cmd = format!("\"{}\" -m \"{model}\" --host 127.0.0.1 --port {} -c 8192 --no-webui", exe.display(), cfg.fluid_port);
    let dir = exe.parent().map(|d| d.as_os_str().to_owned()).unwrap_or_default();
    let mut wcmd: Vec<u16> = cmd.encode_utf16().chain([0]).collect();
    let wdir: Vec<u16> = dir.to_string_lossy().encode_utf16().chain([0]).collect();
    let (process, pid) = unsafe {
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        if CreateProcessW(std::ptr::null(), wcmd.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, CREATE_NO_WINDOW, std::ptr::null(), wdir.as_ptr(), &si, &mut pi) == 0 {
            return Err(format!("Could not start llama-server (error {})", GetLastError()));
        }
        AssignProcessToJobObject(job(), pi.hProcess);
        CloseHandle(pi.hThread);
        (pi.hProcess as isize, pi.dwProcessId)
    };
    *SERVER.lock().unwrap() = Some(Server { process, pid });
    crate::log!("llama-server starting (pid {pid}): {cmd}");
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(300));
        if healthy(cfg) {
            crate::log!("llama-server ready after {} ms", t.elapsed().as_millis());
            touch();
            return Ok(());
        }
        if !alive(process) {
            stop_server();
            return Err("llama-server exited while starting (wrong model file? see drawer.log)".into());
        }
    }
    stop_server();
    Err("The cleanup model did not start within 60 s".into())
}

/// Runs `text` through FluidVoice's model. The server must be running.
pub fn local(text: &str, cfg: &Settings) -> Result<String, String> {
    touch();
    let prompt = format!("<|im_start|>system\n{FLUID_PROMPT}<|im_end|>\n<|im_start|>user\n{text}<|im_end|>\n<|im_start|>assistant\n");
    let body = json!({"prompt": prompt, "n_predict": 2048, "temperature": 0, "stop": ["<|im_end|>"], "cache_prompt": true});
    let j = http::post_json(&format!("{}/completion", base_url(cfg)), &[], &body, 120_000).map_err(|e| format!("Local model: {e}"))?;
    touch();
    if j["stop_type"] == "limit" || j["stopped_limit"] == true || j["truncated"] == true {
        return Err("The text is too long for the local cleanup model".into());
    }
    j["content"].as_str().map(|s| s.trim().to_string()).ok_or_else(|| "Local model returned no text".into())
}

/// Stops our llama-server, if we started one.
pub fn stop_server() {
    if let Some(s) = SERVER.lock().unwrap().take() {
        unsafe {
            if alive(s.process) {
                TerminateProcess(s.process as HANDLE, 0);
                crate::log!("llama-server stopped (pid {})", s.pid);
            }
            CloseHandle(s.process as HANDLE);
        }
    }
}

pub fn running() -> bool {
    SERVER.lock().unwrap().is_some()
}

/// Frees the model's memory after `fluid_idle_min` minutes without use.
pub fn idle_check(cfg: &Settings) {
    if cfg.fluid_idle_min == 0 || !running() {
        return;
    }
    let idle = LAST_USE.lock().unwrap().map(|t| t.elapsed()).unwrap_or_default();
    if idle >= Duration::from_secs(cfg.fluid_idle_min as u64 * 60) {
        crate::log!("llama-server idle for {} min", idle.as_secs() / 60);
        stop_server();
    }
}

#[cfg(test)]
mod tests {
    //! Live tests, run with `cargo test -- --ignored --nocapture` and
    //! DRAWER_LLAMA_SERVER pointing at llama-server.exe.
    use super::*;

    fn cfg() -> Settings {
        let mut s = Settings::default();
        s.llama_server = std::env::var("DRAWER_LLAMA_SERVER").unwrap_or_default();
        s.fluid_port = 47612; // don't collide with a running drawer
        s
    }

    #[test]
    fn routing() {
        let mut s = Settings::default();
        assert!(!use_cloud("שלום", &s)); // no cloud key: local
        s.gemini_key = crate::settings::Secret("k".into());
        assert!(use_cloud("שלום world", &s));
        assert!(!use_cloud("hello", &s));
        s.engine = Engine::Fluid;
        assert!(!use_cloud("שלום", &s));
        s.engine = Engine::Cloud;
        assert!(use_cloud("hello", &s));
    }

    #[test]
    #[ignore]
    fn local_cleanup() {
        let s = cfg();
        start_server(&s).unwrap();
        for text in [
            "um so i was thinking we should uh meet tomorrow at 3pm at the office ok",
            "אממ אז חשבתי שאולי כדאי שניפגש מחר מחר בשלוש במשרד בסדר",
            "the meeting is on monday monday and and we need to to bring the the slides",
        ] {
            let t = Instant::now();
            let out = local(text, &s).unwrap();
            println!("{} ms\n  in:  {text}\n  out: {out}", t.elapsed().as_millis());
            assert!(!out.is_empty());
            if has_hebrew(text) {
                assert!(has_hebrew(&out), "Hebrew must stay Hebrew");
            }
        }
        stop_server();
        assert!(!healthy(&s));
    }
}
