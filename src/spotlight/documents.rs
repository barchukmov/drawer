//! Previews of documents Windows has no thumbnails of unless their program
//! adds them: PDF and Illustrator files (Windows' own PDF reader), Photoshop
//! files (ffmpeg), Blender's saved picture, and what Office files say.

use crate::platform::process::{Helper, HelperError};
use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

/// Of a part of an Office file, only so much is unpacked.
const PART_BYTES: u64 = 4 * 1024 * 1024;
const PICTURE_BYTES: u64 = 32 * 1024 * 1024;
const FRAME_TIME: Duration = Duration::from_secs(4);
const SLIDES: usize = 40;
const ROWS: usize = 200;

pub enum Found {
    Png(Vec<u8>),
    Jpeg(Vec<u8>),
    Text(String),
}

pub fn is_document(ext: &str) -> bool {
    matches!(ext, "pdf" | "ai" | "psd" | "psb" | "blend" | "docx" | "docm" | "pptx" | "pptm" | "xlsx" | "xlsm")
}

/// The preview of a file of one of these kinds, `px` wide or high at most.
/// One that takes a program is given up once `canceled` says so.
pub fn read(path: &Path, ext: &str, px: u32, canceled: &dyn Fn() -> bool) -> Option<Found> {
    match ext {
        "pdf" | "ai" => pdf(path, px).map(Found::Png),
        "psd" | "psb" => frame(path, px, canceled).map(Found::Png),
        "blend" => blender(path).map(Found::Png),
        "docx" | "docm" => Office::open(path)?.word().map(Found::Text),
        "pptx" | "pptm" => {
            let mut o = Office::open(path)?;
            o.part("docProps/thumbnail.jpeg").map(Found::Jpeg).or_else(|| o.slides().map(Found::Text)).or_else(|| o.picture())
        }
        "xlsx" | "xlsm" => Office::open(path)?.sheet().map(Found::Text),
        _ => None,
    }
}

/// The first page. An Illustrator file has a PDF of itself inside, unless it
/// was saved without.
fn pdf(path: &Path, px: u32) -> Option<Vec<u8>> {
    let mut head = [0; 1024];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    if !head[..n].windows(5).any(|w| w == b"%PDF-") {
        return None;
    }
    render(path, px).inspect_err(|e| crate::log!("pdf preview: {}", e.message())).ok()
}

fn render(path: &Path, px: u32) -> windows::core::Result<Vec<u8>> {
    use windows::core::HSTRING;
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Storage::Streams::{DataReader, IRandomAccessStream, InMemoryRandomAccessStream};
    let file: IRandomAccessStream = unsafe { windows::Win32::System::WinRT::CreateRandomAccessStreamOnFile(&HSTRING::from(path.as_os_str()), 0)? };
    let page = PdfDocument::LoadFromStreamAsync(&file)?.join()?.GetPage(0)?;
    let size = page.Size()?;
    let k = px as f32 / size.Width.max(size.Height).max(1.);
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth(((size.Width * k) as u32).max(1))?;
    options.SetDestinationHeight(((size.Height * k) as u32).max(1))?;
    let out = InMemoryRandomAccessStream::new()?;
    page.RenderWithOptionsToStreamAsync(&out, &options)?.join()?;
    let n = out.Size()? as u32;
    let reader = DataReader::CreateDataReader(&out.GetInputStreamAt(0)?)?;
    reader.LoadAsync(n)?.join()?;
    let mut png = vec![0; n as usize];
    reader.ReadBytes(&mut png)?;
    Ok(png)
}

/// A Photoshop file's picture, a video's, or a sound's cover, by ffmpeg.
pub fn frame(path: &Path, px: u32, canceled: &dyn Fn() -> bool) -> Option<Vec<u8>> {
    frame_with(&crate::programs::FFMPEG.locate().ok()?, path, px, FRAME_TIME, canceled, &|_| {}).ok().flatten()
}

/// None if what came isn't a whole picture.
fn frame_with(ffmpeg: &Path, path: &Path, px: u32, time: Duration, canceled: &dyn Fn() -> bool, spawned: &dyn Fn(&Child)) -> Result<Option<Vec<u8>>, HelperError> {
    // Of a video, the most typical frame near the start: the first is often black.
    let fit = format!("thumbnail=24,scale='min({px},iw)':'min({px},ih)':force_original_aspect_ratio=decrease");
    let mut run = Command::new(ffmpeg);
    run.args(["-nostdin", "-v", "error", "-i"]).arg(path).args(["-an", "-frames:v", "1", "-vf", &fit, "-c:v", "png", "-f", "image2pipe", "-"]);
    // The other previews wait for this one.
    let out = Helper::from_command(run).timeout(time).on_spawn(spawned).run(canceled)?;
    Ok(Some(out.stdout).filter(|b| b.ends_with(b"IEND\xAE\x42\x60\x82")))
}

/// The picture Blender saves near the start of a file (its "TEST" block). None
/// in one saved compressed.
fn blender(path: &Path) -> Option<Vec<u8>> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut head = [0; 12];
    f.read_exact(&mut head).ok()?;
    if !head.starts_with(b"BLENDER") {
        return None;
    }
    // Since 5.0 the header says its own length, and blocks have longer heads.
    let (start, large) = match head[7] {
        b'-' => (12, false),
        b'0'..=b'9' => (std::str::from_utf8(&head[7..9]).ok()?.parse().ok()?, true),
        _ => return None, // from a 32-bit Blender
    };
    f.seek(SeekFrom::Start(start)).ok()?;
    for _ in 0..16 {
        let mut b = [0; 32];
        f.read_exact(&mut b[..if large { 32 } else { 24 }]).ok()?;
        let len = if large { i64::from_le_bytes(b[16..24].try_into().ok()?) } else { i32::from_le_bytes(b[4..8].try_into().ok()?).into() };
        if &b[..4] != b"TEST" {
            f.seek_relative(u32::try_from(len).ok()?.into()).ok()?;
            continue;
        }
        let mut size = [0; 8];
        f.read_exact(&mut size).ok()?;
        let (w, h) = (u32::from_le_bytes(size[..4].try_into().ok()?), u32::from_le_bytes(size[4..].try_into().ok()?));
        if !(1..=2048).contains(&w) || !(1..=2048).contains(&h) || len != i64::from(w * h * 4 + 8) {
            return None;
        }
        let mut px = vec![0; (w * h * 4) as usize];
        f.read_exact(&mut px).ok()?;
        // Bottom row first.
        let rows: Vec<u8> = px.chunks_exact(w as usize * 4).rev().flatten().copied().collect();
        let mut png = Vec::new();
        let mut e = png::Encoder::new(&mut png, w, h);
        e.set_color(png::ColorType::Rgba);
        e.write_header().ok()?.write_image_data(&rows).ok()?;
        return Some(png);
    }
    None
}

/// An Office file: a ZIP of XML parts.
struct Office {
    file: std::fs::File,
    /// Each part's way of packing, packed size and place.
    parts: HashMap<String, (u16, u64, u64)>,
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?).into())
}

fn u32_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?).into())
}

impl Office {
    fn open(path: &Path) -> Option<Office> {
        let mut file = std::fs::File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let mut end = Vec::new();
        file.seek(SeekFrom::Start(len.saturating_sub(65_557))).ok()?;
        (&mut file).take(65_557).read_to_end(&mut end).ok()?;
        let at = end.windows(4).rposition(|w| w == b"PK\x05\x06")?;
        let (size, start) = (u32_at(&end, at + 12)?, u32_at(&end, at + 16)?);
        let mut list = Vec::new();
        file.seek(SeekFrom::Start(start)).ok()?;
        (&mut file).take(size.min(PART_BYTES)).read_to_end(&mut list).ok()?;
        let (mut parts, mut at) = (HashMap::new(), 0);
        while list.get(at..at + 4) == Some(b"PK\x01\x02") {
            let name_len = u16_at(&list, at + 28)?;
            let name = String::from_utf8_lossy(list.get(at + 46..at + 46 + name_len)?).into_owned();
            parts.insert(name, (u16_at(&list, at + 10)? as u16, u32_at(&list, at + 20)?, u32_at(&list, at + 42)?));
            at += 46 + name_len + u16_at(&list, at + 30)? + u16_at(&list, at + 32)?;
        }
        Some(Office { file, parts })
    }

    fn part(&mut self, name: &str) -> Option<Vec<u8>> {
        self.unpacked(name, PART_BYTES)
    }

    fn unpacked(&mut self, name: &str, limit: u64) -> Option<Vec<u8>> {
        let &(how, size, at) = self.parts.get(name)?;
        let mut head = [0; 30];
        self.file.seek(SeekFrom::Start(at)).ok()?;
        self.file.read_exact(&mut head).ok()?;
        self.file.seek_relative((u16_at(&head, 26)? + u16_at(&head, 28)?) as i64).ok()?;
        let packed = (&mut self.file).take(size);
        let mut out = Vec::new();
        match how {
            0 => packed.take(limit).read_to_end(&mut out),
            8 => flate2::read::DeflateDecoder::new(packed).take(limit).read_to_end(&mut out),
            _ => return None,
        }
        .ok()?;
        Some(out)
    }

    fn xml(&mut self, name: &str) -> Option<String> {
        self.part(name).map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    fn word(&mut self) -> Option<String> {
        filled(paragraphs(&self.xml("word/document.xml")?))
    }

    fn slides(&mut self) -> Option<String> {
        let texts = (1..=SLIDES).map_while(|n| Some((n, self.xml(&format!("ppt/slides/slide{n}.xml"))?)));
        filled(texts.map(|(n, x)| (n, paragraphs(&x))).filter(|t| !t.1.trim().is_empty()).map(|(n, t)| format!("{n}\n{}", t.trim())).collect::<Vec<_>>().join("\n\n"))
    }

    /// The first slide's picture, for one that says nothing.
    fn picture(&mut self) -> Option<Found> {
        let links = self.xml("ppt/slides/_rels/slide1.xml.rels")?;
        let target = links.split('"').find(|s| s.starts_with("../media/") && [".png", ".jpg", ".jpeg"].iter().any(|e| s.ends_with(e)))?;
        let bytes = self.unpacked(&format!("ppt/{}", target.strip_prefix("../")?), PICTURE_BYTES)?;
        Some(if target.ends_with(".png") { Found::Png(bytes) } else { Found::Jpeg(bytes) })
    }

    /// The first sheet, a row a line.
    fn sheet(&mut self) -> Option<String> {
        let shared = self.xml("xl/sharedStrings.xml").map(|x| strings(&x)).unwrap_or_default();
        filled(rows(&self.xml("xl/worksheets/sheet1.xml")?, &shared))
    }
}

fn filled(text: String) -> Option<String> {
    (!text.trim().is_empty()).then(|| text.trim_end().to_string())
}

/// The tags of an XML text, each with the text after it.
fn tags(xml: &str) -> impl Iterator<Item = (&str, &str)> {
    xml.split('<').skip(1).filter_map(|s| s.split_once('>'))
}

/// A tag's name without its prefix: "w:t xml:space=…" is "t", "/a:p" is "/p".
fn name(tag: &str) -> String {
    let whole = tag.split([' ', '\r', '\n', '\t']).next().unwrap_or_default().trim_end_matches('/');
    let (slash, rest) = whole.strip_prefix('/').map_or(("", whole), |r| ("/", r));
    format!("{slash}{}", rest.rsplit(':').next().unwrap_or(rest))
}

fn plain(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&#10;", "\n").replace("&amp;", "&")
}

fn paragraphs(xml: &str) -> String {
    let mut out = String::new();
    for (tag, text) in tags(xml) {
        match name(tag).as_str() {
            "t" => out += &plain(text),
            "tab" if tag.ends_with('/') => out.push('\t'),
            "br" | "/p" => out.push('\n'),
            _ => {}
        }
    }
    out
}

fn strings(xml: &str) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    let mut sound = false; // how it's said (Japanese), beside the text
    for (tag, text) in tags(xml) {
        match name(tag).as_str() {
            "si" => all.push(String::new()),
            "rPh" => sound = true,
            "/rPh" => sound = false,
            "t" if !sound => {
                if let Some(s) = all.last_mut() {
                    *s += &plain(text);
                }
            }
            _ => {}
        }
    }
    all
}

fn rows(xml: &str, shared: &[String]) -> String {
    let (mut lines, mut line, mut is_shared) = (Vec::new(), Vec::new(), false);
    for (tag, text) in tags(xml) {
        match name(tag).as_str() {
            "c" => {
                is_shared = tag.contains("t=\"s\"");
                line.push(String::new());
            }
            "v" | "t" => {
                let value = if is_shared { text.parse::<usize>().ok().and_then(|i| shared.get(i)).cloned().unwrap_or_default() } else { plain(text) };
                if let Some(cell) = line.last_mut() {
                    *cell += &value.replace('\n', " ");
                }
            }
            "/row" => {
                let cells = std::mem::take(&mut line);
                if cells.iter().any(|c| !c.is_empty()) {
                    lines.push(cells.join("  |  "));
                }
                if lines.len() == ROWS {
                    break;
                }
            }
            _ => {}
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::process::fake::{self, Owner, Tool, LIMIT};

    /// All that a text would be spoiled by.
    const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\n\0\xff\xfe\x80\r\n\n\x1aIEND\xAE\x42\x60\x82";

    /// No test, but ffmpeg.
    #[test]
    fn fake_ffmpeg() {
        use std::io::Write as _;
        let Some(run) = fake::playing() else { return };
        let whole = if run.args.contains("cut.psd") { &PICTURE[..PICTURE.len() - 1] } else { PICTURE };
        std::io::stdout().write_all(whole).unwrap();
        run.maybe_hang();
        run.end(0);
    }

    fn fake_ffmpeg_in(name: &str) -> Tool {
        Tool::new(name, "spotlight::documents::tests::fake_ffmpeg")
    }

    #[test]
    fn a_picture_comes_byte_for_byte() {
        let tool = fake_ffmpeg_in("frame");
        let frame = |name: &str| frame_with(&tool.exe(), Path::new(name), 100, LIMIT, &|| false, &|_| {}).unwrap();
        let png = frame("a.psd").unwrap();
        // What's before it is the test harness's.
        assert!(png.ends_with(PICTURE), "{png:?}");
        assert_eq!(frame("cut.psd"), None);
    }

    #[test]
    #[ignore = "runs ffmpeg"]
    fn a_real_video_has_a_picture() {
        let clip = std::env::temp_dir().join(format!("drawer-frame-{}.mkv", std::process::id()));
        let ffmpeg = crate::programs::FFMPEG.locate().unwrap();
        let made = Helper::new(&ffmpeg).args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=640x360:d=1"]).args([&clip]).run(&|| false).unwrap();
        let png = frame(&clip, 100, &|| false);
        std::fs::remove_file(&clip).unwrap();
        assert!(made.status.success());
        assert_eq!(png::Decoder::new(std::io::Cursor::new(png.unwrap())).read_info().unwrap().info().size(), (100, 56));
    }

    #[test]
    fn a_picture_not_waited_for_leaves_no_program() {
        let (tool, owner) = (fake_ffmpeg_in("frame-canceled"), Owner::new());
        tool.hang_at(1);
        let end = frame_with(&tool.exe(), Path::new("a.psd"), 100, LIMIT, &|| tool.hangs(), &|c| owner.take(c));
        assert!(matches!(end, Err(HelperError::Canceled)), "{end:?}");
        assert!(owner.all_gone(), "{:?}", owner.count());
        let end = frame_with(&tool.exe(), Path::new("a.psd"), 100, LIMIT, &|| true, &|_| panic!("started"));
        assert!(matches!(end, Err(HelperError::Canceled)), "{end:?}");
        assert_eq!(tool.runs().len(), 1);
    }

    #[test]
    fn a_picture_that_takes_too_long_leaves_no_program() {
        let (tool, owner) = (fake_ffmpeg_in("frame-slow"), Owner::new());
        tool.hang_at(1);
        let end = frame_with(&tool.exe(), Path::new("a.psd"), 100, Duration::from_secs(2), &|| false, &|c| owner.take(c));
        assert!(matches!(end, Err(HelperError::TooLong)), "{end:?}");
        assert!(owner.all_gone(), "{:?}", owner.count());
    }

    #[test]
    fn office_text() {
        let word = r#"<w:p><w:r><w:t>A &amp; B</w:t></w:r><w:r><w:tab/><w:t xml:space="preserve"> c</w:t></w:r></w:p><w:p><w:pPr><w:tabs><w:tab w:val="x"/></w:tabs></w:pPr><w:r><w:t>two</w:t></w:r></w:p>"#;
        assert!(paragraphs(word).starts_with("A & B\t c\n") && paragraphs(word).trim_end().ends_with("two"));
        let shared = strings("<sst><si><t>Name</t></si><si><r><t>Bo</t></r><r><t>b</t></r></si></sst>");
        assert_eq!(shared, ["Name", "Bob"]);
        let sheet = r#"<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"/><c r="C1"><f>1+1</f><v>2</v></c></row><row/><row r="3"><c t="s"><v>1</v></c></row>"#;
        assert_eq!(rows(sheet, &shared), "Name  |    |  2\nBob");
    }

    #[test]
    fn blender_s_picture_in_old_and_new_files() {
        let picture = [1u32.to_le_bytes().as_slice(), &2u32.to_le_bytes(), &[1, 2, 3, 255, 9, 8, 7, 255]].concat();
        let old = |code: &[u8; 4], data: &[u8]| [code.as_slice(), &(data.len() as i32).to_le_bytes(), &[0; 16], data].concat();
        let new = |code: &[u8; 4], data: &[u8]| [code.as_slice(), &[0; 12], &(data.len() as i64).to_le_bytes(), &[0; 8], data].concat();
        let files = [
            [b"BLENDER-v402".as_slice(), &old(b"REND", &[0; 72]), &old(b"TEST", &picture)].concat(),
            [b"BLENDER17-01v0500".as_slice(), &new(b"REND", &[0; 72]), &new(b"TEST", &picture)].concat(),
        ];
        for (i, bytes) in files.iter().enumerate() {
            let p = std::env::temp_dir().join(format!("drawer-blend-{}-{i}.blend", std::process::id()));
            std::fs::write(&p, bytes).unwrap();
            let png = blender(&p);
            std::fs::remove_file(&p).unwrap();
            let mut r = png::Decoder::new(std::io::Cursor::new(png.unwrap())).read_info().unwrap();
            let mut px = vec![0; r.output_buffer_size().unwrap()];
            r.next_frame(&mut px).unwrap();
            assert_eq!(px, [9, 8, 7, 255, 1, 2, 3, 255]);
        }
    }

    /// Reads the newest real files of each kind; says what came and how fast.
    /// Run: cargo test previews_real_documents -- --ignored --nocapture
    #[test]
    #[ignore]
    fn previews_real_documents() {
        let _com = crate::platform::com::ComApartment::enter();
        for ext in ["pdf", "ai", "psd", "blend", "docx", "pptx", "xlsx"] {
            let files = crate::spotlight::sources::everything::newest(if ext == "psd" { "psd size:>3mb" } else { ext }, 8);
            let got: Vec<_> = files.iter().map(|p| {
                let t = std::time::Instant::now();
                let what = match read(p, ext, 1024, &|| false) {
                    Some(Found::Png(b)) => {
                        let mut d = png::Decoder::new(std::io::Cursor::new(b));
                        d.set_transformations(png::Transformations::normalize_to_color8());
                        let mut r = d.read_info().unwrap();
                        let mut px = vec![0; r.output_buffer_size().unwrap()];
                        let i = r.next_frame(&mut px).unwrap();
                        let colors: std::collections::HashSet<_> = px.chunks_exact(i.color_type.samples()).collect();
                        format!("png {}x{} {} colors", i.width, i.height, colors.len())
                    }
                    Some(Found::Jpeg(b)) => format!("jpeg {} KB", b.len() / 1024),
                    Some(Found::Text(s)) => format!("{} chars", s.chars().count()),
                    None => {
                        let mut head = [0; 4];
                        let _ = std::fs::File::open(p).and_then(|mut f| f.read(&mut head));
                        format!("NONE ({:?}, {} KB)", String::from_utf8_lossy(&head), std::fs::metadata(p).map_or(0, |m| m.len() / 1024))
                    }
                };
                format!("{what} {} ms", t.elapsed().as_millis())
            }).collect();
            println!("{ext}: {}", got.join("; "));
        }
    }
}
