//! Shared Windows primitives.

pub mod com;
#[cfg(test)]
pub mod fake;
pub mod find;
pub mod images;
pub mod png;
pub mod process;
pub mod shell;
#[cfg(test)]
pub mod shot;
pub mod wait;
pub mod window;

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
pub use process::new_job;

/// NUL-terminated UTF-16, preserving even unpaired surrogates in native paths.
pub fn wide<S: AsRef<OsStr> + ?Sized>(s: &S) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// MoveFileExW needs the extended prefix for long local conversion paths.
pub fn wide_path(path: &Path) -> Vec<u16> {
    let path = path.as_os_str();
    if path.len() > 240 && !path.as_encoded_bytes().starts_with(br"\\") {
        let mut extended = OsString::from(r"\\?\");
        extended.push(path);
        wide(&extended)
    } else {
        wide(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    fn decode(w: &[u16]) -> OsString {
        OsString::from_wide(w.strip_suffix(&[0]).unwrap())
    }

    #[test]
    fn conversion_prefixes_only_long_local_paths() {
        let short = format!(r"C:\{}", "x".repeat(237));
        assert_eq!(decode(&wide_path(Path::new(&short))), short.as_str());
        let long = format!("{short}{}", "x".repeat(50));
        let extended = format!(r"\\?\{long}");
        assert_eq!(decode(&wide(&long)), long.as_str());
        assert_eq!(decode(&wide_path(Path::new(&long))), extended.as_str());
        for path in [extended, format!(r"\\server\share\{}", "x".repeat(300))] {
            assert_eq!(decode(&wide_path(Path::new(&path))), path.as_str());
        }
    }
}
