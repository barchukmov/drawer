//! What was copied: a list in `clipboard\history.jsonl` next to the exe, one
//! entry a line, newest first, and beside it the files of entries that need
//! them (images, formatted or long text). Only the tray writes here; the
//! window reads the list and asks the tray for changes.

use super::picture::Picture;
use crate::base::storage;
use crate::core::content::{read_optional, Body, Content, ImageRef, Origin, Text};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Longer text goes to a file; the list keeps its start, to show and search.
const INLINE: usize = 16 << 10;
/// The images together take no more than this; the oldest go first.
const MAX_IMAGE_BYTES: u64 = 1 << 30;
/// Every file an entry can have is `<id>.` and one of these.
pub(super) const FILES: [&str; 6] = ["txt", "html", "rtf", "png", "view.png", "icon.png"];

/// A content in the list: `content`, and what the list knows about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    /// Seconds since 1970; 0 if not known (brought from elsewhere).
    pub time: u64,
    pub pinned: bool,
    pub content: Content,
    hash: u64,
}

fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// Only what `new_id` makes, as ids name files.
pub(super) fn is_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

impl Entry {
    pub fn when(&self) -> Option<SystemTime> {
        if self.time == 0 { None } else { UNIX_EPOCH.checked_add(Duration::from_secs(self.time)) }
    }

    pub fn to_json(&self) -> Value {
        let (mut text, mut long, mut chars, mut bytes) = ("", false, 0, 0);
        let (mut files, mut size) = (Vec::<Cow<str>>::new(), (0, 0));
        let kind = match &self.content.body {
            Body::Text(t) => {
                (text, long, chars, bytes) = (&t.start, t.full.is_some(), t.chars, t.bytes);
                "text"
            }
            Body::Files(f) => {
                files = f.iter().map(|f| f.to_string_lossy()).collect();
                "files"
            }
            Body::Image(i) => {
                (size, bytes) = (i.size, i.bytes);
                "image"
            }
        };
        json!({
            "id": self.id, "kind": kind, "time": self.time, "app": self.content.origin.name(), "pinned": self.pinned, "text": text, "long": long,
            "chars": chars, "files": files, "w": size.0, "h": size.1, "bytes": bytes, "hash": self.hash,
        })
    }

    fn from_line(line: &str, dir: &Path) -> Option<Entry> {
        Entry::from_json(&serde_json::from_str(line).ok()?, dir)
    }

    /// `dir`: where its files are.
    pub fn from_json(v: &Value, dir: &Path) -> Option<Entry> {
        // Even the first writer included every field, also for kinds that
        // don't use it. Guessing a missing pin or payload flag can lose a copy.
        let id = v["id"].as_str()?;
        if !is_id(id) {
            return None;
        }
        let text: String = v["text"].as_str()?.into();
        let long = v["long"].as_bool()?;
        let chars = v["chars"].as_u64()?.try_into().ok()?;
        let files = v["files"].as_array()?.iter().map(|f| f.as_str().map(PathBuf::from)).collect::<Option<_>>()?;
        let size = (v["w"].as_u64()?.try_into().ok()?, v["h"].as_u64()?.try_into().ok()?);
        let bytes = v["bytes"].as_u64()?;
        let body = match v["kind"].as_str()? {
            "text" => text_body(text, long, chars, bytes),
            "files" => Body::Files(files),
            "image" => image_body(size, bytes),
            _ => return None,
        };
        Some(Entry {
            id: id.into(),
            time: v["time"].as_u64()?,
            pinned: v["pinned"].as_bool()?,
            content: Content { body: placed(body, dir, id), origin: Origin::app(v["app"].as_str()?.into()) },
            hash: v["hash"].as_u64()?,
        })
    }
}

// What's kept in files gets their names from `placed`.

fn text_body(start: String, long: bool, chars: usize, bytes: u64) -> Body {
    Body::Text(Text { start, full: long.then(PathBuf::new), html: None, rtf: None, chars, bytes })
}

fn image_body(size: (u32, u32), bytes: u64) -> Body {
    Body::Image(ImageRef { png: PathBuf::new(), size, bytes })
}

/// The content with its files being those of `id` in `dir`. The list doesn't
/// say whether a text has formatting: its files do, by being there.
fn placed(mut body: Body, dir: &Path, id: &str) -> Body {
    match &mut body {
        Body::Text(t) => {
            t.full = t.full.is_some().then(|| file(dir, id, "txt"));
            (t.html, t.rtf) = (Some(file(dir, id, "html")), Some(file(dir, id, "rtf")));
        }
        Body::Image(i) => i.png = file(dir, id, "png"),
        Body::Files(_) => {}
    }
    body
}

/// Something copied, as it came off the clipboard.
pub enum Copied {
    Text { text: String, html: Option<Vec<u8>>, rtf: Option<Vec<u8>> },
    Files(Vec<String>),
    Image { png: Vec<u8>, picture: Picture },
}

impl Copied {
    fn hash(&self) -> u64 {
        let mut h = DefaultHasher::new();
        match self {
            Copied::Text { text, .. } => (0, text).hash(&mut h),
            Copied::Files(f) => (1, f).hash(&mut h),
            Copied::Image { png, .. } => (2, png).hash(&mut h),
        }
        h.finish()
    }
}

pub struct Store {
    dir: PathBuf,
    entries: Vec<Entry>,
    seen_index: bool,
    ids: u64,
}

pub fn dir() -> PathBuf {
    std::env::current_exe().map(|p| p.with_file_name("clipboard")).unwrap_or_else(|_| "clipboard".into())
}

pub fn list_path(dir: &Path) -> PathBuf {
    dir.join("history.jsonl")
}

/// The list as saved; empty if there's none yet.
pub fn read(dir: &Path) -> std::io::Result<Vec<Entry>> {
    storage::read(&list_path(dir))?.map_or(Ok(Vec::new()), |t| parse(&t, dir))
}

/// `dir`: where the entries' files are.
pub(super) fn parse(text: &str, dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut ids = HashSet::new();
    text.lines()
        .enumerate()
        .map(|(i, line)| {
            Entry::from_line(line, dir).filter(|e| ids.insert(e.id.clone())).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("Invalid clipboard history at line {}. The original files were left intact.", i + 1),
                )
            })
        })
        .collect()
}

pub fn file(dir: &Path, id: &str, what: &str) -> PathBuf {
    dir.join(format!("{id}.{what}"))
}

// Entries kept outside the history (`crate::saved_texts`), in a folder
// without a list.

fn loose(dir: PathBuf) -> Result<Store, String> {
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    Ok(Store { dir, entries: Vec::new(), seen_index: false, ids: 0 })
}

/// A new entry with its files in `dir`.
pub fn write_to(new: Copied, dir: PathBuf) -> Result<Entry, String> {
    let hash = new.hash();
    loose(dir)?.make(new, String::new(), now().as_secs(), hash)
}

/// A copy of an entry, its files copied from one folder to the other.
pub fn copy_to(e: &Entry, from: &Path, dir: PathBuf) -> Result<Entry, String> {
    let mut s = loose(dir)?;
    let id = s.new_id();
    let content = Content { body: placed(e.content.body.clone(), &s.dir, &id), origin: e.content.origin.clone() };
    let new = Entry { id, pinned: false, content, ..*e };
    for what in FILES {
        match std::fs::copy(file(from, &e.id, what), file(&s.dir, &new.id, what)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                s.delete_files(&new);
                return Err(format!("Could not save it: {err}"));
            }
            _ => {}
        }
    }
    let needs = match &new.content.body {
        Body::Image(i) => Some(&i.png),
        Body::Text(t) => t.full.as_ref(),
        Body::Files(_) => None,
    };
    if needs.is_some_and(|f| !f.exists()) {
        s.delete_files(&new);
        return Err("That copy is gone.".into());
    }
    Ok(new)
}

pub fn delete_from(e: &Entry, dir: &Path) {
    delete_files_of(&e.id, dir);
}

fn delete_files_of(id: &str, dir: &Path) {
    for what in FILES {
        let _ = std::fs::remove_file(file(dir, id, what));
    }
}

impl Store {
    /// Fails if there's a list that can't be read, rather than start an
    /// empty one over it.
    pub fn open(dir: PathBuf) -> Result<Store, String> {
        std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        let index = storage::read(&list_path(&dir)).map_err(|e| e.about("the clipboard history"))?;
        let entries = index.as_deref().map_or(Ok(Vec::new()), |t| parse(t, &dir)).map_err(|e| e.to_string())?;
        // A missing or truncated index cannot prove that a payload is abandoned.
        // Only reclaim files explicitly retired by a committed change.
        Ok(Store { dir, entries, seen_index: index.is_some(), ids: 0 })
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    #[cfg(test)]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `change` works on the list as it is on disk now, and is saved entirely
    /// or not at all. Only a store that's never seen a list may start one.
    fn edit<T>(&mut self, change: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, String> {
        let mut before = self.entries.clone();
        let mut value = None;
        let saved = storage::edit(&list_path(&self.dir), |old| {
            if let Some(text) = old {
                self.seen_index = true;
                self.entries = parse(text, &self.dir).map_err(|e| e.to_string())?;
                before = self.entries.clone();
            } else if self.seen_index {
                return Err("Clipboard history.jsonl disappeared. Restore the file before changing clipboard history.".into());
            }
            value = Some(change(self)?);
            Ok(self.entries.iter().map(|e| format!("{}\n", e.to_json())).collect())
        });
        // Files go only after the list without them is saved, or with the
        // entries that weren't.
        let discard = if saved.is_ok() { before } else { std::mem::replace(&mut self.entries, before) };
        let live: HashSet<_> = self.entries.iter().map(|e| e.id.as_str()).collect();
        for e in discard {
            if !live.contains(e.id.as_str()) {
                self.delete_files(&e);
            }
        }
        if matches!(saved, Err(storage::StorageError::Read { .. })) {
            self.seen_index = true;
        }
        saved.map_err(|e| e.about("the clipboard history"))?;
        self.seen_index = true;
        Ok(value.expect("a saved edit has a result"))
    }

    fn new_id(&mut self) -> String {
        loop {
            self.ids += 1;
            let id = format!("{}-{}", now().as_millis(), self.ids);
            if self.get(&id).is_none() && FILES.iter().all(|what| !file(&self.dir, &id, what).exists()) {
                return id;
            }
        }
    }

    /// A format the entry has. One that can't be read isn't one it hasn't: a
    /// new entry without it would take its place.
    fn format(&self, e: &Entry, what: &str) -> Result<Option<Vec<u8>>, String> {
        read_optional(&file(&self.dir, &e.id, what)).map_err(|err| format!("Could not read the formatting of the earlier copy: {err}"))
    }

    fn delete_files(&self, e: &Entry) {
        delete_from(e, &self.dir);
    }

    /// Puts what was copied first. Copied before: the same entry moves up,
    /// still pinned if it was. Then drops the oldest past `keep`.
    pub fn add(&mut self, new: Copied, app: String, keep: usize) -> Result<(), String> {
        self.edit(move |s| {
            let hash = new.hash();
            let time = now().as_secs();
            let old = s.entries.iter().position(|e| e.hash == hash).map(|i| s.entries.remove(i));
            let entry = match (old, new) {
                (Some(e), Copied::Text { text, html, rtf }) if html.is_some() || rtf.is_some() => {
                    // Keep the committed files intact until their replacement is durable.
                    let html = if html.is_some() { html } else { s.format(&e, "html")? };
                    let rtf = if rtf.is_some() { rtf } else { s.format(&e, "rtf")? };
                    let mut newer = s.make(Copied::Text { text, html, rtf }, app, time, hash)?;
                    newer.pinned = e.pinned;
                    newer
                }
                (Some(mut e), _) => {
                    e.time = time;
                    e.content.origin = Origin::app(app);
                    e
                }
                (None, new) => s.make(new, app, time, hash)?,
            };
            s.entries.insert(0, entry);
            s.trim(keep);
            Ok(())
        })
    }

    /// Copies from elsewhere, newest first, after ours as older ones; what
    /// we have already is left out. When they were copied isn't known.
    /// Returns how many came in.
    pub fn import(&mut self, items: Vec<Copied>, app: &str) -> Result<usize, String> {
        self.edit(move |s| {
            let before = s.entries.len();
            let mut hashes: HashSet<_> = s.entries.iter().map(|e| e.hash).collect();
            for new in items {
                let hash = new.hash();
                if hashes.insert(hash) {
                    let e = s.make(new, app.into(), 0, hash)?;
                    s.entries.push(e);
                }
            }
            Ok(s.entries.len() - before)
        })
    }

    /// Copies that `keep` counts.
    pub fn unpinned(&self) -> usize {
        self.entries.iter().filter(|e| !e.pinned).count()
    }

    /// A new entry, with its files written.
    fn make(&mut self, new: Copied, app: String, time: u64, hash: u64) -> Result<Entry, String> {
        let id = self.new_id();
        match self.write_files(&id, new) {
            Ok(body) => Ok(Entry { time, pinned: false, content: Content { body: placed(body, &self.dir, &id), origin: Origin::app(app) }, hash, id }),
            Err(error) => {
                delete_files_of(&id, &self.dir);
                Err(error)
            }
        }
    }

    fn write_files(&self, id: &str, new: Copied) -> Result<Body, String> {
        Ok(match new {
            Copied::Text { mut text, html, rtf } => {
                let (chars, bytes, long) = (text.chars().count(), text.len() as u64, text.len() > INLINE);
                if long {
                    self.write(id, "txt", text.as_bytes())?;
                    let mut end = INLINE;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text = text[..end].into();
                }
                if let Some(bytes) = html {
                    self.write(id, "html", &bytes)?;
                }
                if let Some(bytes) = rtf {
                    self.write(id, "rtf", &bytes)?;
                }
                text_body(text, long, chars, bytes)
            }
            Copied::Files(files) => Body::Files(files.into_iter().map(PathBuf::from).collect()),
            Copied::Image { png, picture } => {
                // Sharp at 200% in the window's preview and rows.
                let small = |p: Picture| p.to_png().ok_or("Could not scale the copied image");
                self.write(id, "png", &png)?;
                self.write(id, "view.png", &small(picture.fit(760, 720))?)?;
                self.write(id, "icon.png", &small(picture.square(64))?)?;
                image_body((picture.w, picture.h), png.len() as u64)
            }
        })
    }

    fn write(&self, id: &str, what: &str, bytes: &[u8]) -> Result<(), String> {
        std::fs::write(file(&self.dir, id, what), bytes).map_err(|e| format!("Could not save what was copied: {e}"))
    }

    /// Takes out the oldest past `keep` entries or the images' share of the
    /// disk. Pinned ones stay and don't count.
    fn trim(&mut self, keep: usize) {
        let (mut n, mut images) = (0, 0);
        self.entries.retain(|e| {
            if e.pinned {
                return true;
            }
            n += 1;
            let image = match &e.content.body {
                Body::Image(i) => Some(i.bytes),
                _ => None,
            };
            images += image.unwrap_or(0);
            // The one just copied stays, however big.
            n == 1 || (n <= keep && (image.is_none() || images <= MAX_IMAGE_BYTES))
        });
    }

    /// Used again: to the front.
    pub fn touch(&mut self, id: &str) -> Result<(), String> {
        self.edit(|s| {
            let Some(i) = s.entries.iter().position(|e| e.id == id) else { return Ok(()) };
            let mut e = s.entries.remove(i);
            e.time = now().as_secs();
            s.entries.insert(0, e);
            Ok(())
        })
    }

    pub fn toggle_pin(&mut self, id: &str) -> Result<(), String> {
        self.edit(|s| {
            let e = s.entries.iter_mut().find(|e| e.id == id).ok_or("That copy is gone.")?;
            e.pinned = !e.pinned;
            Ok(())
        })
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        self.edit(|s| {
            s.get(id).ok_or("That copy is gone.")?;
            s.entries.retain(|e| e.id != id);
            Ok(())
        })
    }

    /// Everything but the pinned.
    pub fn clear(&mut self) -> Result<(), String> {
        self.edit(|s| {
            s.entries.retain(|e| e.pinned);
            Ok(())
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::content::{Icon, Look};

    /// Rows as Drawer wrote them before entries held a `Content`.
    pub const ROWS: [&str; 12] = [
        r##"{"id":"1","kind":"text","time":1766400000,"app":"Zed","pinned":false,"text":"\n  Hello שלום\nmore","long":false,"chars":18,"files":[],"w":0,"h":0,"bytes":22,"hash":18446744073709551615}"##,
        r##"{"id":"2","kind":"text","time":1766400000,"app":"Google Chrome","pinned":false,"text":" https://example.com/a?b=c \r\n","long":false,"chars":29,"files":[],"w":0,"h":0,"bytes":29,"hash":18446744073709551615}"##,
        r##"{"id":"3","kind":"text","time":1766400000,"app":"Zedless","pinned":false,"text":"see https://example.com","long":false,"chars":23,"files":[],"w":0,"h":0,"bytes":23,"hash":18446744073709551615}"##,
        r##"{"id":"4","kind":"text","time":1766400000,"app":"Microsoft Visual Studio Code","pinned":true,"text":"#E87D0D","long":false,"chars":7,"files":[],"w":0,"h":0,"bytes":7,"hash":18446744073709551615}"##,
        r##"{"id":"5","kind":"text","time":1766400000,"app":"Windows PowerShell","pinned":false,"text":"#fa0","long":false,"chars":4,"files":[],"w":0,"h":0,"bytes":4,"hash":18446744073709551615}"##,
        r##"{"id":"6","kind":"text","time":1766400000,"app":"","pinned":false,"text":"#12","long":false,"chars":3,"files":[],"w":0,"h":0,"bytes":3,"hash":18446744073709551615}"##,
        r##"{"id":"7","kind":"text","time":1766400000,"app":"My Terminal","pinned":false,"text":"https://example.com/long","long":true,"chars":24,"files":[],"w":0,"h":0,"bytes":24,"hash":18446744073709551615}"##,
        r##"{"id":"9","kind":"text","time":1766400000,"app":"Drawer","pinned":false,"text":" \n\t","long":false,"chars":3,"files":[],"w":0,"h":0,"bytes":3,"hash":18446744073709551615}"##,
        r##"{"id":"10","kind":"image","time":1766400000,"app":"Zed","pinned":false,"text":"","long":false,"chars":0,"files":[],"w":640,"h":480,"bytes":0,"hash":18446744073709551615}"##,
        r##"{"id":"11","kind":"files","time":1766400000,"app":"Explorer","pinned":false,"text":"","long":false,"chars":0,"files":["C:\\"],"w":0,"h":0,"bytes":0,"hash":18446744073709551615}"##,
        r##"{"id":"12","kind":"files","time":1766400000,"app":"Explorer","pinned":false,"text":"","long":false,"chars":0,"files":["C:\\a b\\ג.mov","D:\\x\\","\\\\nas\\share\\f.txt"],"w":0,"h":0,"bytes":0,"hash":18446744073709551615}"##,
        r##"{"id":"13","kind":"files","time":1766400000,"app":"Zed","pinned":false,"text":"","long":false,"chars":0,"files":[],"w":0,"h":0,"bytes":0,"hash":18446744073709551615}"##,
    ];

    /// A text, as if its files were in `dir`.
    pub fn entry(text: &str, dir: &Path) -> Entry {
        let body = text_body(text.into(), false, text.chars().count(), text.len() as u64);
        Entry { id: "1-1".into(), time: 0, pinned: false, content: Content { body: placed(body, dir, "1-1"), origin: Origin::Unknown }, hash: 0 }
    }

    pub fn picture_of(png: &[u8]) -> Copied {
        Copied::Image { png: png.into(), picture: Picture::from_png(png).unwrap() }
    }

    #[test]
    fn kept_on_their_own() {
        let root = std::env::temp_dir().join(format!("drawer-kept-{}", std::process::id()));
        let _gone = Temp(root.clone());
        let (a, b) = (root.join("a"), root.join("b"));
        let long = "é".repeat(INLINE);
        let e = write_to(Copied::Text { text: long.clone(), html: Some(b"<b>".to_vec()), rtf: None }, a.clone()).unwrap();
        let copy = copy_to(&e, &a, b.clone()).unwrap();
        delete_from(&e, &a);
        assert_eq!(std::fs::read_dir(&a).unwrap().count(), 0);
        assert_eq!(std::fs::read_to_string(file(&b, &copy.id, "txt")).unwrap(), long);
        assert_eq!(copy.content.text().unwrap().unwrap(), long);
        assert!(file(&b, &copy.id, "html").exists());
        // its text is gone, so there's nothing to keep, and nothing is left
        assert!(copy_to(&e, &a, root.join("c")).is_err());
        assert_eq!(std::fs::read_dir(root.join("c")).unwrap().count(), 0);
    }

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> (Temp, Store) {
        let dir = std::env::temp_dir().join(format!("drawer-test-clip-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Temp(dir.clone()), Store::open(dir).unwrap())
    }

    fn text(t: &str) -> Copied {
        Copied::Text { text: t.into(), html: None, rtf: None }
    }

    fn image(shade: u8) -> Copied {
        let picture = Picture { w: 40, h: 30, rgba: [shade, 0, 0, 255].repeat(1200) };
        Copied::Image { png: picture.to_png().unwrap(), picture }
    }

    fn texts(s: &Store) -> Vec<&str> {
        s.entries.iter().map(|e| start(e)).collect()
    }

    fn start(e: &Entry) -> &str {
        match &e.content.body {
            Body::Text(t) => &t.start,
            _ => "",
        }
    }

    #[test]
    fn failed_edits_leave_memory_index_and_payloads_in_sync() {
        let (_t, mut s) = temp("rollback");
        s.add(text(&"a".repeat(INLINE + 1)), "X".into(), 1).unwrap();
        let original = s.entries.clone();
        let id = &original[0].id;
        let payload = file(s.dir(), id, "txt");
        use std::os::windows::fs::OpenOptionsExt;
        let _held = std::fs::File::options().read(true).share_mode(1).open(list_path(s.dir())).unwrap();
        assert!(s.toggle_pin(id).is_err());
        assert_eq!(s.entries, original);
        assert!(s.import(vec![image(2)], "CopyQ").is_err());
        assert_eq!(s.entries, original);
        assert!(s.add(text("replacing"), "X".into(), 1).is_err());
        assert_eq!(s.entries, original);
        assert_eq!(read(s.dir()).unwrap(), original);
        assert!(payload.exists());
        assert_eq!(std::fs::read_dir(s.dir()).unwrap().count(), 3); // the list, its lock and the payload
    }

    #[test]
    fn lost_index_does_not_destroy_recoverable_files() {
        let (_t, mut s) = temp("missing-index");
        s.add(text(&"a".repeat(INLINE + 1)), "X".into(), 1).unwrap();
        let payload = file(s.dir(), &s.entries[0].id, "txt");
        std::fs::remove_file(list_path(s.dir())).unwrap();
        let mut reopened = Store::open(s.dir().into()).unwrap();
        reopened.add(text("fresh"), "X".into(), 1).unwrap();
        assert!(payload.exists());
    }

    #[test]
    fn edits_start_from_what_is_on_disk() {
        let (_t, mut a) = temp("fresh");
        let mut b = Store::open(a.dir().into()).unwrap();
        a.add(text("1"), "X".into(), 10).unwrap();
        b.add(text(&"b".repeat(INLINE + 1)), "X".into(), 10).unwrap();
        a.add(text("3"), "X".into(), 10).unwrap();
        assert_eq!(texts(&a), ["3", &"b".repeat(INLINE), "1"]);
        assert_eq!(read(a.dir()).unwrap(), a.entries);
        // an edit that fails doesn't take the other's files with it
        let long = a.entries[1].id.clone();
        b.remove(&a.entries[0].id.clone()).unwrap();
        assert!(a.edit(|_| Err::<(), _>("no".into())).is_err() && a.remove("1-1").is_err());
        assert_eq!(a.entries, b.entries);
        assert!(file(a.dir(), &long, "txt").exists());
        // the list lost while Drawer runs isn't an empty one
        std::fs::remove_file(list_path(a.dir())).unwrap();
        assert!(a.toggle_pin(&long).unwrap_err().contains("disappeared"));
        assert!(a.clear().is_err() && a.add(text("4"), "X".into(), 1).is_err());
        assert!(!list_path(a.dir()).exists() && file(a.dir(), &long, "txt").exists());
        assert_eq!(a.entries, b.entries);
    }

    #[test]
    fn an_empty_or_newly_created_index_can_also_disappear() {
        let (_t, mut first) = temp("empty-index");
        let mut other = Store::open(first.dir().into()).unwrap();
        first.clear().unwrap();
        let mut opened_empty = Store::open(first.dir().into()).unwrap();
        assert!(other.remove("1").is_err()); // saw the index, but didn't save
        std::fs::remove_file(list_path(first.dir())).unwrap();
        for s in [&mut first, &mut opened_empty, &mut other] {
            assert!(s.add(text("new"), "X".into(), 1).is_err());
            assert!(!list_path(s.dir()).exists());
        }
    }

    #[test]
    fn damaged_fields_never_cost_a_pinned_payload() {
        let (_t, mut s) = temp("fields");
        let long = "a".repeat(INLINE + 1);
        s.add(text(&long), "X".into(), 1).unwrap();
        s.toggle_pin(&s.entries[0].id.clone()).unwrap();
        let before = s.entries.clone();
        let index = list_path(s.dir());
        let good = before[0].to_json();
        for key in good.as_object().unwrap().keys() {
            let mut missing = good.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(Entry::from_json(&missing, s.dir()).is_none(), "{key}");
        }
        for (key, bad) in [
            ("pinned", json!("true")), ("long", json!(1)), ("text", json!(false)),
            ("files", json!("x")), ("files", json!(["x", null])), ("app", json!(null)),
            ("time", json!(-1)), ("chars", json!("1")), ("bytes", json!(0.5)),
            ("hash", json!(null)), ("w", json!(u64::MAX)), ("h", json!("0")),
        ] {
            let mut row = good.clone();
            row[key] = bad;
            let damaged = format!("{row}\n");
            std::fs::write(&index, &damaged).unwrap();
            assert!(Store::open(s.dir().into()).is_err(), "{key}");
            assert!(s.add(text("new"), "X".into(), 1).is_err(), "{key}");
            assert_eq!(s.entries, before);
            assert_eq!(std::fs::read_to_string(&index).unwrap(), damaged);
            assert_eq!(std::fs::read_to_string(file(s.dir(), &before[0].id, "txt")).unwrap(), long);
        }
    }

    #[test]
    fn a_list_damaged_meanwhile_is_left_alone() {
        let (_t, mut s) = temp("damaged");
        s.add(text(&"a".repeat(INLINE + 1)), "X".into(), 10).unwrap();
        let before = s.entries.clone();
        let good = std::fs::read(list_path(s.dir())).unwrap();
        for bad in [&good[..good.len() / 2], &[0xff][..], &[0; 9]] {
            std::fs::write(list_path(s.dir()), bad).unwrap();
            assert!(s.add(text("new"), "X".into(), 1).is_err() && s.clear().is_err());
            assert_eq!((std::fs::read(list_path(s.dir())).unwrap(), &s.entries), (bad.to_vec(), &before));
            assert!(Store::open(s.dir().into()).is_err());
        }
        assert!(file(s.dir(), &before[0].id, "txt").exists());
    }

    #[test]
    fn formatting_that_cannot_be_read_is_not_dropped() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_t, mut s) = temp("formats");
        let with = |html: Option<&str>, rtf: Option<&str>| Copied::Text { text: "a".into(), html: html.map(|t| t.into()), rtf: rtf.map(|t| t.into()) };
        s.add(with(Some("<b>"), None), "X".into(), 10).unwrap();
        let before = s.entries.clone();
        let html = file(s.dir(), &before[0].id, "html");
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&html).unwrap();
        assert!(s.add(with(None, Some("{rtf}")), "X".into(), 10).is_err());
        drop(held);
        assert_eq!((&s.entries, &read(s.dir()).unwrap()), (&before, &before));
        assert_eq!(std::fs::read(&html).unwrap(), b"<b>");
        s.add(with(None, Some("{rtf}")), "X".into(), 10).unwrap();
        let id = &s.entries[0].id;
        assert!(s.entries.len() == 1 && !html.exists());
        assert_eq!((std::fs::read(file(s.dir(), id, "html")).unwrap(), std::fs::read(file(s.dir(), id, "rtf")).unwrap()), (b"<b>".to_vec(), b"{rtf}".to_vec()));
    }

    #[test]
    fn saved_and_read_back() {
        let (_t, mut s) = temp("saved");
        s.add(text("one\nשתיים\t\"3\""), "Zed".into(), 10).unwrap();
        s.add(Copied::Files(vec!["C:\\a b\\ג.mov".into(), "D:\\".into()]), "Explorer".into(), 10).unwrap();
        s.add(image(9), "Blender".into(), 10).unwrap();
        let back = Store::open(s.dir().into()).unwrap();
        assert_eq!(back.entries, s.entries);
        assert!(matches!(&back.entries[0].content.body, Body::Image(i) if i.size == (40, 30) && i.icon().exists() && i.view().exists()));
    }

    #[test]
    fn imported_go_after_ours_without_what_we_have() {
        let (_t, mut s) = temp("import");
        s.add(text("ours"), "X".into(), 10).unwrap();
        s.add(text("both"), "X".into(), 10).unwrap();
        assert_eq!(s.import(vec![text("new"), text("both"), image(3), text("old")], "CopyQ").unwrap(), 3);
        assert_eq!(texts(&s), ["both", "ours", "new", "", "old"]);
        assert_eq!((s.entries[2].when(), s.entries[0].when().is_some()), (None, true));
        assert_eq!((s.entries[2].content.origin.name(), s.unpinned()), ("CopyQ", 5));
        assert_eq!(Store::open(s.dir().into()).unwrap().entries, s.entries);
    }

    #[test]
    fn copied_again_moves_up_and_keeps_pin_and_formatting() {
        let (_t, mut s) = temp("again");
        s.add(Copied::Text { text: "a".into(), html: Some(b"<b>a</b>".to_vec()), rtf: None }, "X".into(), 10).unwrap();
        let id = s.entries[0].id.clone();
        s.toggle_pin(&id).unwrap();
        s.add(text("b"), "X".into(), 10).unwrap();
        s.add(text("a"), "Y".into(), 10).unwrap();
        assert_eq!(texts(&s), ["a", "b"]);
        assert_eq!((s.entries[0].id.as_str(), s.entries[0].pinned, s.entries[0].content.origin.name()), (id.as_str(), true, "Y"));
        assert!(file(s.dir(), &id, "html").exists());
        s.touch(&s.entries[1].id.clone()).unwrap();
        assert_eq!(texts(&s), ["b", "a"]);
    }

    #[test]
    fn oldest_go_but_not_the_pinned() {
        let (_t, mut s) = temp("trim");
        s.add(image(1), "X".into(), 3).unwrap();
        s.add(text("pin"), "X".into(), 3).unwrap();
        s.toggle_pin(&s.entries[0].id.clone()).unwrap();
        for t in ["1", "2", "3"] {
            s.add(text(t), "X".into(), 3).unwrap();
        }
        assert_eq!(texts(&s), ["3", "2", "1", "pin"]);
        assert_eq!(std::fs::read_dir(s.dir()).unwrap().count(), 2); // the list and its lock: the image's files went with it
        s.clear().unwrap();
        assert_eq!(texts(&s), ["pin"]);
        s.remove(&s.entries[0].id.clone()).unwrap();
        assert!(Store::open(s.dir().into()).unwrap().entries.is_empty());
    }

    #[test]
    fn long_text_goes_to_a_file() {
        let (_t, mut s) = temp("long");
        let t = format!("x{}", "א".repeat(INLINE));
        s.add(text(&t), "X".into(), 10).unwrap();
        let e = &s.entries[0];
        let Body::Text(kept) = &e.content.body else { panic!() };
        assert!(kept.full.is_some() && kept.start.len() <= INLINE && kept.chars == INLINE + 1);
        assert_eq!(e.content.text().unwrap().unwrap(), t);
        assert_eq!(std::fs::read_to_string(file(s.dir(), &e.id, "txt")).unwrap(), t);
    }

    /// Shown as before entries held a `Content`, and written the same.
    #[test]
    fn older_rows_look_and_save_the_same() {
        let dir = Path::new(r"C:\clips");
        let entries = parse(&ROWS.join("\n"), dir).unwrap();
        assert_eq!(entries.iter().map(|e| e.to_json().to_string()).collect::<Vec<_>>(), ROWS);
        let got: Vec<_> = entries.iter().map(|e| (e.content.title(), e.content.look(), e.content.is_code())).collect();
        let plain = |title: &str, code| (title.to_string(), Look::Plain, code);
        assert_eq!(got, [
            plain("Hello שלום", true),
            ("https://example.com/a?b=c".into(), Look::Link, false),
            plain("see https://example.com", true),
            ("#E87D0D".into(), Look::Color(0xE87D0D), true),
            ("#fa0".into(), Look::Color(0xFFAA00), true),
            plain("#12", false),
            plain("https://example.com/long", true), // the start of a long one
            plain("", false),
            plain("Image 640 × 480", false),
            plain("C:", false),
            plain("ג.mov and 2 more", false),
            plain("", false),
        ]);
        let icons: Vec<_> = entries.iter().map(|e| e.content.icon()).collect();
        use Icon::*;
        assert_eq!(icons, [
            Sign("code"), Sign("link"), Sign("code"), Swatch(0xE87D0D), Swatch(0xFFAA00), Sign("file-text"), Sign("code"), Sign("file-text"),
            Picture(r"C:\clips\10.icon.png".into()), OfFile("C:\\".into()), OfFile(r"C:\a b\ג.mov".into()), Sign("file"),
        ]);
        // what they're dragged out as
        let files: Vec<PathBuf> = entries.iter().flat_map(|e| e.content.files()).collect();
        assert_eq!(files.iter().map(|f| f.to_str().unwrap()).collect::<Vec<_>>(), [r"C:\clips\10.png", "C:\\", r"C:\a b\ג.mov", r"D:\x\", r"\\nas\share\f.txt"]);
        let long = |e: &Entry| matches!(&e.content.body, Body::Text(t) if t.full.as_deref() == Some(Path::new(r"C:\clips\7.txt")));
        assert_eq!(entries.iter().filter(|e| long(e)).count(), 1);
    }

    /// Every kind: kept, read back from the list, and all of it still there.
    #[test]
    fn every_kind_survives_the_list() {
        let (_t, mut s) = temp("kinds");
        let long = format!("start\r\n{}end", "ש".repeat(INLINE));
        let formatted = |t: &str| Copied::Text { text: t.into(), html: Some(b"<b>".to_vec()), rtf: Some(b"{rtf}".to_vec()) };
        let Copied::Image { png, .. } = image(5) else { unreachable!() };
        for new in [formatted("short"), text(&long), image(5), Copied::Files(vec![r"C:\a b\ג.mov".into(), "D:\\".into()])] {
            s.add(new, "Zed".into(), 10).unwrap();
        }
        let back = read(s.dir()).unwrap();
        assert_eq!(back, s.entries);
        let [files, picture, long_text, short] = &back[..] else { panic!() };
        assert_eq!(short.content.text().unwrap().unwrap(), "short");
        let Body::Text(t) = &short.content.body else { panic!() };
        assert_eq!([&t.html, &t.rtf].map(|f| std::fs::read(f.as_ref().unwrap()).unwrap()), [b"<b>".to_vec(), b"{rtf}".to_vec()]);
        assert_eq!(long_text.content.text().unwrap().unwrap(), long);
        assert_eq!(files.content.files(), [PathBuf::from(r"C:\a b\ג.mov"), "D:\\".into()]);
        let Body::Image(i) = &picture.content.body else { panic!() };
        assert_eq!((std::fs::read(&i.png).unwrap(), i.bytes), (png.clone(), png.len() as u64));
        assert_eq!((files.content.text(), picture.content.text()), (Ok(None), Ok(None)));

        // and new rows are written as ever
        let row = |e: &Entry, kind: &str, rest: &str| format!(r#"{{"id":"{}","kind":"{kind}","time":{},"app":"Zed","pinned":false,{rest},"hash":{}}}"#, e.id, e.time, e.hash);
        assert_eq!(short.to_json().to_string(), row(short, "text", r#""text":"short","long":false,"chars":5,"files":[],"w":0,"h":0,"bytes":5"#));
        assert_eq!(files.to_json().to_string(), row(files, "files", r#""text":"","long":false,"chars":0,"files":["C:\\a b\\ג.mov","D:\\"],"w":0,"h":0,"bytes":0"#));
        assert_eq!(picture.to_json().to_string(), row(picture, "image", &format!(r#""text":"","long":false,"chars":0,"files":[],"w":40,"h":30,"bytes":{}"#, png.len())));
        let long_row = long_text.to_json().to_string();
        assert!(long_row.ends_with(&format!(r#""long":true,"chars":{},"files":[],"w":0,"h":0,"bytes":{},"hash":{}}}"#, INLINE + 10, long.len(), long_text.hash)));
    }

    #[test]
    fn an_id_is_no_path() {
        // a doctored id can't name a file elsewhere
        let mut bad = entry("", Path::new("")).to_json();
        bad["id"] = json!("..\\x");
        assert!(Entry::from_json(&bad, Path::new("")).is_none());
    }
}
