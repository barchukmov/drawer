//! What was copied: a collection in `clipboard\history.jsonl` next to the exe,
//! and beside it the files of entries that need them (images, formatted or
//! long text). `crate::collections` reads and saves it; here is what an entry
//! is, and what's the clipboard's own: a copy that's there already moves up,
//! the images' share of the disk, and what's brought from elsewhere. Only the
//! tray writes here; the window reads the list and asks the tray for changes.

use super::hash::{self, Hash};
use super::picture::Picture;
use crate::collections::{self, is_id, loose_id, About, Change, Collection, Handles, Names, Policy, Record, Refusal, Tx};
use crate::core::content::{read_optional, Body, Content, ImageRef, Origin, Text};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Longer text goes to a file; the list keeps its start, to show and search.
const INLINE: usize = 16 << 10;
/// The images together take no more than this; the oldest go first.
const MAX_IMAGE_BYTES: u64 = 1 << 30;

/// What the list has as the program of what Drawer put on the clipboard.
pub const DRAWER: &str = "Drawer";

/// What the list says of a text that Drawer made, beside [`DRAWER`].
const MADE: [(Origin, &str); 3] = [(Origin::Screen, "screen-text"), (Origin::Dictation, "dictation"), (Origin::Cleaned, "cleaned-text")];

/// `app` and `made` of a row. An older build that moves an entry up, copied
/// again in another program, only knows the first: then that's what counts. So
/// it does if a newer build made something this one doesn't know; what the row
/// says of it stays (see `collections`).
fn origin_of(app: &str, made: Option<&str>) -> Origin {
    let made = made.filter(|_| app == DRAWER).and_then(|made| MADE.iter().find(|m| m.1 == made));
    made.map_or_else(|| app.into(), |m| m.0.clone())
}

/// For an entry that another list has too, where nobody asks what it was made
/// from: only the program.
fn elsewhere(origin: &Origin) -> Origin {
    origin.name().into()
}

/// A content in the list: `content`, and what the list knows about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    /// Seconds since 1970; 0 if not known (brought from elsewhere).
    pub time: u64,
    pub pinned: bool,
    pub content: Content,
    hash: Hash,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl Entry {
    pub fn when(&self) -> Option<SystemTime> {
        if self.time == 0 { None } else { UNIX_EPOCH.checked_add(Duration::from_secs(self.time)) }
    }
}

impl Record for Entry {
    fn id(&self) -> &str {
        &self.id
    }

    fn to_json(&self) -> Value {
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
        let mut row = json!({
            "id": self.id, "kind": kind, "time": self.time, "app": self.content.origin.name(), "pinned": self.pinned, "text": text, "long": long,
            "chars": chars, "files": files, "w": size.0, "h": size.1, "bytes": bytes, "hash": self.hash.value,
        });
        // Rows have always been without it, and older builds expect them so.
        if self.hash.version != hash::VERSION {
            row["hash_v"] = self.hash.version.into();
        }
        // Nor do they know of this one.
        if let Some((_, made)) = MADE.iter().find(|m| m.0 == self.content.origin) {
            row["origin"] = (*made).into();
        }
        row
    }

    fn from_json(v: &Value, dir: &Path) -> Option<Entry> {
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
        let version = v.get("hash_v").map_or(Some(hash::VERSION), Value::as_u64)?;
        let made = v.get("origin").map_or(Some(None), |made| made.as_str().map(Some))?;
        Some(Entry {
            id: id.into(),
            time: v["time"].as_u64()?,
            pinned: v["pinned"].as_bool()?,
            content: Content { body: placed(body, |what| file(dir, id, what)), origin: origin_of(v["app"].as_str()?, made) },
            hash: Hash { version, value: v["hash"].as_u64()? },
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

/// The content with its files being `file`'s. The list doesn't say whether a
/// text has formatting: its files do, by being there.
fn placed(mut body: Body, file: impl Fn(&str) -> PathBuf) -> Body {
    match &mut body {
        Body::Text(t) => {
            t.full = t.full.is_some().then(|| file("txt"));
            (t.html, t.rtf) = (Some(file("html")), Some(file("rtf")));
        }
        Body::Image(i) => i.png = file("png"),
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

/// What a file is, and what's in it.
type Payload = (&'static str, Vec<u8>);

impl Copied {
    /// What the list has of it, and the files for the rest.
    fn unpack(self) -> Result<(Body, Vec<Payload>), String> {
        Ok(match self {
            Copied::Text { mut text, html, rtf } => {
                let (chars, bytes, long) = (text.chars().count(), text.len() as u64, text.len() > INLINE);
                let mut files = Vec::new();
                if long {
                    let start = text[..text.floor_char_boundary(INLINE)].into();
                    files.push(("txt", std::mem::replace(&mut text, start).into_bytes()));
                }
                files.extend(html.map(|bytes| ("html", bytes)));
                files.extend(rtf.map(|bytes| ("rtf", bytes)));
                (text_body(text, long, chars, bytes), files)
            }
            Copied::Files(files) => (Body::Files(files.into_iter().map(PathBuf::from).collect()), Vec::new()),
            Copied::Image { png, picture } => {
                // Sharp at 200% in the window's preview and rows.
                let small = |p: Picture| p.to_png().ok_or("Could not scale the copied image");
                let (view, icon) = (small(picture.fit(760, 720))?, small(picture.square(64))?);
                (image_body((picture.w, picture.h), png.len() as u64), vec![("png", png), ("view.png", view), ("icon.png", icon)])
            }
        })
    }
}

/// The clipboard history's rules.
pub struct Copies;

pub type Store = Collection<Copies>;

impl Policy for Copies {
    type Record = Entry;

    const NAMES: Names = Names { one: "copy", all: "the clipboard history" };
    const FILES: &'static [&'static str] = &["txt", "html", "rtf", "png", "view.png", "icon.png"];

    fn stays(&self, e: &Entry) -> bool {
        e.pinned
    }

    /// The oldest past `keep`, or past the images' share of the disk. An older
    /// image doesn't take the place of a bigger one that went.
    fn trim(&self, entries: &[Entry], keep: usize) -> Vec<String> {
        let (mut n, mut images) = (0, 0u64);
        let too_many = |e: &&Entry| {
            n += 1;
            let mut full = false;
            if let Body::Image(i) = &e.content.body {
                images = images.saturating_add(i.bytes);
                full = images > MAX_IMAGE_BYTES;
            }
            // The one just copied stays, however big.
            n > 1 && (n > keep || full)
        };
        entries.iter().filter(|e| !e.pinned).filter(too_many).map(|e| e.id.clone()).collect()
    }
}

/// What the window may change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edit {
    /// Not "the other way around": so already, it stays so.
    Pin,
    Unpin,
    Remove,
    /// Everything but the pinned. The dictations are another list's.
    Clear,
}

impl Handles for Copies {
    type Verb = Edit;

    fn about(what: Edit) -> About {
        match what {
            Edit::Pin | Edit::Unpin | Edit::Remove => About::Entry,
            Edit::Clear => About::All,
        }
    }

    fn run(store: &mut Store, what: Edit, id: &str) -> Change<()> {
        match what {
            Edit::Pin | Edit::Unpin => store.update(id, |e| e.pinned = what == Edit::Pin),
            Edit::Remove => store.remove(id),
            Edit::Clear => store.clear().told(),
        }
    }
}

impl Store {
    /// Puts what was copied first. Copied before: the same entry moves up,
    /// still pinned if it was, with the time and the origin of this copy. Then
    /// the oldest past `keep` go; none if it isn't known (None).
    pub fn copied(&mut self, new: Copied, from: Origin, keep: Option<usize>) -> Change<()> {
        self.edit(move |tx| {
            let hash = new.hash();
            let old = tx.entries().iter().find(|e| e.hash == hash).map(|e| (e.id.clone(), e.pinned));
            match (old, new) {
                (Some((id, pinned)), Copied::Text { text, html, rtf }) if html.is_some() || rtf.is_some() => {
                    // Another entry in its place, as saved files are never written over.
                    let html = if html.is_some() { html } else { format(tx, &id, "html")? };
                    let rtf = if rtf.is_some() { rtf } else { format(tx, &id, "rtf")? };
                    let newer = make(tx, Copied::Text { text, html, rtf }, from, now(), hash)?;
                    tx.remove(&id)?;
                    tx.insert_first(Entry { pinned, ..newer })?;
                }
                (Some((id, _)), _) => {
                    tx.update(&id, |e| (e.time, e.content.origin) = (now(), from))?;
                    // Another build's word on an earlier copy says nothing of this one.
                    tx.forget(&id, "origin");
                    tx.to_front(&id)?;
                }
                (None, new) => {
                    let new = make(tx, new, from, now(), hash)?;
                    tx.insert_first(new)?;
                }
            }
            tx.trim(keep);
            Ok(())
        })
    }

    /// Copies from elsewhere, newest first, after ours as older ones; what
    /// we have already is left out. When they were copied isn't known.
    /// Returns how many came in.
    ///
    /// `make_room` hears how many there'd be, without the pinned, and sees to
    /// it that the next copy doesn't push them out. If it can't, none come in.
    pub fn import(&mut self, items: Vec<Copied>, app: &str, make_room: impl FnOnce(usize) -> Result<(), String>) -> Change<usize> {
        self.edit(move |tx| {
            let before = tx.entries().len();
            let mut hashes: HashSet<_> = tx.entries().iter().map(|e| e.hash).collect();
            for new in items {
                let hash = new.hash();
                if hashes.insert(hash) {
                    let e = make(tx, new, app.into(), 0, hash)?;
                    tx.insert_last(e)?;
                }
            }
            make_room(tx.entries().iter().filter(|e| !e.pinned).count())?;
            Ok(tx.entries().len() - before)
        })
    }

    /// Used again: to the front, if it's still there.
    pub fn touch(&mut self, id: &str) -> Change<()> {
        self.edit(|tx| {
            if tx.get(id).is_none() {
                return Ok(());
            }
            tx.update(id, |e| e.time = now())?;
            tx.to_front(id)
        })
    }
}

/// A format the entry has. One that can't be read isn't one it hasn't: a
/// new entry without it would take its place.
fn format(tx: &Tx<Copies>, id: &str, what: &str) -> Result<Option<Vec<u8>>, Refusal> {
    read_optional(&tx.file(id, what)).map_err(|e| format!("Could not read the formatting of the earlier copy: {e}").into())
}

/// A new entry, still to be added, with its files written.
fn make<P: Policy>(tx: &mut Tx<P>, new: Copied, origin: Origin, time: u64, hash: Hash) -> Result<Entry, Refusal> {
    let (body, files) = new.unpack()?;
    let id = tx.new_id();
    for (what, bytes) in files {
        tx.write_file(&id, what, &bytes)?;
    }
    let content = Content { body: placed(body, |what| tx.file(&id, what)), origin };
    Ok(Entry { id, time, pinned: false, content, hash })
}

// What the saved items (`crate::saved_texts::store`) keep are entries as well,
// with the same files.

/// Of something just copied, or dropped, for another list.
pub fn make_new<P: Policy>(tx: &mut Tx<P>, new: Copied) -> Result<Entry, Refusal> {
    // Before it takes the place of a good one. A text is written as it is.
    if matches!(&new, Copied::Image { png, .. } if Picture::from_png(png).is_none()) {
        return Err("That image is damaged.".into());
    }
    let hash = new.hash();
    make(tx, new, Origin::Unknown, now(), hash)
}

/// Of an entry of the list in the folder `from`: it can go there while this one
/// stays.
pub fn make_copy<P: Policy>(tx: &mut Tx<P>, e: &Entry, from: &Path) -> Result<Entry, Refusal> {
    let mut files = Vec::new();
    for &what in Copies::FILES {
        let bytes = read_optional(&file(from, &e.id, what)).map_err(|err| Refusal::Rule(format!("Could not read that copy: {err}")))?;
        if needs(&e.content.body) == Some(what) {
            match &bytes {
                None => return Err("That copy is gone.".into()),
                Some(bytes) if !is_whole(&e.content.body, bytes) => return Err("That copy's file is damaged.".into()),
                Some(_) => {}
            }
        }
        files.extend(bytes.map(|bytes| (what, bytes)));
    }
    let id = tx.new_id();
    for (what, bytes) in files {
        tx.write_file(&id, what, &bytes)?;
    }
    let content = Content { body: placed(e.content.body.clone(), |what| tx.file(&id, what)), origin: elsewhere(&e.content.origin) };
    Ok(Entry { id, pinned: false, content, ..*e })
}

/// The file without which there's nothing to copy.
pub fn needs(body: &Body) -> Option<&'static str> {
    match body {
        Body::Image(_) => Some("png"),
        Body::Text(t) => t.full.as_ref().map(|_| "txt"),
        Body::Files(_) => None,
    }
}

/// Whether these can be all of the file it [`needs`]: an image that opens, or a
/// text as long as it was. After a crash, a file can be that long and all zeros.
pub fn is_whole(body: &Body, bytes: &[u8]) -> bool {
    match body {
        Body::Image(_) => Picture::from_png(bytes).is_some(),
        Body::Text(t) => bytes.len() as u64 == t.bytes && std::str::from_utf8(bytes).is_ok() && bytes.iter().any(|b| *b != 0),
        Body::Files(_) => true,
    }
}

pub fn dir() -> PathBuf {
    std::env::current_exe().map(|p| p.with_file_name("clipboard")).unwrap_or_else(|_| "clipboard".into())
}

/// The list as saved, to show it; empty if there's none yet.
pub fn read(dir: &Path) -> Result<Vec<Entry>, String> {
    collections::read::<Copies>(dir).map(Option::unwrap_or_default).map_err(|why| Copies::says(&why))
}

pub fn file(dir: &Path, id: &str, what: &str) -> PathBuf {
    dir.join(format!("{id}.{what}"))
}

// Entries kept outside the history (`crate::saved_texts`), in a folder
// without a list.

fn loose(dir: &Path) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    Ok(loose_id::<Copies>(dir))
}

/// A new entry with its files in `dir`.
pub fn write_to(new: Copied, dir: PathBuf) -> Result<Entry, String> {
    let hash = new.hash();
    let (body, files) = new.unpack()?;
    let id = loose(&dir)?;
    for (what, bytes) in files {
        if let Err(e) = std::fs::write(file(&dir, &id, what), bytes) {
            delete_files(&id, &dir);
            return Err(format!("Could not save what was copied: {e}"));
        }
    }
    let content = Content { body: placed(body, |what| file(&dir, &id, what)), origin: Origin::Unknown };
    Ok(Entry { id, time: now(), pinned: false, content, hash })
}

/// A copy of an entry, its files copied from one folder to the other.
pub fn copy_to(e: &Entry, from: &Path, dir: PathBuf) -> Result<Entry, String> {
    let id = loose(&dir)?;
    let content = Content { body: placed(e.content.body.clone(), |what| file(&dir, &id, what)), origin: elsewhere(&e.content.origin) };
    let new = Entry { id, pinned: false, content, ..*e };
    for what in Copies::FILES {
        match std::fs::copy(file(from, &e.id, what), file(&dir, &new.id, what)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                delete_files(&new.id, &dir);
                return Err(format!("Could not save it: {err}"));
            }
            _ => {}
        }
    }
    if needs(&new.content.body).is_some_and(|what| !file(&dir, &new.id, what).exists()) {
        delete_files(&new.id, &dir);
        return Err("That copy is gone.".into());
    }
    Ok(new)
}

pub fn delete_from(e: &Entry, dir: &Path) {
    delete_files(&e.id, dir);
}

fn delete_files(id: &str, dir: &Path) {
    for what in Copies::FILES {
        let _ = std::fs::remove_file(file(dir, id, what));
    }
}

#[cfg(test)]
pub(super) fn parse(text: &str, dir: &Path) -> Option<Vec<Entry>> {
    text.lines().map(|line| Entry::from_json(&serde_json::from_str(line).ok()?, dir)).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::base::storage::cut::{self, How};
    use crate::base::storage::Step;
    use crate::base::messages::Request;
    use crate::collections::{Cleared, Outcome, Worker};
    use crate::core::content::{Icon, Look};
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt as _;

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
        let body = placed(text_body(text.into(), false, text.chars().count(), text.len() as u64), |what| file(dir, "1-1", what));
        Entry { id: "1-1".into(), time: 0, pinned: false, content: Content { body, origin: Origin::Unknown }, hash: Hash { version: hash::VERSION, value: 0 } }
    }

    pub fn picture_of(png: &[u8]) -> Copied {
        Copied::Image { png: png.into(), picture: Picture::from_png(png).unwrap() }
    }

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn folder(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("drawer-test-clip-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn open(dir: &Path) -> Result<Store, Refusal> {
        Store::open(dir.into(), Copies)
    }

    fn temp(name: &str) -> (Temp, Store) {
        let t = folder(name);
        let s = open(&t.0).unwrap();
        (t, s)
    }

    fn list(dir: &Path) -> PathBuf {
        dir.join(Copies::LIST)
    }

    /// Saved, or why not.
    fn add(s: &mut Store, new: Copied, app: &str, keep: usize) -> Result<(), Refusal> {
        s.copied(new, app.into(), Some(keep)).outcome.whole()
    }

    fn import(s: &mut Store, items: Vec<Copied>) -> Result<usize, Refusal> {
        s.import(items, "CopyQ", |_| Ok(())).outcome.whole()
    }

    fn edit(s: &mut Store, what: Edit, id: &str) -> Result<(), Refusal> {
        Copies::run(s, what, id).outcome.whole()
    }

    fn text(t: &str) -> Copied {
        Copied::Text { text: t.into(), html: None, rtf: None }
    }

    fn with(t: &str, html: Option<&str>, rtf: Option<&str>) -> Copied {
        Copied::Text { text: t.into(), html: html.map(|t| t.into()), rtf: rtf.map(|t| t.into()) }
    }

    fn image(shade: u8) -> Copied {
        let picture = Picture { w: 40, h: 30, rgba: [shade, 0, 0, 255].repeat(1200) };
        Copied::Image { png: picture.to_png().unwrap(), picture }
    }

    fn long(of: &str) -> String {
        of.repeat(INLINE + 1)
    }

    fn id(s: &Store, at: usize) -> String {
        s.entries()[at].id.clone()
    }

    fn texts(s: &Store) -> Vec<&str> {
        let start = |e| match e {
            &Entry { content: Content { body: Body::Text(ref t), .. }, .. } => t.start.as_str(),
            _ => "",
        };
        s.entries().iter().map(start).collect()
    }

    /// Whether it has HTML, and RTF.
    fn formats_of(e: &Entry) -> [bool; 2] {
        let Body::Text(t) = &e.content.body else { panic!() };
        [&t.html, &t.rtf].map(|f| f.as_ref().unwrap().exists())
    }

    /// All that's in a folder but the lock, by name.
    fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let names = fs::read_dir(dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).filter(|n| n != "history.lock");
        let mut all: Vec<_> = names.map(|n| (n.clone(), fs::read(dir.join(n)).unwrap())).collect();
        all.sort();
        all
    }

    fn names(dir: &Path) -> Vec<String> {
        files(dir).into_iter().map(|f| f.0).collect()
    }

    /// A folder as the builds before `collections` left it: every kind.
    fn old_history(dir: &Path) -> String {
        let whole = format!("start\r\n{}end", "ש".repeat(INLINE));
        let start = &whole[..INLINE - 1]; // where a character ends
        let start = serde_json::to_string(start).unwrap();
        let rows = [
            r##"{"id":"1766400000005-3","kind":"text","time":1766400005,"app":"Zed","pinned":false,"text":"Hello \"שלום\"","long":false,"chars":12,"files":[],"w":0,"h":0,"bytes":16,"hash":8687988539318649664}"##.to_string(),
            format!(r##"{{"id":"1766400000004-2","kind":"text","time":1766400004,"app":"","pinned":false,"text":{start},"long":true,"chars":16394,"files":[],"w":0,"h":0,"bytes":32778,"hash":5219653728642711859}}"##),
            r##"{"id":"1766400000003-1","kind":"image","time":1766400003,"app":"Blender","pinned":false,"text":"","long":false,"chars":0,"files":[],"w":640,"h":480,"bytes":22,"hash":7385101995348016600}"##.into(),
            r##"{"id":"1766400000002-7","kind":"text","time":1766400002,"app":"Google Chrome","pinned":true,"text":"#E87D0D","long":false,"chars":7,"files":[],"w":0,"h":0,"bytes":7,"hash":6195858626718026901}"##.into(),
            r##"{"id":"1766400000001-1","kind":"files","time":0,"app":"CopyQ","pinned":false,"text":"","long":false,"chars":0,"files":["C:\\a b\\ג.mov","D:\\"],"w":0,"h":0,"bytes":0,"hash":5978343757922866711}"##.into(),
        ];
        let rows: String = rows.iter().map(|r| format!("{r}\n")).collect();
        for (name, bytes) in [
            ("history.jsonl", rows.as_bytes()),
            ("1766400000005-3.html", b"<b>Hello</b>"),
            ("1766400000005-3.rtf", b"{\\rtf Hello}"),
            ("1766400000004-2.txt", whole.as_bytes()),
            ("1766400000003-1.png", b"\x89PNG as it was copied"),
            ("1766400000003-1.view.png", b"\x89PNG view"),
            ("1766400000003-1.icon.png", b"\x89PNG icon"),
            ("1766400000002-7.html", b"<i>"),
        ] {
            fs::write(dir.join(name), bytes).unwrap();
        }
        whole
    }

    #[test]
    fn an_older_history_is_read_and_written_byte_for_byte() {
        let t = folder("older");
        let whole = old_history(&t.0);
        let before = files(&t.0);
        let mut s = open(&t.0).unwrap();
        assert_eq!(files(&t.0), before); // opening it writes nothing
        assert_eq!(read(&t.0).unwrap(), s.entries());
        let [formatted, long, picture, pinned, moved] = s.entries() else { panic!() };
        assert_eq!((long.content.text().unwrap().unwrap().as_ref(), formats_of(formatted)), (whole.as_str(), [true, true]));
        assert_eq!((pinned.pinned, formats_of(pinned), pinned.when().is_some()), (true, [true, false], true));
        assert_eq!((moved.when(), moved.content.files().len()), (None, 2));
        assert!(matches!(&picture.content.body, Body::Image(i) if i.size == (640, 480) && [&i.png, &i.view(), &i.icon()].iter().all(|f| f.exists())));

        // Written again, with one row different and then the same.
        let id = id(&s, 0);
        edit(&mut s, Edit::Pin, &id).unwrap();
        let pinned = files(&t.0);
        assert_ne!(pinned, before);
        edit(&mut s, Edit::Pin, &id).unwrap(); // it's so already
        assert_eq!(files(&t.0), pinned);
        edit(&mut s, Edit::Unpin, &id).unwrap();
        assert_eq!(files(&t.0), before);
        edit(&mut s, Edit::Unpin, &id).unwrap();
        assert_eq!(files(&t.0), before);
    }

    /// The hash is what it was, so what older builds saved isn't there twice.
    #[test]
    fn what_an_older_build_kept_is_known_when_copied_again() {
        let t = folder("older-again");
        let whole = old_history(&t.0);
        let before = names(&t.0);
        let mut s = open(&t.0).unwrap();
        let picture = Picture { w: 1, h: 1, rgba: vec![0; 4] };
        let files = Copied::Files(vec![r"C:\a b\ג.mov".into(), "D:\\".into()]);
        for new in [text("#E87D0D"), files, Copied::Image { png: b"\x89PNG as it was copied".to_vec(), picture }, text(&whole), text("Hello \"שלום\"")] {
            add(&mut s, new, "New", 10).unwrap();
        }
        let ids: Vec<_> = s.entries().iter().map(|e| (e.id.as_str(), e.content.origin.name())).collect();
        assert_eq!(ids, ["1766400000005-3", "1766400000004-2", "1766400000003-1", "1766400000001-1", "1766400000002-7"].map(|id| (id, "New")));
        assert_eq!(names(&t.0), before);
    }

    /// Of another version, a hash says nothing here, and stays as it is.
    #[test]
    fn a_newer_builds_hash_is_kept_and_not_compared() {
        let (t, mut s) = temp("hash-version");
        add(&mut s, text("a"), "X", 10).unwrap();
        let mut row = s.entries()[0].to_json();
        assert_eq!(row.as_object().unwrap().len(), 13);
        row["hash_v"] = json!(2);
        fs::write(list(&t.0), format!("{row}\n")).unwrap();
        add(&mut s, text("a"), "Y", 10).unwrap();
        assert_eq!(texts(&s), ["a", "a"]);
        let rows = fs::read_to_string(list(&t.0)).unwrap();
        assert_eq!(rows.lines().nth(1), Some(row.to_string().as_str()));
        row["hash_v"] = json!("2");
        assert!(Entry::from_json(&row, &t.0).is_none());
    }

    #[test]
    fn what_drawer_made_says_so_and_older_builds_read_it() {
        let (t, mut s) = temp("origin");
        for (new, from) in [("a", Origin::Screen), ("b", Origin::Dictation), ("c", Origin::Cleaned), ("d", DRAWER.into()), ("e", Origin::Unknown)] {
            s.copied(text(new), from, None).outcome.whole().unwrap();
        }
        let rows = |s: &Store| -> Vec<Value> { fs::read_to_string(list(s.dir())).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect() };
        let said: Vec<_> = rows(&s).iter().map(|r| (r["app"].as_str().unwrap().to_string(), r.get("origin").cloned())).collect();
        let drawer = |made: Option<&str>| (DRAWER.to_string(), made.map(Value::from));
        assert_eq!(said, [(String::new(), None), drawer(None), drawer(Some("cleaned-text")), drawer(Some("dictation")), drawer(Some("screen-text"))]);
        assert_eq!(read(&t.0).unwrap(), s.entries());
        assert_eq!(s.entries().last().unwrap().content.origin, Origin::Screen);

        // Copied again elsewhere, it's from there, and nothing is left of it.
        add(&mut s, text("a"), "Zed", 10).unwrap();
        assert_eq!((rows(&s)[0]["app"].as_str(), rows(&s)[0].get("origin")), (Some("Zed"), None));
        s.copied(text("a"), Origin::Cleaned, None).outcome.whole().unwrap();
        assert_eq!(rows(&s)[0]["origin"], "cleaned-text");
    }

    /// Rows that builds before and after this one make of it.
    #[test]
    fn an_origin_this_build_cannot_use_stays_in_the_list() {
        let (t, mut s) = temp("origin-other");
        add(&mut s, text("a"), DRAWER, 10).unwrap();
        let good = s.entries()[0].to_json();
        // An older build copied it again in Zed; a newer one has more of them.
        for (app, made) in [("Zed", "cleaned-text"), (DRAWER, "translation"), (DRAWER, "")] {
            let mut row = good.clone();
            (row["app"], row["origin"]) = (app.into(), made.into());
            fs::write(list(&t.0), format!("{row}\n")).unwrap();
            assert_eq!(read(&t.0).unwrap()[0].content.origin, Origin::App(app.into()));
            let id = id(&s, 0);
            edit(&mut s, Edit::Pin, &id).unwrap();
            row["pinned"] = true.into();
            assert_eq!(fs::read_to_string(list(&t.0)).unwrap(), format!("{row}\n"));
        }
        for bad in [Value::Null, json!(1), json!(["screen-text"])] {
            let mut row = good.clone();
            row["origin"] = bad;
            assert!(Entry::from_json(&row, &t.0).is_none());
        }
    }

    /// It was about an earlier copy: what's written is of this one.
    #[test]
    fn an_origin_left_by_another_build_goes_when_copied_again() {
        let (t, mut s) = temp("origin-stale");
        add(&mut s, text("a"), DRAWER, 10).unwrap();
        let good = s.entries()[0].to_json();
        for (app, made) in [("Zed", "cleaned-text"), (DRAWER, "translation")] {
            for (from, says) in [(DRAWER.into(), None), ("Blender".into(), None), (Origin::Unknown, None), (Origin::Screen, Some("screen-text"))] {
                let mut row = good.clone();
                (row["app"], row["origin"], row["later"]) = (app.into(), made.into(), json!(1));
                fs::write(list(&t.0), format!("{row}\n")).unwrap();
                // Used again, it's the same copy still.
                let id = id(&s, 0);
                s.touch(&id).outcome.whole().unwrap();
                let saved = || serde_json::from_str::<Value>(&fs::read_to_string(list(&t.0)).unwrap()).unwrap();
                assert_eq!(saved()["origin"], made);
                s.copied(text("a"), from.clone(), Some(10)).outcome.whole().unwrap();
                assert_eq!((saved().get("origin").and_then(Value::as_str), &saved()["later"]), (says, &json!(1)), "{app} {made} {from:?}");
                assert_eq!(read(&t.0).unwrap()[0].content.origin, from);
            }
        }
    }

    /// The saved items' rows are read by who knows of no origin.
    #[test]
    fn an_origin_stays_in_the_history() {
        let (t, mut s) = temp("origin-elsewhere");
        s.copied(text("a"), Origin::Screen, None).outcome.whole().unwrap();
        let e = s.entries()[0].clone();
        let copies = [copy_to(&e, &t.0, t.0.join("saved")).unwrap(), s.edit(|tx| make_copy(tx, &e, &t.0)).outcome.whole().unwrap()];
        for copy in copies {
            assert_eq!((copy.content.origin.name(), copy.to_json().get("origin")), (DRAWER, None));
        }
    }

    #[test]
    fn clearing_says_what_became_of_them() {
        let (_t, mut s) = temp("cleared");
        for new in ["pin", "1", "2"] {
            add(&mut s, text(new), "X", 10).unwrap();
        }
        let pin = id(&s, 2);
        edit(&mut s, Edit::Pin, &pin).unwrap();
        let cleared = |gone| Cleared { gone, kept: 1, ..Default::default() };
        assert!(matches!(s.clear().outcome, Outcome::Committed(c) if c == cleared(2)));
        assert!(matches!(s.clear().outcome, Outcome::Unchanged(c) if c == cleared(0)));
        // Who asked for it hears that nothing came of it, but not of an empty list.
        assert_eq!(edit(&mut s, Edit::Clear, "").unwrap_err().about(&Copies::NAMES), "Nothing was cleared: everything there is kept.");
        assert_eq!(texts(&s), ["pin"]);
        add(&mut s, text("3"), "X", 10).unwrap();
        edit(&mut s, Edit::Clear, "").unwrap();
        edit(&mut s, Edit::Remove, &pin).unwrap();
        edit(&mut s, Edit::Clear, "").unwrap();
        assert!(s.entries().is_empty());
    }

    #[test]
    fn kept_on_their_own() {
        let root = folder("kept");
        let (a, b) = (root.0.join("a"), root.0.join("b"));
        let long = "é".repeat(INLINE);
        let e = write_to(with(&long, Some("<b>"), None), a.clone()).unwrap();
        let copy = copy_to(&e, &a, b.clone()).unwrap();
        delete_from(&e, &a);
        assert_eq!(fs::read_dir(&a).unwrap().count(), 0);
        assert_eq!(fs::read_to_string(file(&b, &copy.id, "txt")).unwrap(), long);
        assert_eq!(copy.content.text().unwrap().unwrap(), long);
        assert!(file(&b, &copy.id, "html").exists());
        // its text is gone, so there's nothing to keep, and nothing is left
        assert!(copy_to(&e, &a, root.0.join("c")).is_err());
        assert_eq!(fs::read_dir(root.0.join("c")).unwrap().count(), 0);
    }

    #[test]
    fn failed_edits_leave_memory_index_and_payloads_in_sync() {
        let (t, mut s) = temp("rollback");
        add(&mut s, text(&long("a")), "X", 1).unwrap();
        let (original, before) = (s.entries().to_vec(), files(&t.0));
        let id = id(&s, 0);
        let _held = fs::File::options().read(true).share_mode(1).open(list(&t.0)).unwrap();
        assert!(edit(&mut s, Edit::Pin, &id).is_err());
        assert_eq!(s.entries(), original);
        assert!(import(&mut s, vec![image(2)]).is_err());
        assert_eq!(s.entries(), original);
        assert!(add(&mut s, text("replacing"), "X", 1).is_err());
        assert_eq!((s.entries(), read(&t.0).unwrap()), (&original[..], original.clone()));
        assert_eq!(files(&t.0), before);
    }

    #[test]
    fn lost_index_does_not_destroy_recoverable_files() {
        let (t, mut s) = temp("missing-index");
        add(&mut s, text(&long("a")), "X", 1).unwrap();
        let payload = file(&t.0, &id(&s, 0), "txt");
        fs::remove_file(list(&t.0)).unwrap();
        let mut reopened = open(&t.0).unwrap();
        add(&mut reopened, text("fresh"), "X", 1).unwrap();
        assert!(payload.exists());
    }

    #[test]
    fn edits_start_from_what_is_on_disk() {
        let (t, mut a) = temp("fresh");
        let mut b = open(&t.0).unwrap();
        add(&mut a, text("1"), "X", 10).unwrap();
        add(&mut b, text(&long("b")), "X", 10).unwrap();
        add(&mut a, text("3"), "X", 10).unwrap();
        assert_eq!(texts(&a), ["3", &"b".repeat(INLINE), "1"]);
        assert_eq!(read(&t.0).unwrap(), a.entries());
        // an edit that fails doesn't take the other's files with it
        let long = id(&a, 1);
        edit(&mut b, Edit::Remove, &id(&a, 0)).unwrap();
        assert!(matches!(edit(&mut a, Edit::Remove, "1-1"), Err(Refusal::Missing)));
        assert_eq!(a.entries(), b.entries());
        assert!(file(&t.0, &long, "txt").exists());
        // the list lost while Drawer runs isn't an empty one
        fs::remove_file(list(&t.0)).unwrap();
        assert!(matches!(edit(&mut a, Edit::Pin, &long), Err(Refusal::Lost)));
        assert!(edit(&mut a, Edit::Clear, "").is_err() && add(&mut a, text("4"), "X", 1).is_err() && a.touch(&long).outcome.whole().is_err());
        assert!(!list(&t.0).exists() && file(&t.0, &long, "txt").exists());
        assert_eq!(a.entries(), b.entries());
    }

    #[test]
    fn an_empty_or_newly_created_index_can_also_disappear() {
        let (t, mut first) = temp("empty-index");
        let mut other = open(&t.0).unwrap();
        fs::write(list(&t.0), "").unwrap();
        let mut opened_empty = open(&t.0).unwrap();
        for s in [&mut first, &mut other] {
            assert!(edit(s, Edit::Remove, "1").is_err()); // saw the index, but didn't save
        }
        fs::remove_file(list(&t.0)).unwrap();
        for s in [&mut first, &mut opened_empty, &mut other] {
            assert!(add(s, text("new"), "X", 1).is_err());
            assert!(!list(&t.0).exists());
        }
    }

    #[test]
    fn damaged_fields_never_cost_a_pinned_payload() {
        let (t, mut s) = temp("fields");
        let long = long("a");
        add(&mut s, text(&long), "X", 1).unwrap();
        let id = id(&s, 0);
        edit(&mut s, Edit::Pin, &id).unwrap();
        let before = s.entries().to_vec();
        let good = before[0].to_json();
        for key in good.as_object().unwrap().keys() {
            let mut missing = good.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(Entry::from_json(&missing, &t.0).is_none(), "{key}");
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
            fs::write(list(&t.0), &damaged).unwrap();
            assert!(matches!(open(&t.0), Err(Refusal::Damaged(1))), "{key}");
            assert!(add(&mut s, text("new"), "X", 1).is_err(), "{key}");
            assert_eq!(s.entries(), before);
            assert_eq!(fs::read_to_string(list(&t.0)).unwrap(), damaged);
            assert_eq!(fs::read_to_string(file(&t.0, &id, "txt")).unwrap(), long);
        }
    }

    #[test]
    fn a_list_damaged_meanwhile_is_left_alone() {
        let (t, mut s) = temp("damaged");
        add(&mut s, text(&long("a")), "X", 10).unwrap();
        let before = s.entries().to_vec();
        let good = fs::read(list(&t.0)).unwrap();
        for bad in [&good[..good.len() / 2], &[0xff][..], &[0; 9]] {
            fs::write(list(&t.0), bad).unwrap();
            assert!(add(&mut s, text("new"), "X", 1).is_err() && edit(&mut s, Edit::Clear, "").is_err());
            assert_eq!((fs::read(list(&t.0)).unwrap(), s.entries()), (bad.to_vec(), &before[..]));
            assert!(open(&t.0).is_err() && read(&t.0).unwrap_err().starts_with("Could not read the clipboard history"));
        }
        assert!(file(&t.0, &before[0].id, "txt").exists());
    }

    #[test]
    fn formatting_that_cannot_be_read_is_not_dropped() {
        let (t, mut s) = temp("formats");
        add(&mut s, with("a", Some("<b>"), None), "X", 10).unwrap();
        let before = s.entries().to_vec();
        let html = file(&t.0, &before[0].id, "html");
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(&html).unwrap();
        assert!(add(&mut s, with("a", None, Some("{rtf}")), "X", 10).is_err());
        drop(held);
        assert_eq!((s.entries(), read(&t.0).unwrap()), (&before[..], before.clone()));
        assert_eq!(fs::read(&html).unwrap(), b"<b>");
        add(&mut s, with("a", None, Some("{rtf}")), "X", 10).unwrap();
        let id = id(&s, 0);
        assert!(s.entries().len() == 1 && !html.exists());
        assert_eq!((fs::read(file(&t.0, &id, "html")).unwrap(), fs::read(file(&t.0, &id, "rtf")).unwrap()), (b"<b>".to_vec(), b"{rtf}".to_vec()));
    }

    #[test]
    fn imported_go_after_ours_without_what_we_have() {
        let (t, mut s) = temp("import");
        for new in ["ours", "both", "pin"] {
            add(&mut s, text(new), "X", 10).unwrap();
        }
        let pin = id(&s, 0);
        edit(&mut s, Edit::Pin, &pin).unwrap();
        let items = || vec![text("new"), text("both"), image(3), text("old"), text("new")];
        // Without room for them the next copy would push them out: none, then.
        let before = files(&t.0);
        let refused = s.import(items(), "CopyQ", |_| Err("The limit couldn't be raised.".into()));
        assert!(matches!(refused.outcome, Outcome::Refused(Refusal::Rule(_))));
        assert_eq!(files(&t.0), before);

        let mut room = 0;
        let came = s.import(items(), "CopyQ", |count| Ok(room = count));
        assert!(matches!(came.outcome, Outcome::Committed(3)) && came.refresh);
        assert_eq!((texts(&s), room), (vec!["pin", "both", "ours", "new", "", "old"], 5));
        assert_eq!((s.entries()[3].when(), s.entries()[3].content.origin.name(), s.entries()[1].when().is_some()), (None, "CopyQ", true));
        assert_eq!(read(&t.0).unwrap(), s.entries());
        // All of them are there: with that limit, the next copy only takes the oldest.
        add(&mut s, text("next"), "X", room).unwrap();
        assert_eq!(texts(&s), ["next", "pin", "both", "ours", "new", ""]);
        assert_eq!(import(&mut s, vec![text("ours"), image(3)]).unwrap(), 0);
    }

    #[test]
    fn copied_again_moves_up_and_keeps_pin_and_formatting() {
        let (t, mut s) = temp("again");
        add(&mut s, with("a", Some("<b>a</b>"), None), "X", 10).unwrap();
        let first = id(&s, 0);
        edit(&mut s, Edit::Pin, &first).unwrap();
        add(&mut s, text("b"), "X", 10).unwrap();
        // The same text from another program is a copy as any other.
        let again = s.copied(text("a"), "Y".into(), Some(10));
        assert!(matches!(again.outcome, Outcome::Committed(())) && again.refresh);
        assert_eq!(texts(&s), ["a", "b"]);
        assert_eq!((s.entries()[0].id.as_str(), s.entries()[0].pinned, s.entries()[0].content.origin.name()), (first.as_str(), true, "Y"));
        assert!(file(&t.0, &first, "html").exists());
        let b = id(&s, 1);
        s.touch(&b).outcome.whole().unwrap();
        assert_eq!(texts(&s), ["b", "a"]);
        let gone = s.touch("1-1");
        assert!(matches!(gone.outcome, Outcome::Unchanged(())) && !gone.refresh);
        // With formatting it's another entry, pinned as the first.
        add(&mut s, with("a", None, Some("{rtf}")), "Z", 10).unwrap();
        let new = id(&s, 0);
        assert_eq!((texts(&s), s.entries()[0].pinned, new != first), (vec!["a", "b"], true, true));
        assert_eq!(names(&t.0), [format!("{new}.html"), format!("{new}.rtf"), "history.jsonl".into()]);
    }

    #[test]
    fn oldest_go_but_not_the_pinned() {
        let (t, mut s) = temp("trim");
        add(&mut s, image(1), "X", 3).unwrap();
        add(&mut s, text("pin"), "X", 3).unwrap();
        let pin = id(&s, 0);
        edit(&mut s, Edit::Pin, &pin).unwrap();
        for new in ["1", "2", "3"] {
            add(&mut s, text(new), "X", 3).unwrap();
        }
        assert_eq!(texts(&s), ["3", "2", "1", "pin"]);
        assert_eq!(names(&t.0), ["history.jsonl"]); // the image's files went with it
        add(&mut s, text("4"), "X", 0).unwrap();
        assert_eq!(texts(&s), ["4", "pin"]); // never the one just copied
        edit(&mut s, Edit::Clear, "").unwrap();
        assert_eq!(texts(&s), ["pin"]);
        edit(&mut s, Edit::Remove, &pin).unwrap();
        assert!(open(&t.0).unwrap().entries().is_empty());
    }

    /// Rows of images as big as they say, newest first, and their ids.
    fn images(dir: &Path, sizes: &[(u64, bool)]) {
        let row = |(i, (mb, pinned)): (usize, &(u64, bool))| {
            let content = Content { body: image_body((1, 1), mb << 20), origin: Origin::Unknown };
            Entry { id: i.to_string(), time: 1, pinned: *pinned, content, hash: Hash { version: hash::VERSION, value: i as u64 } }.to_json().to_string() + "\n"
        };
        fs::write(list(dir), sizes.iter().enumerate().map(row).collect::<String>()).unwrap();
    }

    #[test]
    fn images_have_their_share_of_the_disk() {
        let t = folder("images");
        // 600 MB fit, 500 more don't, and the smaller ones after them neither.
        let sizes = [(600, false), (900, true), (500, false), (10, false), (1024, true)];
        let left = |keep: Option<usize>| {
            images(&t.0, &sizes);
            fs::write(t.0.join("2.png"), "").unwrap();
            let mut s = open(&t.0).unwrap();
            s.copied(text("new"), Origin::Unknown, keep).outcome.whole().unwrap();
            let ids: Vec<String> = s.entries()[1..].iter().map(|e| e.id.clone()).collect();
            (ids.join(" "), t.0.join("2.png").exists())
        };
        assert_eq!(left(Some(100)), ("0 1 4".into(), false));
        // They count as the texts do.
        assert_eq!(left(Some(1)), ("1 4".into(), false));
        // Not known how much the user wants: all of it stays.
        assert_eq!(left(None), ("0 1 2 3 4".into(), true));

        // Exactly the limit is still fine, and the newest is whatever its size.
        let trimmed = |sizes: &[(u64, bool)]| {
            images(&t.0, sizes);
            Copies.trim(open(&t.0).unwrap().entries(), 100)
        };
        assert_eq!(trimmed(&[(512, false), (512, false)]), [""; 0]);
        assert_eq!(trimmed(&[(5000, false), (1, false)]), ["1"]);
        assert_eq!(trimmed(&[(u64::MAX >> 20, false), (u64::MAX >> 20, false), (1, false)]), ["1", "2"]);
    }

    #[test]
    fn without_a_known_limit_nothing_goes() {
        let (_t, mut s) = temp("unknown");
        import(&mut s, (0..600).map(|i| text(&i.to_string())).collect()).unwrap();
        s.copied(text("new"), "X".into(), None).outcome.whole().unwrap();
        assert_eq!(s.entries().len(), 601);
        add(&mut s, text("newer"), "X", 500).unwrap();
        assert_eq!((s.entries().len(), texts(&s)[..2].to_vec()), (500, vec!["newer", "new"]));
    }

    /// Whenever it's cut off, an entry in the list has its files.
    #[test]
    fn a_removed_ones_files_go_after_the_list_is_saved() {
        let t = folder("removal");
        old_history(&t.0);
        fs::write(t.0.join("9-9.txt"), "no entry has it").unwrap();
        let before = files(&t.0);
        let gone = "1766400000005-3";
        for how in [How::Error, How::Kill] {
            for step in [Step::Created, Step::HalfWritten, Step::Synced] {
                let mut s = open(&t.0).unwrap();
                cut::next(step, how);
                let removed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| edit(&mut s, Edit::Remove, gone).is_ok()));
                assert_eq!(removed.ok(), (how == How::Error).then_some(false));
                for f in fs::read_dir(&t.0).unwrap().map(|f| f.unwrap().path()) {
                    if f.to_string_lossy().contains(".tmp.") {
                        fs::remove_file(f).unwrap(); // what the kill left
                    }
                }
                assert_eq!(files(&t.0), before, "{step:?} {how:?}");
            }
        }
        let mut s = open(&t.0).unwrap();
        edit(&mut s, Edit::Remove, gone).unwrap();
        let mut left = before.clone();
        left.retain(|(name, _)| !name.starts_with(gone));
        left.iter_mut().filter(|(name, _)| name == "history.jsonl").for_each(|(_, list)| drop(list.drain(..=list.iter().position(|b| *b == b'\n').unwrap())));
        assert_eq!((files(&t.0), before.len() - left.len()), (left, 2));
    }

    #[test]
    fn long_text_goes_to_a_file() {
        let (t, mut s) = temp("long");
        let whole = format!("x{}", "א".repeat(INLINE));
        add(&mut s, text(&whole), "X", 10).unwrap();
        let e = &s.entries()[0];
        let Body::Text(kept) = &e.content.body else { panic!() };
        assert!(kept.full.is_some() && kept.start.len() == INLINE - 1 && kept.chars == INLINE + 1);
        assert_eq!(e.content.text().unwrap().unwrap(), whole);
        assert_eq!(fs::read_to_string(file(&t.0, &e.id, "txt")).unwrap(), whole);
        // Up to that it's all in the list.
        add(&mut s, text(&"y".repeat(INLINE)), "X", 10).unwrap();
        assert!(matches!(&s.entries()[0].content.body, Body::Text(t) if t.full.is_none() && t.start.len() == INLINE));
    }

    const CHILD: &str = "DRAWER_TEST_CLIP_CHILD";

    /// Copies of its own, two that all have, and one that goes again.
    fn copies(dir: &Path, who: &str) {
        let mut s = open(dir).unwrap();
        for i in 0..8 {
            add(&mut s, text(&long(&format!("{who}{i} "))), who, 1000).unwrap();
            add(&mut s, with(&format!("all {}", i % 2), Some(who), None), who, 1000).unwrap();
            add(&mut s, with(&format!("{who} not {i}"), Some("<b>"), None), who, 1000).unwrap();
            let gone = id(&s, 0);
            edit(&mut s, Edit::Remove, &gone).unwrap();
        }
    }

    #[test]
    fn copies_as_another_process() {
        if let Some(dir) = std::env::var_os(CHILD) {
            copies(Path::new(&dir), &format!("child{}", std::process::id()));
        }
    }

    #[test]
    fn two_processes_on_one_folder_lose_nothing() {
        use std::os::windows::process::CommandExt as _;
        let t = folder("processes");
        let test = concat!(module_path!(), "::copies_as_another_process").split_once("::").unwrap().1;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env(CHILD, &t.0)
            .stdout(std::process::Stdio::null())
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        copies(&t.0, "here");
        assert!(child.wait().unwrap().success());
        let all = read(&t.0).unwrap();
        assert_eq!(all.len(), 8 * 2 + 2);
        let mut expected = vec!["history.jsonl".to_string()];
        for e in &all {
            let Body::Text(kept) = &e.content.body else { panic!() };
            assert_eq!(e.content.text().unwrap().unwrap().len() as u64, kept.bytes);
            expected.push(format!("{}.{}", e.id, if kept.full.is_some() { "txt" } else { "html" }));
        }
        expected.sort();
        assert_eq!(names(&t.0), expected);
    }

    /// Refused or not, a window hears of a list that isn't what it shows.
    #[test]
    fn a_refused_request_can_still_mean_reading_again() {
        let (t, mut other) = temp("requests");
        add(&mut other, text("a"), "X", 10).unwrap();
        let a = id(&other, 0);
        let (changed, news) = std::sync::mpsc::channel();
        let (worker, opened) = Worker::start(t.0.clone(), Copies, move || changed.send(()).unwrap()).unwrap();
        opened.wait().whole().unwrap();
        let ask = |what, id: &str| {
            let (tx, rx) = std::sync::mpsc::channel();
            worker.ask(Request { what, id: id.into() }, move |o| tx.send(o).unwrap()).map(|()| rx.recv().unwrap().whole())
        };
        for (what, id) in [(Edit::Pin, ""), (Edit::Remove, r"..\x"), (Edit::Clear, a.as_str())] {
            assert!(matches!(ask(what, id), Err(Refusal::Request)));
        }
        edit(&mut other, Edit::Remove, &a).unwrap();
        assert_eq!(ask(Edit::Remove, &a).unwrap().unwrap_err().about(&Copies::NAMES), "That copy is gone.");
        assert_eq!(ask(Edit::Pin, &a).unwrap().unwrap_err().about(&Copies::NAMES), "That copy is gone.");
        drop(worker);
        assert_eq!(news.iter().count(), 1); // the second found nothing new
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
        let (t, mut s) = temp("kinds");
        let long = format!("start\r\n{}end", "ש".repeat(INLINE));
        let Copied::Image { png, .. } = image(5) else { unreachable!() };
        for new in [with("short", Some("<b>"), Some("{rtf}")), text(&long), image(5), Copied::Files(vec![r"C:\a b\ג.mov".into(), "D:\\".into()])] {
            add(&mut s, new, "Zed", 10).unwrap();
        }
        let back = read(&t.0).unwrap();
        assert_eq!(back, s.entries());
        let [files, picture, long_text, short] = &back[..] else { panic!() };
        assert_eq!(short.content.text().unwrap().unwrap(), "short");
        let Body::Text(t) = &short.content.body else { panic!() };
        assert_eq!([&t.html, &t.rtf].map(|f| fs::read(f.as_ref().unwrap()).unwrap()), [b"<b>".to_vec(), b"{rtf}".to_vec()]);
        assert_eq!(long_text.content.text().unwrap().unwrap(), long);
        assert_eq!(files.content.files(), [PathBuf::from(r"C:\a b\ג.mov"), "D:\\".into()]);
        let Body::Image(i) = &picture.content.body else { panic!() };
        assert_eq!((fs::read(&i.png).unwrap(), i.bytes), (png.clone(), png.len() as u64));
        assert_eq!((files.content.text(), picture.content.text()), (Ok(None), Ok(None)));

        // and new rows are written as ever
        let row = |e: &Entry, kind: &str, rest: &str| format!(r#"{{"id":"{}","kind":"{kind}","time":{},"app":"Zed","pinned":false,{rest},"hash":{}}}"#, e.id, e.time, e.hash.value);
        assert_eq!(short.to_json().to_string(), row(short, "text", r#""text":"short","long":false,"chars":5,"files":[],"w":0,"h":0,"bytes":5"#));
        assert_eq!(files.to_json().to_string(), row(files, "files", r#""text":"","long":false,"chars":0,"files":["C:\\a b\\ג.mov","D:\\"],"w":0,"h":0,"bytes":0"#));
        assert_eq!(picture.to_json().to_string(), row(picture, "image", &format!(r#""text":"","long":false,"chars":0,"files":[],"w":40,"h":30,"bytes":{}"#, png.len())));
        let long_row = long_text.to_json().to_string();
        assert!(long_row.ends_with(&format!(r#""long":true,"chars":{},"files":[],"w":0,"h":0,"bytes":{},"hash":{}}}"#, INLINE + 10, long.len(), long_text.hash.value)));
    }

    #[test]
    fn an_id_is_no_path() {
        // a doctored id can't name a file elsewhere
        let mut bad = entry("", Path::new("")).to_json();
        bad["id"] = json!("..\\x");
        assert!(Entry::from_json(&bad, Path::new("")).is_none());
    }
}
