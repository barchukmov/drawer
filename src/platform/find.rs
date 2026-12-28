//! Finds the programs others installed.

use super::wide;
use std::path::Path;
use std::ptr::null_mut;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

/// A `Path` value from the registry, with `%VARS%` expanded.
fn registry_path(root: windows_sys::Win32::System::Registry::HKEY, key: &str) -> String {
    use windows_sys::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ};
    let (key, name) = (wide(key), wide("Path"));
    let mut buf = vec![0u16; 32 * 1024];
    let mut n = (buf.len() * 2) as u32;
    let ok = unsafe { RegGetValueW(root, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, null_mut(), buf.as_mut_ptr().cast(), &mut n) } == 0;
    if !ok {
        return String::new();
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Finds `name` (e.g. `es.exe`) the way a new terminal would: on our own
/// PATH, then on the *current* user and system PATH read from the registry
/// (a tool installed with winget after Drawer started isn't on our copy),
/// then in winget's Links folder and its package folders. Links are resolved
/// to the real file, so a tool's DLLs next to it still load.
pub fn find_tool(name: &str) -> Option<std::path::PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let local = env("LOCALAPPDATA").unwrap_or_default();
    let winget = Path::new(&local).join(r"Microsoft\WinGet");
    let paths = [
        std::env::var("PATH").unwrap_or_default(),
        registry_path(HKEY_CURRENT_USER, "Environment"),
        registry_path(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"),
    ]
    .join(";");
    let mut dirs: Vec<std::path::PathBuf> = std::env::split_paths(&paths).collect();
    dirs.push(winget.join("Links"));
    if let Ok(pkgs) = std::fs::read_dir(winget.join("Packages")) {
        dirs.extend(pkgs.flatten().map(|e| e.path()));
    }
    let found = dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())?;
    // Scoop puts a small program there that only starts the real one, which
    // then outlives it when it's stopped. The file beside it says where.
    let real = std::fs::read_to_string(found.with_extension("shim")).ok().and_then(|s| s.lines().find_map(|l| Some(l.strip_prefix("path = ")?.trim().trim_matches('"').to_string())));
    if let Some(real) = real.map(std::path::PathBuf::from).filter(|p| p.is_file()) {
        return Some(real);
    }
    Some(match std::fs::canonicalize(&found) {
        Ok(c) => {
            let s = c.to_string_lossy().into_owned();
            s.strip_prefix(r"\\?\").map(Into::into).unwrap_or(c)
        }
        Err(_) => found,
    })
}
