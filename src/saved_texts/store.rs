//! The saved items as a collection: `clipboard\saved\items.jsonl` next to the
//! exe, in the order the user has them, and beside it the files of those that
//! need them. `crate::collections` reads and saves it; here is what an item is,
//! and what's the saved items' own: names, and content that changes while the
//! item stays the same one.
//!
//! What points at an item (a shortcut, a pin, a nickname, its rank) knows it by
//! its [`SavedId`], so its name is only a label. Items from before may have the
//! same name twice; a new name is never another's.
//!
//! Its files are named by the entry it holds, not by its id: those are never
//! written over, so other content is another entry, and the files of the one
//! before go once the list without it is saved.
//!
//! Any process may change the list. Until the items have been moved here from
//! drawer.ini there's no list, and that's never an empty one: [`Store::open`]
//! refuses then. Whoever moves them makes it, also if there are none.

use super::SOURCE;
use crate::clipboard::store::{self as clips, Copied, Copies, Entry};
use crate::collections::{self, is_id, loose_id, Change, Collection, Names, Policy, Record, Refusal, Tx};
use crate::core::content::{read_optional, Body, Content, Origin};
use crate::core::refs::ItemRef;
use crate::settings::Secret;
use serde_json::{json, Map, Value};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

/// What an item is called by what points at it: `saved:<id>`.
const REF: &str = "saved:";

/// Names an item for good: made once, and says nothing about it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SavedId(String);

impl SavedId {
    /// A new one, for the items in `dir`. In a change, [`Tx::new_id`].
    pub fn new(dir: &Path) -> SavedId {
        SavedId(loose_id::<Saved>(dir))
    }

    /// One that was saved somewhere. None if it can't be one.
    pub fn parse(id: &str) -> Option<SavedId> {
        is_id(id).then(|| SavedId(id.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Of an [`ItemRef::id`]; None if that's not a saved item's.
    pub fn of_ref(id: &str) -> Option<SavedId> {
        SavedId::parse(id.strip_prefix(REF)?)
    }

    /// As an [`ItemRef::id`].
    pub fn to_ref(&self) -> String {
        format!("{REF}{}", self.0)
    }
}

/// An entry with files in the saved items' folder.
#[derive(Clone, PartialEq)]
pub struct Kept(
    pub Entry,
    /// What a newer build has of it that `Entry` doesn't.
    Map<String, Value>,
);

impl From<Entry> for Kept {
    fn from(e: Entry) -> Kept {
        Kept(e, Map::new())
    }
}

/// Only what kind it is: this may end up in the log.
impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match &self.0.content.body {
            Body::Text(t) if t.full.is_some() => "a long text",
            Body::Text(_) => "a text",
            Body::Files(_) => "files",
            Body::Image(_) => "an image",
        })
    }
}

/// Why a kept entry can't be copied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Broken {
    /// The file with all of it isn't there, or has nothing in it.
    Missing,
    /// One of its files is there, but can't be read.
    Unreadable,
    /// The file with all of it can be read, but was cut off or changed.
    Damaged,
}

impl Kept {
    pub fn to_json(&self) -> Value {
        let mut row = self.0.to_json();
        for (k, v) in &self.1 {
            row[k] = v.clone();
        }
        row
    }

    /// None if anything of it would be lost by saving it again.
    pub fn from_json(row: &Value, dir: &Path) -> Option<Kept> {
        let kept = Kept::from(Entry::from_json(row, dir)?);
        let known = kept.to_json();
        let known = known.as_object()?;
        let (known_now, mut unknown): (Map<_, _>, Map<_, _>) = row.as_object()?.clone().into_iter().partition(|(k, _)| known.contains_key(k));
        // The one field an entry leaves out at its default. Here it has that
        // value, or it would be known, and a wrong one is no entry.
        unknown.remove("hash_v");
        (known_now == *known).then_some(Kept(kept.0, unknown))
    }

    /// Whether it has only fields that this build knows.
    pub(super) fn is_known(&self) -> bool {
        self.1.is_empty()
    }

    /// Whether its files in `dir` are there and can be read, and the one with
    /// all of it is whole. Those of an image that only show it smaller, and a
    /// text's formatting, needn't be there. Where files that it only points to
    /// are is nobody's business here. Unpacks an image, so it takes a moment.
    pub fn check(&self, dir: &Path) -> Result<(), Broken> {
        let needs = clips::needs(&self.0.content.body);
        for &what in Copies::FILES {
            let file = clips::file(dir, &self.0.id, what);
            if needs == Some(what) {
                match read_optional(&file).map_err(|_| Broken::Unreadable)? {
                    None => return Err(Broken::Missing),
                    Some(bytes) if bytes.is_empty() => return Err(Broken::Missing),
                    Some(bytes) if !clips::is_whole(&self.0.content.body, &bytes) => return Err(Broken::Damaged),
                    Some(_) => {}
                }
            } else if std::fs::File::open(file).and_then(|mut f| f.read(&mut [0])).is_err_and(|e| e.kind() != ErrorKind::NotFound) {
                return Err(Broken::Unreadable);
            }
        }
        Ok(())
    }
}

/// `copy`, if it isn't a text to edit: an image, files, or a long text.
pub(super) fn whole(copy: Option<&Kept>) -> Option<&Entry> {
    copy.map(|k| &k.0).filter(|e| !matches!(&e.content.body, Body::Text(t) if t.full.is_none()))
}

/// What an item with this copies.
pub(super) fn content(text: &Secret, copy: Option<&Kept>) -> Content {
    // The line ends Windows programs expect.
    let text = || text.0.replace('\n', "\r\n");
    let Some(Kept(e, _)) = copy else { return Content::plain(text(), Origin::Unknown) };
    let mut content = e.content.clone();
    // Of a formatted text, the text is kept in the item.
    if let Body::Text(t) = &mut content.body {
        if t.full.is_none() {
            t.start = text();
        }
    }
    content
}

/// What an item has of an entry whose files were just written for it.
pub(super) fn made(mut e: Entry) -> (Secret, Option<Kept>) {
    let Body::Text(t) = &mut e.content.body else { return (Secret::default(), Some(e.into())) };
    if t.full.is_some() {
        // The start, to tell it by.
        t.start = t.start.trim_start().chars().take(200).collect();
        return (Secret::default(), Some(e.into()));
    }
    let text = Secret(std::mem::take(&mut t.start).replace("\r\n", "\n"));
    let formatted = t.is_formatted();
    (text, formatted.then(|| e.into()))
}

pub(super) fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The first with that name, whatever its case.
fn named<'a, T>(list: impl IntoIterator<Item = &'a T>, name: &str, name_of: impl Fn(&T) -> &str) -> Option<&'a T> {
    list.into_iter().find(|t| same(name_of(t), name))
}

/// `base`, or with a number after it if that's taken.
fn free(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let base = base.split_whitespace().collect::<Vec<_>>().join(" ");
    let base = if base.is_empty() { "Untitled".into() } else { base };
    (1..).map(|n| if n == 1 { base.clone() } else { format!("{base} {n}") }).find(|n| !taken(n)).unwrap_or(base)
}

/// A name as typed, with single spaces; not empty, and not another's: `taken`
/// gives what to say if it is.
fn checked(typed: &str, taken: impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let name = typed.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("A saved item needs a name.".into());
    }
    match taken(&name) {
        Some(why) => Err(why),
        None => Ok(name),
    }
}

#[derive(Clone, PartialEq)]
pub struct SavedItem {
    pub id: SavedId,
    pub name: String,
    /// It may be a key or a password: copying it leaves nothing in any
    /// clipboard history. All of them are, so far.
    pub private: bool,
    /// Empty if `copy` isn't a text, or is a long one.
    pub text: Secret,
    /// All there is to it but a plain text. Of a short text, its formatting.
    pub copy: Option<Kept>,
}

/// Nothing of the user's: this may end up in the log.
impl std::fmt::Debug for SavedItem {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "SavedItem(private: {}, text: {:?}, copy: {:?})", self.private, self.text, self.copy)
    }
}

impl SavedItem {
    /// Whether there's something to copy.
    pub fn is_set(&self) -> bool {
        self.text.is_set() || self.copy.is_some()
    }

    /// What isn't a text to edit: an image, files, or a long text.
    pub fn whole(&self) -> Option<&Entry> {
        whole(self.copy.as_ref())
    }

    /// What it copies.
    pub fn content(&self) -> Content {
        content(&self.text, self.copy.as_ref())
    }

    /// For what points at it.
    pub fn item_ref(&self) -> ItemRef {
        ItemRef { source: SOURCE.into(), id: self.id.to_ref(), title: self.name.clone() }
    }
}

impl Record for SavedItem {
    fn id(&self) -> &str {
        self.id.as_str()
    }

    fn stem(&self) -> Option<&str> {
        self.copy.as_ref().map(|k| k.0.id.as_str())
    }

    fn to_json(&self) -> Value {
        let copy = self.copy.as_ref().map_or(Value::Null, Kept::to_json);
        json!({"id": self.id.as_str(), "name": self.name, "private": self.private, "text": self.text.0, "copy": copy})
    }

    fn from_json(v: &Value, dir: &Path) -> Option<SavedItem> {
        let s = |k: &str| v[k].as_str().map(str::to_string);
        let copy = match v.get("copy")? {
            Value::Null => None,
            row => Some(Kept::from_json(row, dir)?),
        };
        let name = s("name").filter(|n| !n.trim().is_empty())?;
        Some(SavedItem { id: SavedId::parse(v["id"].as_str()?)?, name, private: v["private"].as_bool()?, text: Secret(s("text")?), copy })
    }
}

/// The saved items' rules: all of them stay until the user removes one.
pub struct Saved;

pub type Store = Collection<Saved>;

impl Policy for Saved {
    type Record = SavedItem;

    const NAMES: Names = Names { one: "saved item", all: "the saved items" };
    const LIST: &'static str = "items.jsonl";
    const FILES: &'static [&'static str] = Copies::FILES;
    const BEGINS: bool = false;

    fn says(why: &Refusal) -> String {
        about(why)
    }

    fn stays(&self, _: &SavedItem) -> bool {
        true
    }
}

/// What to call a new one.
pub enum Name {
    /// As typed: refused if it's another's.
    Typed(String),
    /// Like this, with a number if that's taken.
    Like(String),
}

/// What to keep.
pub enum What<'a> {
    Text(String),
    /// Just copied, or dropped.
    Copied(Copied),
    /// An entry of the clipboard history, whose files are in that folder.
    Entry(&'a Entry, &'a Path),
}

/// Writes what there is to write. Without formatting, a short text needs none.
fn put(tx: &mut Tx<Saved>, what: What) -> Result<(Secret, Option<Kept>), Refusal> {
    let e = match what {
        What::Text(text) => return Ok((Secret(text.replace("\r\n", "\n")), None)),
        What::Copied(new) => clips::make_new(tx, new)?,
        What::Entry(e, from) => clips::make_copy(tx, e, from)?,
    };
    Ok(made(e))
}

/// Like `base`, with a number if that's taken.
pub fn free_name(items: &[SavedItem], base: &str) -> String {
    free(base, |n| find(items, n).is_some())
}

/// A checked name for one of `items`, or a new one (`of`: None). The error goes
/// wherever a [`Refusal`] does, so it has no name in it.
pub fn check(items: &[SavedItem], typed: &str, of: Option<&SavedId>) -> Result<String, String> {
    checked(typed, |name| named(items.iter().filter(|t| Some(&t.id) != of), name, |t| &t.name).map(|_| "A saved item already has that name.".into()))
}

// All of these write files or wait for the disk, so they aren't for a UI
// thread. To remove one: [`Collection::remove`].
impl Store {
    /// A new one, after the others. Returns its id.
    pub fn save(&mut self, name: Name, what: What) -> Change<SavedId> {
        self.edit(|tx| {
            let name = match name {
                Name::Typed(typed) => check(tx.entries(), &typed, None)?,
                Name::Like(base) => free_name(tx.entries(), &base),
            };
            let (text, copy) = put(tx, what)?;
            let id = SavedId(tx.new_id());
            tx.insert_last(SavedItem { id: id.clone(), name, private: true, text, copy })?;
            Ok(id)
        })
    }

    /// Another text for one that is a text. The formatting was of the one
    /// before, so that goes.
    pub fn set_text(&mut self, id: &SavedId, text: &str) -> Change<()> {
        self.edit(|tx| {
            let now = tx.get(id.as_str()).ok_or(Refusal::Missing)?;
            // Another window may have put an image there.
            if now.whole().is_some() {
                return Err("That saved item isn't a text any more.".into());
            }
            let text = Secret(text.replace("\r\n", "\n"));
            if now.text == text {
                return Ok(());
            }
            tx.update(id.as_str(), |t| (t.text, t.copy) = (text, None))
        })
    }

    /// Other content for one, which stays the same one to all that points at it.
    pub fn replace(&mut self, id: &SavedId, what: What) -> Change<()> {
        self.edit(|tx| {
            tx.get(id.as_str()).ok_or(Refusal::Missing)?;
            let new = put(tx, what)?;
            tx.update(id.as_str(), |t| (t.text, t.copy) = new)
        })
    }

    /// Returns the name it has now. One that has the name already keeps it, also
    /// if it isn't the only one.
    pub fn rename(&mut self, id: &SavedId, typed: &str) -> Change<String> {
        self.edit(|tx| {
            let now = tx.get(id.as_str()).ok_or(Refusal::Missing)?;
            if now.name == typed {
                return Ok(now.name.clone());
            }
            let name = check(tx.entries(), typed, Some(id))?;
            tx.update(id.as_str(), |t| t.name = name.clone())?;
            Ok(name)
        })
    }

    /// To where it's the `to`th, from 0; past the end is last.
    pub fn move_to(&mut self, id: &SavedId, to: usize) -> Change<()> {
        self.edit(|tx| {
            let mut order: Vec<String> = tx.entries().iter().map(|t| t.id.0.clone()).collect();
            let at = order.iter().position(|x| x == id.as_str()).ok_or(Refusal::Missing)?;
            let moved = order.remove(at);
            order.insert(to.min(order.len()), moved);
            tx.sort_by_key(|t| order.iter().position(|x| x == t.id.as_str()));
            Ok(())
        })
    }
}

/// `clipboard\saved` next to the exe.
pub fn dir() -> PathBuf {
    clips::dir().join("saved")
}

/// The items as saved, to show or copy them. None if there's no list, which
/// doesn't mean that there are no items: they may still be in drawer.ini.
pub fn read(dir: &Path) -> Result<Option<Vec<SavedItem>>, Refusal> {
    collections::read::<Saved>(dir)
}

/// A list with these, for who makes the first one. None if it couldn't be read
/// back.
pub fn to_text(items: Vec<SavedItem>, dir: &Path) -> Option<String> {
    collections::to_text::<Saved>(items, dir)
}

/// The first with that name, whatever its case: the one that `text:<name>` was.
pub fn find<'a>(items: &'a [SavedItem], name: &str) -> Option<&'a SavedItem> {
    named(items, name, |t| &t.name)
}

/// For the user.
pub fn about(why: &Refusal) -> String {
    match why {
        // Drawer doesn't begin a new one, whatever is restarted.
        Refusal::Lost => "The list of your saved items is gone (items.jsonl in Drawer's clipboard\\saved folder), so nothing was changed. Put it back to have them again.".into(),
        why => why.about(&Saved::NAMES),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::base::storage::cut::{self, How};
    use crate::base::storage::Step;
    use crate::clipboard::picture::Picture;
    use crate::clipboard::store::tests::{entry, picture_of};
    use crate::collections::Outcome;
    use std::fs::{self, File};
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    pub struct Temp(pub PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub fn folder(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("drawer-test-saved-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn open(dir: &Path) -> Result<Store, Refusal> {
        Store::open(dir.into(), Saved)
    }

    fn list(dir: &Path) -> PathBuf {
        dir.join(Saved::LIST)
    }

    /// With an empty list, as after the move.
    pub fn temp(name: &str) -> (Temp, Store) {
        let t = folder(name);
        fs::write(list(&t.0), to_text(Vec::new(), &t.0).unwrap()).unwrap();
        let s = open(&t.0).unwrap();
        (t, s)
    }

    /// All that's in a folder but the lock, by name.
    pub fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let names = fs::read_dir(dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).filter(|n| !n.ends_with(".lock"));
        let mut all: Vec<_> = names.map(|n| (n.clone(), fs::read(dir.join(n)).unwrap())).collect();
        all.sort();
        all
    }

    fn text(t: &str) -> What<'static> {
        What::Text(t.into())
    }

    pub fn formatted(t: &str) -> Copied {
        Copied::Text { text: t.into(), html: Some(b"<b>".to_vec()), rtf: Some(b"{rtf}".to_vec()) }
    }

    pub fn long(t: &str) -> Copied {
        Copied::Text { text: format!(" \n{}", t.repeat(20_000)), html: None, rtf: None }
    }

    pub fn image() -> Copied {
        picture_of(&Picture { w: 40, h: 30, rgba: [200, 0, 0, 255].repeat(1200) }.to_png().unwrap())
    }

    pub fn paths() -> Copied {
        Copied::Files(vec![r"C:\a b\ג.mov".into(), "D:\\".into()])
    }

    fn save(s: &mut Store, name: &str, what: What) -> Result<SavedId, Refusal> {
        s.save(Name::Typed(name.into()), what).outcome.whole()
    }

    fn names(s: &Store) -> Vec<&str> {
        s.entries().iter().map(|t| t.name.as_str()).collect()
    }

    fn copied(t: &SavedItem) -> Option<String> {
        t.content().text().unwrap().map(|t| t.into_owned())
    }

    fn item(text: &str, copy: Option<Entry>) -> SavedItem {
        SavedItem { id: SavedId("1-1".into()), name: "notes".into(), private: true, text: Secret(text.into()), copy: copy.map(Kept::from) }
    }

    fn rows(dir: &Path) -> Vec<Value> {
        fs::read_to_string(list(dir)).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    /// The list, memory and files agree, and every item has what it needs.
    fn whole_list(s: &Store) {
        assert_eq!(read(s.dir()).unwrap().unwrap(), s.entries());
        for t in s.entries() {
            assert_eq!(t.copy.as_ref().map_or(Ok(()), |c| c.check(s.dir())), Ok(()));
        }
    }

    /// Without what a killed save left half written.
    fn without_temporaries(dir: &Path) {
        for f in fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()) {
            if f.to_string_lossy().contains(".tmp.") {
                fs::remove_file(f).unwrap();
            }
        }
    }

    // What an item copies.

    #[test]
    fn what_an_item_copies() {
        let t = item("one\ntwo", None);
        assert_eq!((copied(&t).as_deref(), t.content().link(), t.whole()), (Some("one\r\ntwo"), None, None));
        assert_eq!(item("https://a.b", None).content().link(), Some("https://a.b"));
        assert!(t.is_set() && !item("", None).is_set());
        // of a formatted one, the text as it's kept in the item
        let mut e = entry("", Path::new(r"C:\saved"));
        let t = item("x\ny", Some(e.clone()));
        assert_eq!((copied(&t).as_deref(), t.whole()), (Some("x\r\ny"), None));
        let Body::Text(text) = t.content().body else { panic!() };
        assert_eq!(text.html.as_deref(), Some(Path::new(r"C:\saved\1-1.html")));
        e.content.body = Body::Files(vec![r"C:\a".into()]);
        let t = item("", Some(e));
        assert_eq!((copied(&t), t.content().files()), (None, vec![r"C:\a".into()]));
        assert!(t.is_set() && t.whole().is_some());
    }

    #[test]
    fn never_in_the_log() {
        let mut e = entry("hush", Path::new(r"C:\hush"));
        let mut all = vec![item("hush", None), item("hush", Some(e.clone()))];
        let Body::Text(long) = &mut e.content.body else { unreachable!() };
        long.full = Some(r"C:\hush\1-1.txt".into());
        all.push(item("", Some(e.clone())));
        e.content.body = Body::Files(vec![r"C:\hush".into()]);
        all.push(item("", Some(e)));
        for t in all {
            let printed = format!("{:?}", SavedItem { name: "hush".into(), ..t });
            assert!(!printed.contains("hush") && !printed.contains("1-1"), "{printed}");
        }
    }

    // The list.

    #[test]
    fn every_kind_survives_the_list() {
        let (t, mut s) = temp("kinds");
        let before = files(&t.0);
        let Copied::Image { png, .. } = image() else { unreachable!() };
        let kinds = [
            ("plain", text("one\r\ntwo\t")),
            ("empty", text("")),
            ("link", text("https://a.b/?key=1")),
            ("sign", What::Copied(formatted("Best,\r\nBar"))),
            ("long", What::Copied(long("ש"))),
            ("image", What::Copied(image())),
            ("קבצים", What::Copied(paths())),
        ];
        for (name, what) in kinds {
            save(&mut s, name, what).unwrap();
        }
        let again = open(&t.0).unwrap();
        assert_eq!(again.entries(), s.entries());
        whole_list(&again);
        let [plain, empty, link, sign, long, image, paths] = again.entries() else { panic!() };
        assert_eq!((copied(plain).as_deref(), copied(empty).as_deref(), link.content().link()), (Some("one\r\ntwo\t"), Some(""), Some("https://a.b/?key=1")));
        assert_eq!((copied(sign).as_deref(), sign.text.0.as_str(), sign.whole()), (Some("Best,\r\nBar"), "Best,\nBar", None));
        let Body::Text(formats) = sign.content().body else { panic!() };
        assert_eq!([formats.html, formats.rtf].map(|f| fs::read(f.unwrap()).unwrap()), [b"<b>".to_vec(), b"{rtf}".to_vec()]);
        assert_eq!(copied(long).unwrap(), format!(" \n{}", "ש".repeat(20_000)));
        assert!(matches!(&long.whole().unwrap().content.body, Body::Text(t) if t.start == "ש".repeat(200)));
        assert_eq!(fs::read(&image.content().files()[0]).unwrap(), png);
        assert_eq!(paths.content().files(), [PathBuf::from(r"C:\a b\ג.mov"), "D:\\".into()]);
        assert!(again.entries().iter().all(|t| t.private && (t.is_set() || t.name == "empty")));

        assert_eq!(plain.to_json().to_string(), format!(r#"{{"id":"{}","name":"plain","private":true,"text":"one\ntwo\t","copy":null}}"#, plain.id.as_str()));
        // Their files go with them.
        for t in again.entries() {
            s.remove(t.id.as_str()).outcome.whole().unwrap();
        }
        assert_eq!(files(&t.0), before);
    }

    #[test]
    fn a_copy_from_the_history_is_one_of_its_own() {
        let (t, mut s) = temp("history");
        let history = folder("history-of");
        let kept = [formatted("sign"), long("x"), image()].map(|new| clips::write_to(new, history.0.clone()).unwrap());
        for (i, e) in kept.iter().enumerate() {
            save(&mut s, &i.to_string(), What::Entry(e, &history.0)).unwrap();
        }
        for (e, t) in kept.iter().zip(s.entries()) {
            let copy = &t.copy.as_ref().unwrap().0;
            assert!(copy.id != e.id && t.id.as_str() != copy.id && copy.time == e.time);
        }
        assert_eq!(files(&history.0).len(), files(&t.0).len() - 1);
        // One that can't be read, or is gone, isn't saved without its files.
        let held = File::options().read(true).share_mode(0).open(clips::file(&history.0, &kept[0].id, "rtf")).unwrap();
        fs::remove_file(clips::file(&history.0, &kept[1].id, "txt")).unwrap();
        let saved = files(&t.0);
        for e in &kept[..2] {
            assert!(matches!(save(&mut s, "new", What::Entry(e, &history.0)), Err(Refusal::Rule(_))));
            assert!(files(&t.0) == saved);
        }
        drop(held);
        fs::remove_dir_all(&history.0).unwrap();
        whole_list(&s);
    }

    /// The file without which there's nothing to copy, damaged in every way.
    pub fn damaged(what: &str, good: &[u8]) -> Vec<Vec<u8>> {
        let mut all = vec![good[..1].to_vec(), good[..good.len() / 2].to_vec(), vec![0; good.len()]];
        if what == "png" {
            all.extend([good[..8].to_vec(), b"not an image".to_vec()]);
        } else {
            let mut no_text = good.to_vec();
            no_text[9] = 0xff;
            all.extend([good[..good.len() - 1].to_vec(), [good, b"x"].concat(), no_text]);
        }
        all
    }

    #[test]
    fn a_damaged_file_is_not_a_kept_one() {
        let (t, mut s) = temp("check");
        for (what, new) in [("txt", long("ש")), ("png", image())] {
            let id = save(&mut s, what, What::Copied(new)).unwrap();
            let kept = s.get(id.as_str()).unwrap().copy.clone().unwrap();
            let file = clips::file(&t.0, &kept.0.id, what);
            let good = fs::read(&file).unwrap();
            for bad in damaged(what, &good) {
                fs::write(&file, &bad).unwrap();
                assert_eq!(kept.check(&t.0), Err(Broken::Damaged), "{what}, {} bytes", bad.len());
            }
            fs::write(&file, "").unwrap();
            assert_eq!(kept.check(&t.0), Err(Broken::Missing));
            fs::write(&file, good).unwrap();
            assert_eq!(kept.check(&t.0), Ok(()));
        }
    }

    /// What was good stays, with its files.
    #[test]
    fn a_damaged_copy_never_takes_the_place_of_an_item() {
        let (t, mut s) = temp("damaged-copy");
        let history = folder("damaged-copy-of");
        let ids = [("image", image()), ("long", long("x"))].map(|(name, new)| save(&mut s, name, What::Copied(new)).unwrap());
        let (before, items) = (files(&t.0), s.entries().to_vec());
        for (what, new) in [("txt", long("ש")), ("png", image())] {
            let e = clips::write_to(new, history.0.clone()).unwrap();
            let file = clips::file(&history.0, &e.id, what);
            let good = fs::read(&file).unwrap();
            for bad in damaged(what, &good).into_iter().chain([vec![]]) {
                fs::write(&file, &bad).unwrap();
                for id in &ids {
                    let replaced = s.replace(id, What::Entry(&e, &history.0)).outcome;
                    assert!(matches!(replaced, Outcome::Refused(Refusal::Rule(_))), "{what}, {} bytes", bad.len());
                }
                assert!(save(&mut s, "new", What::Entry(&e, &history.0)).is_err());
                assert!(files(&t.0) == before && s.entries() == items, "{what}, {} bytes", bad.len());
            }
            fs::write(&file, good).unwrap();
        }
        // Nor does one that was just copied.
        for png in [vec![], b"not an image".to_vec()] {
            let Copied::Image { picture, .. } = image() else { unreachable!() };
            assert!(matches!(s.replace(&ids[0], What::Copied(Copied::Image { png, picture })).outcome, Outcome::Refused(Refusal::Rule(_))));
            assert!(files(&t.0) == before && s.entries() == items);
        }
        whole_list(&s);
    }

    #[test]
    fn an_item_stays_the_same_whatever_changes() {
        let (t, mut s) = temp("same");
        let id = save(&mut s, "notes", text("a")).unwrap();
        let other = save(&mut s, "other", What::Copied(image())).unwrap();
        assert_eq!(s.rename(&id, " My  notes ").outcome.whole().unwrap(), "My notes");
        for what in [What::Copied(formatted("b")), What::Copied(image()), What::Copied(paths()), What::Copied(long("c")), What::Copied(formatted("d")), text("e")] {
            s.replace(&id, what).outcome.whole().unwrap();
            whole_list(&s);
        }
        s.move_to(&id, 9).outcome.whole().unwrap();
        assert_eq!(names(&s), ["other", "My notes"]);
        let now = s.get(id.as_str()).unwrap();
        assert_eq!(copied(now).as_deref(), Some("e"));
        assert_eq!(now.item_ref(), ItemRef { source: "texts".into(), id: format!("saved:{}", id.as_str()), title: "My notes".into() });
        assert_eq!((SavedId::of_ref(&now.item_ref().id), SavedId::of_ref("text:notes"), SavedId::of_ref(r"saved:..\x")), (Some(id), None, None));
        // What it was before took its files with it.
        s.remove(other.as_str()).outcome.whole().unwrap();
        assert_eq!(files(&t.0).len(), 1);
        let gone = [
            s.replace(&other, text("x")).outcome.whole(),
            s.set_text(&other, "x").outcome.whole(),
            s.move_to(&other, 0).outcome.whole(),
            s.rename(&other, "x").outcome.whole().map(|_| ()),
        ];
        assert!(gone.iter().all(|r| matches!(r, Err(Refusal::Missing))));
        // An id is never made again, not even for the same item.
        assert_ne!(save(&mut s, "other", text("a")).unwrap(), other);
    }

    #[test]
    fn typing_takes_the_formatting_and_never_an_image() {
        let (t, mut s) = temp("typing");
        let id = save(&mut s, "sign", What::Copied(formatted("a\r\nb"))).unwrap();
        let before = files(&t.0);
        assert!(matches!(s.set_text(&id, "a\r\nb").outcome, Outcome::Unchanged(())));
        assert!(files(&t.0) == before && before.len() == 3);
        s.set_text(&id, "c").outcome.whole().unwrap();
        assert_eq!((s.entries()[0].text.0.as_str(), &s.entries()[0].copy, files(&t.0).len()), ("c", &None, 1));
        s.replace(&id, What::Copied(image())).outcome.whole().unwrap();
        let before = files(&t.0);
        assert!(matches!(s.set_text(&id, "d").outcome, Outcome::Refused(Refusal::Rule(_))));
        assert!(files(&t.0) == before);
    }

    #[test]
    fn a_new_name_is_never_anothers() {
        let (_t, mut s) = temp("names");
        let a = save(&mut s, "Notes", text("a")).unwrap();
        let b = save(&mut s, "mail", text("b")).unwrap();
        for typed in ["NOTES", " notes ", "", " \n"] {
            assert!(matches!(save(&mut s, typed, text("c")), Err(Refusal::Rule(_))));
            assert!(matches!(s.rename(&b, typed).outcome, Outcome::Refused(Refusal::Rule(_))));
        }
        assert_eq!(s.rename(&a, "notes").outcome.whole().unwrap(), "notes"); // only its case
        for (base, name) in [("Notes", "Notes 2"), ("notes", "notes 3"), (" My \n cv", "My cv"), (" ", "Untitled")] {
            s.save(Name::Like(base.into()), text("")).outcome.whole().unwrap();
            assert_eq!(names(&s).last(), Some(&name));
        }
        assert_eq!(find(s.entries(), "NOTES").map(|t| &t.id), Some(&a));
    }

    #[test]
    fn a_taken_name_is_refused_without_saying_whose() {
        let (_t, mut s) = temp("names-quiet");
        save(&mut s, "Hush", text("a")).unwrap();
        let b = save(&mut s, "mail", text("b")).unwrap();
        for why in [save(&mut s, "hush", text("c")).unwrap_err(), s.rename(&b, "HUSH").outcome.whole().unwrap_err()] {
            assert_eq!(about(&why), "A saved item already has that name.");
        }
    }

    /// From before, there may be two. They're two items, and stay so.
    #[test]
    fn two_with_one_name_are_two() {
        let t = folder("twice");
        let twice = ["one", "two", "three"].map(|text| SavedItem { id: SavedId::new(&t.0), text: Secret(text.into()), ..item("", None) });
        fs::write(list(&t.0), to_text(twice.to_vec(), &t.0).unwrap()).unwrap();
        let mut s = open(&t.0).unwrap();
        assert_eq!(s.entries(), twice);
        let [one, two, three] = twice.map(|t| t.id);
        assert!(one != two && two != three && one != three);
        assert_eq!(find(s.entries(), "Notes").map(|t| &t.id), Some(&one));
        // Its own name isn't a new one.
        assert!(matches!(s.rename(&two, "notes").outcome, Outcome::Unchanged(_)));
        assert!(matches!(s.rename(&two, "Notes").outcome, Outcome::Refused(Refusal::Rule(_))));
        s.rename(&two, "other").outcome.whole().unwrap();
        s.remove(one.as_str()).outcome.whole().unwrap();
        assert_eq!((names(&s), find(s.entries(), "notes").map(|t| &t.id)), (vec!["other", "notes"], Some(&three)));
    }

    #[test]
    fn files_that_two_have_go_with_the_last() {
        let (t, mut s) = temp("shared");
        save(&mut s, "a", What::Copied(image())).unwrap();
        let a = s.entries()[0].clone();
        let b = SavedItem { id: SavedId::new(&t.0), name: "b".into(), ..a.clone() };
        fs::write(list(&t.0), to_text(vec![a.clone(), b.clone()], &t.0).unwrap()).unwrap();
        s.replace(&a.id, text("x")).outcome.whole().unwrap();
        whole_list(&s);
        assert_eq!(files(&t.0).len(), 4);
        s.remove(b.id.as_str()).outcome.whole().unwrap();
        assert_eq!(files(&t.0).len(), 1);
    }

    #[test]
    fn they_stay_in_the_users_order() {
        let (_t, mut s) = temp("order");
        let ids = ["a", "b", "c", "d"].map(|n| save(&mut s, n, text(n)).unwrap());
        s.move_to(&ids[3], 1).outcome.whole().unwrap();
        assert_eq!(names(&s), ["a", "d", "b", "c"]);
        s.move_to(&ids[0], 2).outcome.whole().unwrap();
        assert_eq!(names(&s), ["d", "b", "a", "c"]);
        assert!(matches!(s.move_to(&ids[0], 2), Change { outcome: Outcome::Unchanged(()), refresh: false }));
        // None of them goes to make room, nor with a Clear.
        s.clear().outcome.whole().unwrap();
        s.edit(|tx| Ok(tx.trim(Some(1)))).outcome.whole().unwrap();
        assert_eq!(s.entries().len(), 4);
    }

    // What goes wrong.

    /// Every change that writes or deletes, on `full`.
    type Edit = fn(&mut Store) -> bool;
    const EDITS: [(&str, Edit); 7] = [
        ("save", |s| s.save(Name::Typed("new".into()), What::Copied(image())).outcome.saved()),
        ("save a text", |s| s.save(Name::Like("sign".into()), What::Text("x".into())).outcome.saved()),
        ("replace", |s| s.replace(&s.entries()[1].id.clone(), What::Copied(long("y"))).outcome.saved()),
        ("type", |s| s.set_text(&s.entries()[0].id.clone(), "typed").outcome.saved()),
        ("rename", |s| s.rename(&s.entries()[0].id.clone(), "renamed").outcome.saved()),
        ("move", |s| s.move_to(&s.entries()[0].id.clone(), 2).outcome.saved()),
        ("remove", |s| s.remove(&s.entries()[1].id.as_str().to_string()).outcome.saved()),
    ];

    fn full(name: &str) -> (Temp, Store) {
        let (t, mut s) = temp(name);
        save(&mut s, "sign", What::Copied(formatted("a"))).unwrap();
        save(&mut s, "image", What::Copied(image())).unwrap();
        save(&mut s, "long", What::Copied(long("x"))).unwrap();
        (t, s)
    }

    #[test]
    fn a_failed_save_leaves_the_list_and_the_files() {
        for (name, edit) in EDITS {
            let (t, mut s) = full("failed");
            let (before, items) = (files(&t.0), s.entries().to_vec());
            for step in [Step::Created, Step::HalfWritten, Step::Synced] {
                cut::next(step, How::Error);
                assert!(!edit(&mut s), "{name}");
                assert!(files(&t.0) == before && s.entries() == items, "{name} {step:?}");
            }
            // The system's own no, to replacing it.
            let held = File::options().read(true).share_mode(1).open(list(&t.0)).unwrap();
            assert!(!edit(&mut s) && files(&t.0) == before && s.entries() == items, "{name}");
            drop(held);
            assert!(edit(&mut s), "{name}");
            whole_list(&s);
        }
    }

    /// Also between the files of an item and the list that has it.
    #[test]
    fn killed_at_any_step_every_item_has_its_files() {
        for (name, edit) in EDITS {
            for step in [Step::Created, Step::HalfWritten, Step::Synced, Step::Renamed] {
                let (t, mut s) = full("killed");
                let before = files(&t.0);
                cut::next(step, How::Kill);
                assert!(catch_unwind(AssertUnwindSafe(|| edit(&mut s))).is_err(), "{name} {step:?}");
                drop(s);
                without_temporaries(&t.0);
                let left = files(&t.0);
                if step != Step::Renamed {
                    // All of it as it was, the list too. A new item's files may
                    // be there with no item, and stay.
                    assert!(before.iter().all(|f| left.contains(f)), "{name} {step:?}");
                }
                let mut s = open(&t.0).unwrap();
                whole_list(&s);
                assert!(files(&t.0) == left, "{name} {step:?}");
                save(&mut s, "after", What::Copied(image())).unwrap();
                whole_list(&s);
                let now = files(&t.0);
                assert!(left.iter().filter(|f| f.0 != Saved::LIST).all(|f| now.contains(f)), "{name} {step:?}");
            }
        }
    }

    #[test]
    fn a_list_that_cannot_be_read_is_never_an_empty_one() {
        let (t, mut s) = full("unread");
        let (before, items) = (files(&t.0), s.entries().to_vec());
        let held = File::options().read(true).share_mode(0).open(list(&t.0)).unwrap();
        assert!(matches!(read(&t.0), Err(Refusal::List(_))) && matches!(open(&t.0), Err(Refusal::List(_))));
        for (name, edit) in EDITS {
            assert!(!edit(&mut s) && s.entries() == items, "{name}");
        }
        drop(held);
        assert!(files(&t.0) == before);
        whole_list(&s);
    }

    #[test]
    fn a_damaged_line_stays_as_it_is() {
        let (t, mut s) = full("damaged");
        let items = s.entries().to_vec();
        let good = fs::read_to_string(list(&t.0)).unwrap();
        let rows = rows(&t.0);
        let mut damaged: Vec<String> = ["", "{", "null", "\u{feff}{}", "\0\0"].map(String::from).into();
        damaged.push(rows[0].to_string()); // the first one, twice
        let mut with = |path: &[&str], v: Option<Value>| {
            let mut row = rows[1].clone();
            let (last, inner) = path.split_last().unwrap();
            let at = inner.iter().fold(&mut row, |r, k| &mut r[*k]);
            match v {
                Some(v) => at[*last] = v,
                None => drop(at.as_object_mut().unwrap().remove(*last)),
            }
            damaged.push(row.to_string());
        };
        for key in ["id", "name", "private", "text", "copy"] {
            with(&[key], None);
            with(&[key], Some(json!(3)));
        }
        for bad in [json!(""), json!(r"..\x"), Value::Null] {
            with(&["id"], Some(bad.clone()));
            with(&["copy", "id"], Some(bad));
        }
        with(&["name"], Some(json!(" ")));
        with(&["copy"], Some(json!([])));
        for key in rows[1]["copy"].as_object().unwrap().keys() {
            with(&["copy", key], None);
        }
        // An image has no such, so the next save would lose them.
        with(&["copy", "text"], Some(json!("a text")));
        with(&["copy", "files"], Some(json!(["C:\\a"])));
        for bad in damaged {
            let text = format!("{}\n{bad}\n{}\n", rows[0], rows[2]);
            fs::write(list(&t.0), &text).unwrap();
            let before = files(&t.0);
            assert!(matches!(open(&t.0), Err(Refusal::Damaged(2))) && matches!(read(&t.0), Err(Refusal::Damaged(2))), "{bad}");
            for (name, edit) in EDITS {
                assert!(!edit(&mut s) && s.entries() == items, "{name} {bad}");
            }
            assert!(files(&t.0) == before && fs::read_to_string(list(&t.0)).unwrap() == text, "{bad}");
        }
        fs::write(list(&t.0), &good).unwrap();
        s.reload().unwrap();
        whole_list(&s);
    }

    /// Before the move, the items are elsewhere; after it, somebody took it.
    #[test]
    fn a_missing_list_is_not_begun() {
        let t = folder("missing");
        clips::write_to(image(), t.0.clone()).unwrap();
        let before = files(&t.0);
        let why = open(&t.0).err().unwrap();
        assert!(matches!(why, Refusal::Lost) && about(&why).contains("items.jsonl") && !about(&why).contains("restart"));
        assert_eq!(read(&t.0).unwrap(), None);
        assert!(files(&t.0) == before);

        let (t, mut s) = full("missing-later");
        fs::remove_file(list(&t.0)).unwrap();
        let before = files(&t.0);
        for (name, edit) in EDITS {
            assert!(!edit(&mut s), "{name}");
        }
        assert!(files(&t.0) == before && s.entries().len() == 3);
    }

    #[test]
    fn what_a_newer_build_wrote_stays() {
        let (t, mut s) = full("newer");
        let mut newer = rows(&t.0);
        newer[1]["folder"] = json!({"a": 1});
        newer[1]["copy"]["origin"] = json!("screen");
        fs::write(list(&t.0), newer.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
        let id = s.entries()[1].id.clone();
        s.rename(&id, "other").outcome.whole().unwrap();
        newer[1]["name"] = json!("other");
        assert_eq!(rows(&t.0), newer);
        // A default that's written out is no such field, and may go.
        newer[1]["copy"]["hash_v"] = json!(1);
        fs::write(list(&t.0), newer.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
        s.reload().unwrap();
        whole_list(&s);
        s.rename(&id, "image").outcome.whole().unwrap();
        newer[1]["name"] = json!("image");
        newer[1]["copy"].as_object_mut().unwrap().remove("hash_v");
        assert_eq!(rows(&t.0), newer);
        // That was about the image, which is gone.
        s.replace(&id, What::Copied(paths())).outcome.whole().unwrap();
        let now = &rows(&t.0)[1];
        assert!(now["copy"].get("origin").is_none() && now["folder"] == newer[1]["folder"]);
    }

    #[test]
    fn two_windows_lose_nothing() {
        let (t, mut a) = full("two");
        let mut b = open(&t.0).unwrap();
        let new = save(&mut a, "from a", What::Copied(image())).unwrap();
        save(&mut b, "from b", What::Copied(formatted("b"))).unwrap();
        assert!(matches!(save(&mut b, "FROM A", text("x")), Err(Refusal::Rule(_))));
        a.rename(&new, "a").outcome.whole().unwrap();
        assert_eq!(names(&a), ["sign", "image", "long", "a", "from b"]);
        b.remove(new.as_str()).outcome.whole().unwrap();
        assert!(matches!(a.replace(&new, What::Copied(image())).outcome, Outcome::Refused(Refusal::Missing)));
        assert_eq!(a.entries(), b.entries());
        whole_list(&a);
        assert_eq!(files(&t.0).len(), 1 + 2 + 3 + 1 + 2);
    }
}
