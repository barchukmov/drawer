//! Opening Zed and Windows Terminal as administrator without a UAC prompt
//! each time, while drawer itself stays unelevated (an elevated drawer can't
//! talk to Everything, and the updater restarts it unelevated anyway).
//!
//! A one-time setup, approved with one UAC prompt, copies drawer.exe to
//! `%ProgramFiles%\Drawer\drawer-elevate.exe` and registers a scheduled task
//! that runs it with highest privileges. To launch, drawer writes a request
//! file and starts the task; the helper reads and deletes the request and
//! opens only a Zed.exe signed by Zed Industries, or the installed Windows
//! Terminal, with existing absolute paths as the only arguments.
//!
//! The helper lives in Program Files because anything a user process can
//! rewrite must never run elevated. The updater can't refresh it (that needs
//! admin), so its part is kept small and versioned by `PROTOCOL`.

use crate::platform::wide;
use std::ffi::c_void;
use std::os::windows::io::FromRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Cryptography::{CertGetNameStringW, CERT_NAME_ATTR_TYPE};
use windows_sys::Win32::Security::WinTrust::*;
use windows_sys::Win32::Security::{GetSidIdentifierAuthority, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenElevation, TokenUser, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY, SW_HIDE};

use crate::log;

/// `drawer.exe --setup-elevation <user SID>`, run elevated: installs the helper and the task.
pub const SETUP: &str = "--setup-elevation";
/// `drawer.exe --remove-elevation`, run elevated: removes them.
pub const REMOVE: &str = "--remove-elevation";
/// What the task runs: the helper takes one request and exits.
pub const LAUNCH: &str = "--elevated-launch";

const TASK: &str = r"\Drawer\Elevated launch";
const HELPER: &str = "drawer-elevate.exe";
/// Holds the installed helper's `PROTOCOL`, written last by the setup.
const PROTOCOL_FILE: &str = "protocol.txt";
/// Bump when the request format or the helper's checks change, so Settings
/// asks for the setup again (the old helper would refuse new requests).
const PROTOCOL: u32 = 1;
/// A request older than this is stale and refused.
const MAX_AGE_SECS: u64 = 60;
/// Zed's Authenticode signer, normalized (see `normalize_name`).
const ZED_SIGNER: &str = "zed industries inc";
const TERMINAL_PREFIX: &str = "Microsoft.WindowsTerminal_";
/// Microsoft's publisher id; only Microsoft can sign a package with it.
const TERMINAL_PUBLISHER: &str = "__8wekyb3d8bbwe";
const TERMINAL_FAMILY: &str = "Microsoft.WindowsTerminal_8wekyb3d8bbwe";

// ---------------------------------------------------------------- paths

pub(crate) fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let mut p: *mut u16 = null_mut();
        let hr = SHGetKnownFolderPath(id, 0, null_mut(), &mut p);
        let mut s = String::new();
        if hr >= 0 && !p.is_null() {
            let n = (0..).take_while(|&i| *p.add(i) != 0).count();
            s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        }
        if !p.is_null() {
            CoTaskMemFree(p as *const c_void);
        }
        (!s.is_empty()).then(|| PathBuf::from(s))
    }
}

/// `%ProgramFiles%\Drawer`: admin-only, so the helper can't be swapped.
fn helper_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_ProgramFiles).map(|p| p.join("Drawer"))
}

/// Per user, so the elevated helper (same user) finds it.
fn request_path() -> Option<PathBuf> {
    known_folder(&FOLDERID_LocalAppData).map(|p| p.join("Drawer").join("elevated-launch.json"))
}

fn system_exe(name: &str) -> PathBuf {
    known_folder(&FOLDERID_System).unwrap_or_else(|| r"C:\Windows\System32".into()).join(name)
}

/// The path a handle really points at, without the `\\?\` prefix.
fn final_path(h: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(if let Some(unc) = s.strip_prefix(r"\\?\UNC\") { format!(r"\\{unc}") } else { s.strip_prefix(r"\\?\").unwrap_or(&s).to_string() })
}

fn same_path(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

// --------------------------------------------------------------- status

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Status {
    Off,
    /// Installed by an older drawer whose helper speaks another protocol.
    Outdated,
    Ready,
}

pub fn status() -> Status {
    let Some(dir) = helper_dir() else { return Status::Off };
    if !dir.join(HELPER).is_file() {
        return Status::Off;
    }
    let v = std::fs::read_to_string(dir.join(PROTOCOL_FILE)).ok().and_then(|s| s.trim().parse::<u32>().ok());
    if v == Some(PROTOCOL) { Status::Ready } else { Status::Outdated }
}

// -------------------------------------------------------------- request

#[derive(Debug, PartialEq, Clone)]
pub enum Launch {
    /// Zed.exe (its path is a setting) with files and folders to open.
    Zed { exe: String, paths: Vec<String> },
    Terminal { dir: String },
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn encode(l: &Launch, now: u64) -> String {
    let v = match l {
        Launch::Zed { exe, paths } => serde_json::json!({ "v": PROTOCOL, "t": now, "app": "zed", "exe": exe, "paths": paths }),
        Launch::Terminal { dir } => serde_json::json!({ "v": PROTOCOL, "t": now, "app": "terminal", "paths": [dir] }),
    };
    v.to_string()
}

/// The request's shape and age; the paths themselves are checked by `check_path`.
fn parse(text: &str, now: u64) -> Result<Launch, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("bad request: {e}"))?;
    if v["v"].as_u64() != Some(PROTOCOL as u64) {
        return Err(format!("request protocol {} isn't {PROTOCOL}", v["v"]));
    }
    let t = v["t"].as_u64().ok_or("request has no time")?;
    if t > now + 5 || now - t.min(now) > MAX_AGE_SECS {
        return Err("stale request".into());
    }
    let paths: Vec<String> = v["paths"].as_array().ok_or("request has no paths")?.iter().map(|p| p.as_str().map(str::to_string).ok_or("a path isn't text")).collect::<Result<_, _>>()?;
    if paths.len() > 64 {
        return Err("too many paths".into());
    }
    match v["app"].as_str() {
        Some("zed") => Ok(Launch::Zed { exe: v["exe"].as_str().ok_or("request has no Zed path")?.to_string(), paths }),
        Some("terminal") if paths.len() == 1 => Ok(Launch::Terminal { dir: paths[0].clone() }),
        _ => Err("unknown app".into()),
    }
}

/// An argument for the elevated app: an existing, absolute file or folder
/// path and nothing else, so it can't carry flags or commands. Returns
/// whether it is a folder. `;` is refused because Windows Terminal splits
/// its command line on it.
fn check_path(p: &str) -> Result<bool, String> {
    let bad = || Err("not an allowed path".into());
    if p.is_empty() || p.len() > 1024 || p.chars().any(|c| c.is_control() || c == '"' || c == ';') {
        return bad();
    }
    let b = p.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    // \\server\share, but not \\?\ or \\.\ device paths
    let unc = p.starts_with(r"\\") && !p.starts_with(r"\\?") && !p.starts_with(r"\\.");
    if !drive && !unc {
        return bad();
    }
    match std::fs::metadata(p) {
        Ok(m) => Ok(m.is_dir()),
        Err(_) => Err("no such file or folder".into()),
    }
}

/// Quoted for a command line; a trailing backslash would escape the quote.
fn quote(p: &str) -> String {
    if p.ends_with('\\') { format!("\"{p}.\"") } else { format!("\"{p}\"") }
}

// ------------------------------------------------- the unelevated side

/// Hands `l` to the elevated helper. False when it isn't set up or didn't
/// take the request: the caller then launches the usual way (UAC prompt).
/// `pump(ms)` waits while dispatching messages.
pub fn launch(l: &Launch, pump: &dyn Fn(u64)) -> bool {
    /// There's one request file, so one launch at a time writes it and waits
    /// for it to be taken.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if status() != Status::Ready {
        return false;
    }
    let _turn = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(req) = request_path() else { return false };
    let tmp = req.with_extension("tmp");
    let written = std::fs::create_dir_all(req.parent().unwrap()).and_then(|_| std::fs::write(&tmp, encode(l, now_secs()))).and_then(|_| std::fs::rename(&tmp, &req));
    if let Err(e) = written {
        log!("elevated launch: can't write the request: {e}");
        return false;
    }
    // We hold the foreground (a hotkey just fired); let the new window take it.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let ok = match std::process::Command::new(system_exe("schtasks.exe")).args(["/run", "/tn", TASK]).creation_flags(CREATE_NO_WINDOW).spawn() {
        Ok(mut child) => {
            let mut code = None;
            let end = Instant::now() + Duration::from_secs(10);
            while code.is_none() && Instant::now() < end {
                match child.try_wait() {
                    Ok(Some(s)) => code = s.code(),
                    Ok(None) => pump(20),
                    Err(_) => break,
                }
            }
            code == Some(0)
        }
        Err(_) => false,
    };
    // The helper deletes the request as it takes it.
    let end = Instant::now() + Duration::from_secs(5);
    while ok && req.exists() && Instant::now() < end {
        pump(20);
    }
    if !ok || req.exists() {
        let _ = std::fs::remove_file(&req);
        log!("elevated launch: the task {}; falling back to the UAC prompt", if ok { "didn't take the request" } else { "couldn't be started" });
        return false;
    }
    true
}

/// Runs `drawer.exe --setup-elevation` (or `--remove-elevation`) elevated
/// and waits for it. The one UAC prompt of the feature.
pub fn run_elevated(remove: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let params = if remove { REMOVE.to_string() } else { format!("{SETUP} {}", current_sid()?) };
    let (verb, file, params) = (wide("runas"), wide(&exe.display().to_string()), wide(&params));
    unsafe {
        windows_sys::Win32::System::Com::CoInitializeEx(null(), windows_sys::Win32::System::Com::COINIT_APARTMENTTHREADED as u32);
        let mut sei: SHELLEXECUTEINFOW = std::mem::zeroed();
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.lpParameters = params.as_ptr();
        sei.nShow = SW_HIDE;
        if ShellExecuteExW(&mut sei) == 0 {
            let e = GetLastError();
            return Err(if e == ERROR_CANCELLED { "Cancelled".into() } else { format!("Couldn't start the setup (error {e})") });
        }
        if sei.hProcess.is_null() {
            return Err("The setup didn't start".into());
        }
        WaitForSingleObject(sei.hProcess, 120_000);
        let mut code = 1u32;
        GetExitCodeProcess(sei.hProcess, &mut code);
        CloseHandle(sei.hProcess);
        if code == 0 { Ok(()) } else { Err("The setup failed; see drawer.log".into()) }
    }
}

/// The signed-in user's SID as text, e.g. `S-1-5-21-…`.
fn current_sid() -> Result<String, String> {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err("can't read the process token".into());
        }
        let mut buf = vec![0u8; 256];
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), buf.len() as u32, &mut len);
        CloseHandle(token);
        if ok == 0 {
            return Err("can't read the user's SID".into());
        }
        let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
        let auth = (*GetSidIdentifierAuthority(sid)).Value;
        let auth = auth.iter().fold(0u64, |a, &b| a << 8 | b as u64);
        let mut s = format!("S-1-{auth}");
        for i in 0..*GetSidSubAuthorityCount(sid) as u32 {
            s.push_str(&format!("-{}", *GetSidSubAuthority(sid, i)));
        }
        Ok(s)
    }
}

// ------------------------------------------------------ setup / remove

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The task: runs the helper for `sid` with highest privileges, only while
/// they're signed in (interactive token, so no password is stored), on
/// demand only (no triggers), at normal priority (the task default, below
/// normal, would pass on to Zed and Terminal).
fn task_xml(sid: &str, helper: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>Drawer</Author>
    <Description>Lets Drawer open Zed and Windows Terminal as administrator without a UAC prompt. Remove it in Drawer Settings, Open program here.</Description>
  </RegistrationInfo>
  <Triggers />
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT1M</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>"{}"</Command>
      <Arguments>{LAUNCH}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        xml_escape(helper)
    )
}

fn valid_sid(s: &str) -> bool {
    s.len() < 200 && s.strip_prefix("S-1-").is_some_and(|r| r.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
}

fn schtasks(args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new(system_exe("schtasks.exe")).args(args).creation_flags(CREATE_NO_WINDOW).output().map_err(|e| format!("can't run schtasks: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("schtasks {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Whether this process runs as administrator.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenElevation, (&mut e as *mut TOKEN_ELEVATION).cast(), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len);
        CloseHandle(token);
        ok != 0 && e.TokenIsElevated != 0
    }
}

/// `--setup-elevation <sid>`, elevated: installs the helper and the task.
/// `sid` is the account that clicked the button; if UAC was approved with
/// another (administrator) account, the task would be useless, so refuse.
pub fn setup(sid: Option<&str>) -> Result<(), String> {
    if !is_elevated() {
        return Err("setup must run elevated".into());
    }
    let me = current_sid()?;
    if sid != Some(me.as_str()) || !valid_sid(&me) {
        return Err("approved with a different account; this only works for an administrator account's own sign-in".into());
    }
    let dir = helper_dir().ok_or("no Program Files folder")?;
    let result = install(&dir, &me);
    if result.is_err() {
        let _ = remove();
    }
    result
}

/// The helper and the task for `sid`, the helper in `dir`. The errors here and
/// in `remove_files` are logged, so they name no paths (a path has the user's
/// name in it).
fn install(dir: &Path, sid: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create the helper's folder: {e}"))?;
    // Written as a new file, so it takes the folder's admin-only ACL.
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let bytes = std::fs::read(&exe).map_err(|e| format!("can't read drawer.exe: {e}"))?;
    let helper = dir.join(HELPER);
    std::fs::write(&helper, bytes).map_err(|e| format!("can't write the helper: {e}"))?;
    // The XML also stays in the admin-only folder until schtasks has read it.
    let xml_path = dir.join("task.xml");
    let xml: Vec<u8> = [0xFEFFu16].into_iter().chain(task_xml(sid, &helper.display().to_string()).encode_utf16()).flat_map(u16::to_le_bytes).collect();
    std::fs::write(&xml_path, xml).map_err(|e| format!("can't write the task: {e}"))?;
    let created = schtasks(&["/create", "/tn", TASK, "/xml", &xml_path.display().to_string(), "/f"]);
    let _ = std::fs::remove_file(&xml_path);
    created?;
    std::fs::write(dir.join(PROTOCOL_FILE), PROTOCOL.to_string()).map_err(|e| format!("can't write the version: {e}"))
}

/// `--remove-elevation`, elevated: deletes the task and the helper. Only our
/// own files go, and the folder only if that leaves it empty.
pub fn remove() -> Result<(), String> {
    // schtasks' messages are localized, so ask whether the task exists rather than parse them.
    if schtasks(&["/query", "/tn", TASK]).is_ok() {
        schtasks(&["/delete", "/tn", TASK, "/f"])?;
    }
    remove_files(&helper_dir().ok_or("no Program Files folder")?)
}

fn remove_files(dir: &Path) -> Result<(), String> {
    for f in [HELPER, PROTOCOL_FILE, "task.xml", "drawer.log"] {
        let p = dir.join(f);
        if p.exists() {
            std::fs::remove_file(&p).map_err(|e| format!("can't remove {f}: {e}"))?;
        }
    }
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

// ------------------------------------------------- the elevated helper

/// `--elevated-launch`: takes the request and launches it. Exit code 0 on success.
pub fn helper_main() -> i32 {
    match take_request().and_then(|l| run(&l)) {
        Ok(()) => 0,
        Err(e) => {
            log!("elevated launch refused: {e}"); // names no paths
            1
        }
    }
}

/// Reads and deletes the request. Opened without following links and
/// checked to be where it should be, so a planted link can't make this
/// elevated process read or delete some other file.
fn take_request() -> Result<Launch, String> {
    take_request_at(&request_path().ok_or("no LocalAppData folder")?)
}

fn take_request_at(path: &Path) -> Result<Launch, String> {
    let w = wide(&path.display().to_string());
    let h = unsafe { CreateFileW(w.as_ptr(), GENERIC_READ | DELETE, 0, null(), OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        return Err(format!("no request (error {})", unsafe { GetLastError() }));
    }
    let mut file = unsafe { std::fs::File::from_raw_handle(h as _) };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 || info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 || info.nNumberOfLinks != 1 {
        return Err("the request isn't a plain file".into());
    }
    if !final_path(h).is_some_and(|p| same_path(&p, &path.display().to_string())) {
        return Err("the request's folder is redirected".into());
    }
    // Used at most once, whatever it says.
    let del = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    unsafe { SetFileInformationByHandle(h, FileDispositionInfo, (&del as *const FILE_DISPOSITION_INFO).cast(), std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32) };
    let mut text = String::new();
    use std::io::Read;
    (&mut file).take(64 * 1024).read_to_string(&mut text).map_err(|e| format!("can't read the request: {e}"))?;
    drop(file);
    parse(&text, now_secs())
}

fn run(l: &Launch) -> Result<(), String> {
    match l {
        Launch::Terminal { dir } => {
            if !check_path(dir)? {
                return Err("not a folder".into());
            }
            let exe = terminal_exe().ok_or("Windows Terminal isn't installed")?;
            let exe = exe.display().to_string();
            log!("elevated launch: Windows Terminal");
            spawn_checked(&exe, &format!("{} -d {}", quote(&exe), quote(dir)), dir)
        }
        Launch::Zed { exe, paths } => {
            let mut cwd = None;
            for p in paths {
                if check_path(p)? && cwd.is_none() {
                    cwd = Some(p.clone());
                }
            }
            launch_zed(exe, paths, cwd)
        }
    }
}

/// Zed.exe sits in a user-writable folder, so it's opened denying writes
/// and deletes, its signature is checked on that handle, and the exact file
/// behind the handle is what gets started. The errors are logged, so they
/// name no paths.
fn launch_zed(exe: &str, paths: &[String], cwd: Option<String>) -> Result<(), String> {
    let named_zed = Path::new(exe).file_name().is_some_and(|n| n.eq_ignore_ascii_case("Zed.exe"));
    let is_dir = check_path(exe)?;
    if !named_zed || is_dir {
        return Err("not Zed.exe".into());
    }
    let w = wide(exe);
    let h = unsafe { CreateFileW(w.as_ptr(), GENERIC_READ, FILE_SHARE_READ, null(), OPEN_EXISTING, 0, null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        return Err(format!("can't open Zed.exe (error {})", unsafe { GetLastError() }));
    }
    let result = (|| {
        let real = final_path(h).ok_or("can't resolve Zed's path")?;
        let who = signer(h, &real).map_err(|e| format!("Zed.exe {e}"))?;
        if normalize_name(&who) != ZED_SIGNER {
            return Err(format!("Zed.exe is signed by {who:?}, not Zed Industries"));
        }
        let mut line = quote(&real);
        for p in paths {
            line.push(' ');
            line.push_str(&quote(p));
        }
        let dir = cwd.unwrap_or_else(|| Path::new(&real).parent().map(|d| d.display().to_string()).unwrap_or_default());
        log!("elevated launch: Zed with {} path(s)", paths.len());
        spawn_checked(&real, &line, &dir)
    })();
    unsafe { CloseHandle(h) };
    result
}

// windows-sys gates these behind two more features; the provider data is opaque to us.
#[link(name = "wintrust", kind = "raw-dylib")]
extern "system" {
    fn WTHelperProvDataFromStateData(state: HANDLE) -> *mut c_void;
    fn WTHelperGetProvSignerFromChain(prov: *mut c_void, signer: u32, counter: BOOL, counter_ix: u32) -> *mut CRYPT_PROVIDER_SGNR;
}

/// Lowercase letters, digits and single spaces: "Zed Industries, Inc." and
/// "Zed Industries Inc" compare equal.
fn normalize_name(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect::<String>().to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The common name of the Authenticode signer of the file open as `h`, if
/// its embedded signature is valid and chains to a trusted root. An error
/// reads on from the file's name, and leaves out `path`.
fn signer(h: HANDLE, path: &str) -> Result<String, String> {
    let wpath = wide(path);
    let mut file = WINTRUST_FILE_INFO { cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32, pcwszFilePath: wpath.as_ptr(), hFile: h, pgKnownSubject: null_mut() };
    let mut data: WINTRUST_DATA = unsafe { std::mem::zeroed() };
    data.cbStruct = std::mem::size_of::<WINTRUST_DATA>() as u32;
    data.dwUIChoice = WTD_UI_NONE;
    // Revocation needs the network and fails offline; Zed's signing
    // certificates live for days, so a valid timestamp is what counts.
    data.fdwRevocationChecks = WTD_REVOKE_NONE;
    data.dwUnionChoice = WTD_CHOICE_FILE;
    data.Anonymous.pFile = &mut file;
    data.dwStateAction = WTD_STATEACTION_VERIFY;
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let no_ui = INVALID_HANDLE_VALUE as HWND;
    let status = unsafe { WinVerifyTrust(no_ui, &mut action, (&mut data as *mut WINTRUST_DATA).cast()) };
    let name = (|| unsafe {
        if status != 0 {
            return Err(format!("has no valid signature (0x{:08X})", status as u32));
        }
        let prov = WTHelperProvDataFromStateData(data.hWVTStateData);
        let sgnr = if prov.is_null() { null_mut() } else { WTHelperGetProvSignerFromChain(prov, 0, 0, 0) };
        if sgnr.is_null() || (*sgnr).csCertChain == 0 || (*sgnr).pasCertChain.is_null() {
            return Err("has no signer".into());
        }
        let cert = (*(*sgnr).pasCertChain).pCert;
        let oid = b"2.5.4.3\0"; // common name
        let mut buf = [0u16; 256];
        let n = CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, oid.as_ptr().cast(), buf.as_mut_ptr(), buf.len() as u32) as usize;
        if n <= 1 {
            return Err("has a signer with no name".into());
        }
        Ok(String::from_utf16_lossy(&buf[..n - 1]))
    })();
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe { WinVerifyTrust(no_ui, &mut action, (&mut data as *mut WINTRUST_DATA).cast()) };
    name
}

/// Windows Terminal's real exe, inside the admin-only WindowsApps folder
/// (the `wt.exe` alias lives in a user-writable one). The installed package
/// first; scanning the folder is the fallback.
fn terminal_exe() -> Option<PathBuf> {
    let apps = known_folder(&FOLDERID_ProgramFiles)?.join("WindowsApps");
    package_paths(TERMINAL_FAMILY).iter().find_map(|p| terminal_in(&apps, p)).or_else(|| newest_terminal(&apps))
}

/// `dir`'s WindowsTerminal.exe if `dir` is a Windows Terminal package folder
/// directly inside `apps`.
fn terminal_in(apps: &Path, dir: &Path) -> Option<PathBuf> {
    let parent = dir.parent()?.display().to_string();
    let name = dir.file_name()?.to_str()?;
    if !same_path(parent.trim_end_matches('\\'), apps.display().to_string().trim_end_matches('\\')) || !name.starts_with(TERMINAL_PREFIX) || !name.ends_with(TERMINAL_PUBLISHER) {
        return None;
    }
    let exe = dir.join("WindowsTerminal.exe");
    exe.is_file().then_some(exe)
}

/// The highest-versioned Windows Terminal package folder in `apps`.
fn newest_terminal(apps: &Path) -> Option<PathBuf> {
    let version = |p: &Path| -> Vec<u32> {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        name.strip_prefix(TERMINAL_PREFIX).and_then(|r| r.split('_').next()).map(|v| v.split('.').map(|x| x.parse().unwrap_or(0)).collect()).unwrap_or_default()
    };
    std::fs::read_dir(apps).ok()?.flatten().map(|e| e.path()).filter_map(|d| terminal_in(apps, &d).map(|exe| (version(&d), exe))).max_by(|a, b| a.0.cmp(&b.0)).map(|(_, exe)| exe)
}

/// Install folders of the packages in `family` registered for this user.
fn package_paths(family: &str) -> Vec<PathBuf> {
    let fam = wide(family);
    let (mut count, mut len) = (0u32, 0u32);
    unsafe {
        GetPackagesByPackageFamily(fam.as_ptr(), &mut count, null_mut(), &mut len, null_mut());
        if count == 0 || len == 0 {
            return Vec::new();
        }
        let mut names = vec![null_mut::<u16>(); count as usize];
        let mut buf = vec![0u16; len as usize];
        if GetPackagesByPackageFamily(fam.as_ptr(), &mut count, names.as_mut_ptr(), &mut len, buf.as_mut_ptr()) != 0 {
            return Vec::new();
        }
        names
            .iter()
            .take(count as usize)
            .filter_map(|&name| {
                let mut n = 0u32;
                GetPackagePathByFullName(name, &mut n, null_mut());
                let mut path = vec![0u16; n as usize];
                if n == 0 || GetPackagePathByFullName(name, &mut n, path.as_mut_ptr()) != 0 {
                    return None;
                }
                let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                Some(PathBuf::from(String::from_utf16_lossy(&path[..end])))
            })
            .collect()
    }
}

/// Starts `app` suspended, checks the image really is `app`, then lets it
/// run. Outside the task's job if allowed, so ending the task can't take
/// the app with it.
fn spawn_checked(app: &str, cmdline: &str, cwd: &str) -> Result<(), String> {
    let (app_w, cwd_w) = (wide(app), wide(cwd));
    unsafe {
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let base = CREATE_SUSPENDED | NORMAL_PRIORITY_CLASS;
        let mut ok = 0;
        for flags in [base | CREATE_BREAKAWAY_FROM_JOB, base] {
            let mut cmd = wide(cmdline);
            ok = CreateProcessW(app_w.as_ptr(), cmd.as_mut_ptr(), null(), null(), 0, flags, null(), cwd_w.as_ptr(), &si, &mut pi);
            if ok != 0 || GetLastError() != ERROR_ACCESS_DENIED {
                break;
            }
        }
        if ok == 0 {
            return Err(format!("can't start the program (error {})", GetLastError()));
        }
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let image = if QueryFullProcessImageNameW(pi.hProcess, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n) != 0 { String::from_utf16_lossy(&buf[..n as usize]) } else { String::new() };
        let result = if same_path(&image, app) {
            ResumeThread(pi.hThread);
            Ok(())
        } else {
            TerminateProcess(pi.hProcess, 1);
            Err("another program started instead".into())
        };
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("drawer-elevate-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn request_round_trip() {
        let z = Launch::Zed { exe: r"C:\Zed\Zed.exe".into(), paths: vec![r"C:\a b".into(), r"D:\x.txt".into()] };
        assert_eq!(parse(&encode(&z, 1000), 1010), Ok(z));
        let t = Launch::Terminal { dir: r"C:\Users".into() };
        assert_eq!(parse(&encode(&t, 1000), 1000), Ok(t));
    }

    #[test]
    fn request_refusals() {
        let t = Launch::Terminal { dir: r"C:\".into() };
        assert!(parse(&encode(&t, 1000), 1000 + MAX_AGE_SECS + 1).is_err(), "stale");
        assert!(parse(&encode(&t, 1000), 900).is_err(), "from the future");
        assert!(parse(r#"{"v":99,"t":5,"app":"terminal","paths":["C:\\"]}"#, 5).is_err(), "other protocol");
        assert!(parse(r#"{"v":1,"t":5,"app":"cmd","exe":"C:\\Windows\\System32\\cmd.exe","paths":[]}"#, 5).is_err(), "other app");
        assert!(parse(r#"{"v":1,"t":5,"app":"terminal","paths":["C:\\","D:\\"]}"#, 5).is_err(), "two folders");
        assert!(parse(r#"{"v":1,"t":5,"app":"zed","paths":[]}"#, 5).is_err(), "no exe");
        assert!(parse(r#"{"v":1,"t":5,"app":"zed","exe":"x","paths":[1]}"#, 5).is_err(), "non-text path");
        assert!(parse("not json", 5).is_err());
    }

    #[test]
    fn path_checks() {
        let d = temp("paths");
        let f = d.join("file.txt");
        std::fs::write(&f, "x").unwrap();
        let (ds, fs) = (d.display().to_string(), f.display().to_string());
        assert_eq!(check_path(&ds), Ok(true));
        assert_eq!(check_path(&fs), Ok(false));
        assert_eq!(check_path(r"C:\"), Ok(true));
        for bad in ["--foreground", "file.txt", r"relative\x", r"\\?\C:\Windows", r"\\.\PhysicalDrive0", "C:", r"C:\Windows; calc", "C:\\Windows\"", "C:\\Win\ndows", "", r"C:\definitely\not\here"] {
            assert!(check_path(bad).is_err(), "{bad:?} should be refused");
        }
        assert_eq!(quote(r"C:\"), r#""C:\.""#);
        assert_eq!(quote(r"C:\a b"), r#""C:\a b""#);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn zed_only() {
        let d = temp("zed");
        let other = d.join("cmd.exe");
        std::fs::write(&other, "x").unwrap();
        let err = launch_zed(&other.display().to_string(), &[], None).unwrap_err();
        assert!(err.contains("not Zed.exe"), "{err}");
        // Named right but unsigned: refused before anything starts.
        let fake = d.join("Zed.exe");
        std::fs::write(&fake, b"MZ not really").unwrap();
        let err = launch_zed(&fake.display().to_string(), &[], None).unwrap_err();
        assert!(err.contains("no valid signature"), "{err}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// What's refused or fails is logged: never with where it was.
    #[test]
    fn errors_name_no_paths() {
        let d = temp("someones-name");
        let path = |name: &str| d.join(name).display().to_string();
        let mut errors = Vec::new();
        let mut refused = |r: Result<(), String>, why: &str| {
            let e = r.expect_err(why);
            assert!(e.contains(why), "{e}");
            errors.push(e);
        };
        std::fs::write(path("cmd.exe"), "x").unwrap();
        refused(launch_zed(&path("cmd.exe"), &[], None), "not Zed.exe");

        let zed = path("Zed.exe");
        std::fs::copy(r"C:\Windows\explorer.exe", &zed).unwrap();
        refused(launch_zed(&zed, &[], None), "is signed by");
        std::fs::write(&zed, b"MZ not really").unwrap();
        refused(launch_zed(&zed, &[], None), "no valid signature (0x");
        use std::os::windows::fs::OpenOptionsExt;
        let held = std::fs::File::options().read(true).share_mode(0).open(&zed).unwrap();
        refused(launch_zed(&zed, &[], None), "can't open Zed.exe (error ");
        drop(held);

        // Not there, so nothing can start.
        refused(spawn_checked(&path("gone.exe"), "gone", &d.display().to_string()), "can't start the program (error ");

        // Each fails before the task is made: no folder to be had, then a
        // folder where the helper goes.
        refused(install(&d.join("cmd.exe").join("Drawer"), "S-1-5-18"), "can't create");
        std::fs::create_dir_all(d.join("installed").join(HELPER)).unwrap();
        refused(install(&d.join("installed"), "S-1-5-18"), "can't write the helper");
        refused(remove_files(&d.join("installed")), "can't remove drawer-elevate.exe");

        for e in errors {
            assert!(!e.contains('\\') && !e.contains("someones-name"), "{e}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn signatures() {
        let open = |p: &str| {
            let w = wide(p);
            let h = unsafe { CreateFileW(w.as_ptr(), GENERIC_READ, FILE_SHARE_READ, null(), OPEN_EXISTING, 0, null_mut()) };
            assert_ne!(h, INVALID_HANDLE_VALUE, "{p}");
            h
        };
        let explorer = r"C:\Windows\explorer.exe";
        let h = open(explorer);
        assert_eq!(signer(h, explorer).map(|n| normalize_name(&n)), Ok("microsoft windows".into()));
        unsafe { CloseHandle(h) };

        let d = temp("sig");
        let f = d.join("unsigned.exe");
        std::fs::write(&f, b"MZ unsigned").unwrap();
        let fs = f.display().to_string();
        let h = open(&fs);
        assert!(signer(h, &fs).is_err());
        unsafe { CloseHandle(h) };
        std::fs::remove_dir_all(&d).unwrap();

        // The real Zed, when installed here.
        let zed = format!(r"{}\Programs\Zed\Zed.exe", std::env::var("LOCALAPPDATA").unwrap());
        if Path::new(&zed).is_file() {
            let h = open(&zed);
            assert_eq!(signer(h, &zed).map(|n| normalize_name(&n)), Ok(ZED_SIGNER.into()));
            unsafe { CloseHandle(h) };
        }
    }

    #[test]
    fn signer_names() {
        assert_eq!(normalize_name("Zed Industries, Inc."), ZED_SIGNER);
        assert_eq!(normalize_name("Zed Industries Inc"), ZED_SIGNER);
        assert_ne!(normalize_name("Zed Industries Incorporated Evil"), ZED_SIGNER);
    }

    #[test]
    fn terminal_folder() {
        let apps = temp("apps");
        let mk = |name: &str, exe: bool| {
            let d = apps.join(name);
            std::fs::create_dir_all(&d).unwrap();
            if exe {
                std::fs::write(d.join("WindowsTerminal.exe"), "x").unwrap();
            }
            d
        };
        mk("Microsoft.WindowsTerminal_1.9.1942.0_x64__8wekyb3d8bbwe", true);
        let want = mk("Microsoft.WindowsTerminal_1.25.3131.0_x64__8wekyb3d8bbwe", true);
        mk("Microsoft.WindowsTerminal_1.30.0.0_x64__8wekyb3d8bbwe", false); // no exe
        mk("Microsoft.WindowsTerminalPreview_1.99.0.0_x64__8wekyb3d8bbwe", true);
        mk("Microsoft.WindowsTerminal_1.99.0.0_x64__someoneelse", true);
        mk("Microsoft.WindowsTerminal_1.99.0.0_neutral_split.scale-100_8wekyb3d8bbwe", true);
        assert_eq!(newest_terminal(&apps), Some(want.join("WindowsTerminal.exe")));
        // A package path outside the WindowsApps folder doesn't count.
        let elsewhere = temp("elsewhere");
        let outside = elsewhere.join("Microsoft.WindowsTerminal_1.25.3131.0_x64__8wekyb3d8bbwe");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("WindowsTerminal.exe"), "x").unwrap();
        assert_eq!(terminal_in(&apps, &outside), None);
        assert_eq!(terminal_in(&apps, &want), Some(want.join("WindowsTerminal.exe")));
        std::fs::remove_dir_all(&apps).unwrap();
        std::fs::remove_dir_all(&elsewhere).unwrap();
    }

    #[test]
    fn installed_terminal() {
        // The package API finds the real one on a machine that has it.
        let Some(apps) = known_folder(&FOLDERID_ProgramFiles).map(|p| p.join("WindowsApps")) else { return };
        let found: Vec<_> = package_paths(TERMINAL_FAMILY).iter().filter_map(|p| terminal_in(&apps, p)).collect();
        if !found.is_empty() {
            assert!(found[0].is_file());
        }
    }

    #[test]
    fn request_file() {
        let d = temp("req");
        let req = d.join("elevated-launch.json");
        let t = Launch::Terminal { dir: r"C:\".into() };
        std::fs::write(&req, encode(&t, now_secs())).unwrap();
        assert_eq!(take_request_at(&req), Ok(t.clone()));
        assert!(!req.exists(), "taken requests are deleted");
        assert!(take_request_at(&req).is_err(), "and used once");

        // Hard-linked: deleting it would only drop a link, but refuse anyway.
        let other = d.join("other.json");
        std::fs::write(&other, encode(&t, now_secs())).unwrap();
        std::fs::hard_link(&other, &req).unwrap();
        assert!(take_request_at(&req).is_err());
        assert!(req.exists() && other.exists(), "left alone");
        std::fs::remove_file(&req).unwrap();

        // Reached through a junction: refused and not deleted.
        let real = d.join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("elevated-launch.json"), encode(&t, now_secs())).unwrap();
        let link = d.join("link");
        let ok = std::process::Command::new("cmd").creation_flags(CREATE_NO_WINDOW).args(["/c", "mklink", "/J"]).arg(&link).arg(&real).output().unwrap().status.success();
        if ok {
            let err = take_request_at(&link.join("elevated-launch.json")).unwrap_err();
            assert!(err.contains("redirected"), "{err}");
            assert!(real.join("elevated-launch.json").exists());
            std::fs::remove_dir(&link).unwrap();
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn xml() {
        let x = task_xml("S-1-5-21-1-2-3-1001", r"C:\Program Files\Drawer\drawer-elevate.exe");
        assert!(x.contains("<UserId>S-1-5-21-1-2-3-1001</UserId>"));
        assert!(x.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(x.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(x.contains("<AllowStartOnDemand>true</AllowStartOnDemand>"));
        assert!(x.contains(r#"<Command>"C:\Program Files\Drawer\drawer-elevate.exe"</Command>"#));
        assert!(x.contains("<Arguments>--elevated-launch</Arguments>"));
        assert!(x.contains("<Triggers />"));
        assert_eq!(xml_escape("a&b<c>"), "a&amp;b&lt;c&gt;");
        assert!(valid_sid("S-1-5-21-1-2-3-1001"));
        assert!(!valid_sid("S-1-5</UserId><x>"));
        assert!(valid_sid(&current_sid().unwrap()));
    }
}
