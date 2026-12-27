//! A content as what goes on the clipboard.

use super::content::{read_optional, Body, Content};
use crate::clip;
use crate::clipboard::capture::{drop_files, CF_DIB, CF_HDROP};
use crate::clipboard::picture::Picture;

/// Clipboard formats and their bytes, as `clip::write` takes them.
pub type Formats = Vec<(u32, Vec<u8>)>;

impl Content {
    /// `plain`: a text without its formatting, and files as their paths. Reads
    /// files, so not for a UI thread.
    pub fn formats(&self, plain: bool) -> Result<Formats, String> {
        Ok(match &self.body {
            Body::Text(t) => {
                let mut v = vec![(clip::CF_UNICODETEXT, utf16(&t.whole()?))];
                if !plain {
                    for (file, name) in [(&t.html, "HTML Format"), (&t.rtf, "Rich Text Format")] {
                        let Some(file) = file else { continue };
                        let bytes = read_optional(file).map_err(|e| format!("Could not read the text's formatting: {e}"))?;
                        v.extend(bytes.map(|b| (clip::register(name), b)));
                    }
                }
                v
            }
            Body::Files(files) => {
                let files: Vec<String> = files.iter().map(|f| f.to_string_lossy().into_owned()).collect();
                match plain {
                    true => vec![(clip::CF_UNICODETEXT, utf16(&files.join("\r\n")))],
                    // To copy, even if they were cut then.
                    false => vec![(CF_HDROP, drop_files(&files)), (clip::register("Preferred DropEffect"), 1u32.to_le_bytes().into())],
                }
            }
            Body::Image(i) => {
                let png = std::fs::read(&i.png).map_err(|e| format!("Could not read the image: {e}"))?;
                let dib = Picture::from_png(&png).ok_or("The image can't be read any more.")?.to_dib();
                vec![(clip::register("PNG"), png), (CF_DIB, dib)]
            }
        })
    }
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}
