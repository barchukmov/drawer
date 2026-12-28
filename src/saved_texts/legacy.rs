//! The saved items as builds before `store` kept them, for the move: lines of
//! drawer.ini, and files in `clipboard\saved`. It only reads, and waits for
//! nobody: whoever moves them keeps other writers away.
//!
//! The settings' own reading takes the best of what it finds, and the next save
//! drops the rest. Here the rest would be lost for good, so whatever isn't just
//! as those builds wrote it, or as a user could have by the comment in the file,
//! is an error with its line. What it does return is what they showed.
//!
//! ```text
//! saved_text=<name><TAB><text>
//! saved_item={"name":"...","text":"...","copy":null or an entry}
//! ```
//!
//! Nothing here quotes an item, also not in an error.

use super::store::{Broken, Kept, SavedId, SavedItem};
use crate::base::storage::{self, StorageError};
use crate::settings::Secret;
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

/// `<name><TAB><text>`, one line each.
const KEY: &str = "saved_text";
/// Those that don't fit such a line: JSON with `name`, `text`, and `copy`, the
/// entry.
const ITEM_KEY: &str = "saved_item";

/// An item without an id. Its name may be another's too: what points at the
/// name means the first of them.
#[derive(Clone, PartialEq)]
pub struct Legacy {
    /// Of drawer.ini, from 1.
    pub line: usize,
    pub name: String,
    pub text: Secret,
    pub copy: Option<Kept>,
}

impl fmt::Debug for Legacy {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Legacy(line {}, text: {:?}, copy: {:?})", self.line, self.text, self.copy)
    }
}

impl Legacy {
    /// The same item in the new list. Its files stay where they are, by the
    /// names they have. Those builds had only private ones.
    pub fn with_id(self, id: SavedId) -> SavedItem {
        SavedItem { id, name: self.name, private: true, text: self.text, copy: self.copy }
    }
}

/// Why none of it can be moved.
pub enum LegacyError {
    /// The file is there, but couldn't be read.
    Unread(StorageError),
    /// It's no settings file: empty, say, or full of zeros after a crash.
    NoSettings,
    /// These can't be told for sure, in their order.
    Damaged(Vec<Problem>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Problem {
    /// Of drawer.ini, from 1.
    pub line: usize,
    pub what: Damage,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Damage {
    /// It begins as a saved item does, but isn't one.
    Key,
    NoName,
    /// Not JSON, or not of a saved item: a field is missing, wrong, there twice
    /// or not known.
    Fields,
    /// Its image or long text isn't there.
    FileMissing,
    FileUnreadable,
    /// It was cut off, or isn't what it was.
    FileDamaged,
    /// It has the files of an earlier one, and says something else about them.
    FilesOfAnother,
}

impl LegacyError {
    /// For the user, who can look at these lines.
    pub fn about(&self) -> String {
        match self {
            LegacyError::Unread(e) => e.about("the saved items in drawer.ini"),
            LegacyError::NoSettings => "drawer.ini has no settings in it, so it may be damaged.".into(),
            LegacyError::Damaged(all) => {
                let about = |p: &Problem| {
                    let what = match p.what {
                        Damage::Key => "looks like a saved item, but can't be read",
                        Damage::NoName => "has a saved item without a name",
                        Damage::Fields => "has a damaged saved item",
                        Damage::FileMissing => "has a saved item whose file in clipboard\\saved is gone",
                        Damage::FileUnreadable => "has a saved item whose file in clipboard\\saved can't be read",
                        Damage::FileDamaged => "has a saved item whose file in clipboard\\saved is damaged",
                        Damage::FilesOfAnother => "has a saved item with the files of another one",
                    };
                    format!("line {} {what}", p.line)
                };
                format!("Could not read all saved items. In drawer.ini, {}.", all.iter().map(about).collect::<Vec<_>>().join("; "))
            }
        }
    }
}

/// Only what kind it is, so that it may go to the log.
impl fmt::Debug for LegacyError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            LegacyError::Unread(_) => f.write_str("not read"),
            LegacyError::NoSettings => f.write_str("no settings"),
            LegacyError::Damaged(all) => f.debug_list().entries(all).finish(),
        }
    }
}

/// Those that can be read, in their order, for who only shows them while the
/// others are in the way of the move. Nobody looks at their files.
pub fn readable(text: &str, dir: &Path) -> Vec<Legacy> {
    lines(text).filter_map(|(i, l)| item(l, i + 1, dir).ok().flatten()).collect()
}

/// All of them, in their order; None if there's no such file. `ini` is
/// drawer.ini, or a copy of it, and `dir` has the items' files.
pub fn read(ini: &Path, dir: &Path) -> Result<Option<Vec<Legacy>>, LegacyError> {
    storage::read(ini).map_err(LegacyError::Unread)?.map(|text| decode(&text, dir)).transpose()
}

/// But comments.
fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    // An editor may have put a byte order mark first.
    text.trim_start_matches('\u{feff}').lines().enumerate().filter(|(_, l)| !l.trim_start().starts_with(';'))
}

/// From drawer.ini's text.
pub fn decode(text: &str, dir: &Path) -> Result<Vec<Legacy>, LegacyError> {
    if text.contains('\0') || !lines(text).any(|(_, l)| l.contains('=')) {
        return Err(LegacyError::NoSettings);
    }
    let (mut items, mut problems) = (Vec::<Legacy>::new(), Vec::new());
    let mut files = HashMap::new();
    for (i, l) in lines(text) {
        let line = i + 1;
        let read = item(l, line, dir).and_then(|item| {
            if let Some(copy) = item.as_ref().and_then(|t| t.copy.as_ref()) {
                // Two may well have the same: a line that was copied by hand.
                if files.entry(copy.0.id.clone()).or_insert_with(|| copy.clone()) != copy {
                    return Err(Damage::FilesOfAnother);
                }
                copy.check(dir).map_err(|why| match why {
                    Broken::Missing => Damage::FileMissing,
                    Broken::Unreadable => Damage::FileUnreadable,
                    Broken::Damaged => Damage::FileDamaged,
                })?;
            }
            Ok(item)
        });
        match read {
            Ok(item) => items.extend(item),
            Err(what) => problems.push(Problem { line, what }),
        }
    }
    if problems.is_empty() { Ok(items) } else { Err(LegacyError::Damaged(problems)) }
}

/// None: it's another setting's line, or has nothing in it.
fn item(l: &str, line: usize, dir: &Path) -> Result<Option<Legacy>, Damage> {
    let Some((key, value)) = l.split_once('=') else {
        return if like_one(l.trim_start()) { Err(Damage::Key) } else { Ok(None) };
    };
    // The settings trim it first: a tab before the name doesn't end it.
    let value = value.trim();
    let (name, text, copy) = match key.trim() {
        KEY | ITEM_KEY if value.is_empty() => return Ok(None),
        KEY => {
            let (name, text) = value.split_once('\t').unwrap_or((value, ""));
            (name.trim().to_string(), text.trim().to_string(), None)
        }
        ITEM_KEY => json(value, dir).ok_or(Damage::Fields)?,
        _ if like_one(l.trim_start()) => return Err(Damage::Key),
        _ => return Ok(None),
    };
    if name.trim().is_empty() {
        return Err(Damage::NoName);
    }
    Ok(Some(Legacy { line, name, text: Secret(text), copy }))
}

/// Whether a line that has neither key was meant to: `Saved_Text=`, or one
/// that lost its `=`.
fn like_one(l: &str) -> bool {
    [KEY, ITEM_KEY].iter().any(|key| {
        let rest = l.get(..key.len()).filter(|k| k.eq_ignore_ascii_case(key)).map(|_| &l[key.len()..]);
        rest.is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    })
}

fn json(value: &str, dir: &Path) -> Option<(String, String, Option<Kept>)> {
    serde_json::from_str::<Unambiguous>(value).ok()?;
    let v: Value = serde_json::from_str(value).ok()?;
    if v.as_object()?.keys().any(|k| !["name", "text", "copy"].contains(&k.as_str())) {
        return None;
    }
    // Drawer always wrote all three. Who wrote it by hand may have left out the
    // last two, and then there was no text, or no copy.
    let s = |k: &str| v.get(k).map_or(Some(""), Value::as_str).map(String::from);
    let copy = match v.get("copy") {
        None | Some(Value::Null) => None,
        Some(row) => Some(Kept::from_json(row, dir).filter(Kept::is_known)?),
    };
    Some((s("name")?, s("text")?, copy))
}

/// Any JSON in which no object has a field twice. Of those, `Value` would take
/// the last without a word.
struct Unambiguous;

impl<'de> Deserialize<'de> for Unambiguous {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Any;
        impl<'de> Visitor<'de> for Any {
            type Value = Unambiguous;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, _: bool) -> Result<Unambiguous, E> {
                Ok(Unambiguous)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Unambiguous, E> {
                Ok(Unambiguous)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Unambiguous, E> {
                Ok(Unambiguous)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Unambiguous, E> {
                Ok(Unambiguous)
            }
            fn visit_str<E>(self, _: &str) -> Result<Unambiguous, E> {
                Ok(Unambiguous)
            }
            fn visit_unit<E>(self) -> Result<Unambiguous, E> {
                Ok(Unambiguous)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unambiguous, A::Error> {
                while seq.next_element::<Unambiguous>()?.is_some() {}
                Ok(Unambiguous)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unambiguous, A::Error> {
                let mut keys = HashSet::new();
                while let Some((key, Unambiguous)) = map.next_entry::<String, _>()? {
                    if !keys.insert(key) {
                        return Err(A::Error::custom("twice"));
                    }
                }
                Ok(Unambiguous)
            }
        }
        d.deserialize_any(Any)
    }
}

/// What wrote those lines, for tests.
#[cfg(test)]
pub(super) mod old {
    use super::*;
    use serde_json::json;

    #[derive(Clone, Debug, PartialEq)]
    pub struct SavedText {
        pub name: String,
        pub text: Secret,
        pub copy: Option<Kept>,
    }

    impl SavedText {
        pub fn plain(name: &str, text: &str) -> SavedText {
            SavedText { name: name.into(), text: Secret(text.into()), copy: None }
        }
    }

    pub fn line(t: &SavedText) -> String {
        let name = t.name.replace(['\n', '\r', '\t'], " ");
        let text = &t.text.0;
        if t.copy.is_none() && !text.contains(['\n', '\r']) && text.trim() == text {
            return format!("{KEY}={name}\t{text}");
        }
        let copy = t.copy.as_ref().map_or(Value::Null, Kept::to_json);
        format!("{ITEM_KEY}={}", json!({ "name": name, "text": text, "copy": copy }))
    }
}

#[cfg(test)]
mod tests {
    use super::old::{line, SavedText};
    use super::super::store::tests::{damaged, files, folder, formatted, image, long, paths, Temp};
    use super::super::store::{self, Store};
    use super::*;
    use crate::clipboard::store::{self as clips, Copied};
    use std::fs::{self, File};
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::path::PathBuf;

    const HEAD: &str = "; drawer settings\r\nclip_keep=500\r\n";

    /// drawer.ini and the items' folder, beside each other.
    fn place(name: &str) -> (Temp, PathBuf, PathBuf) {
        let t = folder(name);
        let (ini, dir) = (t.0.join("drawer.ini"), t.0.join("saved"));
        fs::create_dir(&dir).unwrap();
        (t, ini, dir)
    }

    /// An item as today's build makes one.
    fn kept(name: &str, new: clips::Copied, dir: &Path) -> SavedText {
        let (text, copy) = store::made(clips::write_to(new, dir.into()).unwrap());
        SavedText { name: name.into(), text, copy }
    }

    fn all_kinds(dir: &Path) -> Vec<SavedText> {
        let t = SavedText::plain;
        vec![
            t("notes", "https://example.com/?key=a=b#+$7;x"),
            t("empty", ""),
            t("שלום = ; \"quoted\"", "a\tb"),
            t("text:notes", "saved_text=x"),
            t("two lines", "one\nshortcut=x\r\n\n\t\"quoted\" \\n"),
            t("NOTES", "  led in"),
            t("notes", "the second"),
            t(";", ";"),
            kept("sign", formatted("Best,\r\nBar"), dir),
            kept("long", long("ש"), dir),
            kept("image", image(), dir),
            kept("files", paths(), dir),
        ]
    }

    fn ini(items: &[SavedText]) -> String {
        format!("{HEAD}\n{}\n; the end\nshortcut=3,78\ttexts\ttext:notes\tnotes\n", items.iter().map(|t| line(t) + "\n").collect::<String>())
    }

    fn same(legacy: &[Legacy], items: &[SavedText]) {
        let got: Vec<_> = legacy.iter().map(|t| SavedText { name: t.name.clone(), text: t.text.clone(), copy: t.copy.clone() }).collect();
        assert!(got == items, "{got:?}");
    }

    fn damage(ini: &str, dir: &Path) -> Vec<Problem> {
        match decode(ini, dir) {
            Err(LegacyError::Damaged(all)) => all,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn every_kind_is_read_whole_and_nothing_is_written() {
        let (t, path, dir) = place("legacy-kinds");
        let items = all_kinds(&dir);
        fs::write(&path, ini(&items)).unwrap();
        fs::write(dir.join("mine.txt"), "no one's").unwrap();
        let before = (fs::read(&path).unwrap(), files(&dir));
        let legacy = read(&path, &dir).unwrap().unwrap();
        same(&legacy, &items);
        assert_eq!(legacy.iter().map(|t| t.line).collect::<Vec<_>>(), (4..16).collect::<Vec<_>>());
        assert!((fs::read(&path).unwrap(), files(&dir)) == before);
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 2); // no lock either

        // From there to the new list: the same content, by the same files.
        let content: Vec<_> = items.iter().map(|t| store::content(&t.text, t.copy.as_ref())).collect();
        let new: Vec<_> = legacy.into_iter().map(|t| t.with_id(SavedId::new(&dir))).collect();
        fs::write(dir.join("items.jsonl"), store::to_text(new.clone(), &dir).unwrap()).unwrap();
        let mut s = Store::open(dir.clone(), store::Saved).unwrap();
        assert!(s.entries() == new && s.entries().iter().all(|t| t.private));
        assert!(s.entries().iter().map(|t| t.content()).eq(content));
        assert!(s.entries().iter().map(|t| &t.name).eq(items.iter().map(|t| &t.name)));
        // Every one has an id of its own, those with one name too.
        assert_eq!(s.entries().iter().map(|t| &t.id).collect::<HashSet<_>>().len(), items.len());
        assert_eq!(store::find(s.entries(), "notes").map(|t| &t.id), Some(&new[0].id));
        // What isn't theirs stays, also when they go.
        for t in &new {
            s.remove(t.id.as_str()).outcome.whole().unwrap();
        }
        assert_eq!(files(&dir), [("items.jsonl".to_string(), vec![]), ("mine.txt".to_string(), b"no one's".to_vec())]);
    }

    /// The rows are those from before entries held a `Content`.
    #[test]
    fn older_rows_are_read_as_ever() {
        let t = folder("legacy-rows");
        for row in clips::tests::ROWS {
            let v: Value = serde_json::from_str(row).unwrap();
            let Copied::Image { png, .. } = image() else { unreachable!() };
            for (what, bytes) in [("png", &png[..]), ("txt", v["text"].as_str().unwrap().as_bytes())] {
                fs::write(clips::file(&t.0, v["id"].as_str().unwrap(), what), bytes).unwrap();
            }
            let line = format!(r#"saved_item={{"name":" n ש","text":"one\n\"3\"","copy":{row}}}"#);
            let [item] = &decode(&line, &t.0).unwrap()[..] else { panic!() };
            assert_eq!((item.name.as_str(), item.text.0.as_str()), (" n ש", "one\n\"3\""));
            assert_eq!(item.copy.as_ref().unwrap().to_json().to_string(), row);
        }
    }

    /// What's written by hand, or touched by an editor, is what it was.
    #[test]
    fn lines_by_hand_are_read_as_the_settings_did() {
        let t = folder("legacy-hand");
        for (l, name, text) in [
            ("saved_text= my notes \t a text \t", "my notes", "a text"), ("saved_text=name only", "name only", ""), ("saved_text=n\t", "n", ""),
            ("saved_text=n\t=\t=", "n", "=\t="), ("  saved_text  =n\tx", "n", "x"), ("saved_text=n\tx\u{a0}", "n", "x"),
        ] {
            same(&decode(&format!("\u{feff}{l}\r\n"), &t.0).unwrap(), &[SavedText::plain(name, text)]);
        }
        for (v, name, text) in [(r#"{ "copy" : null, "text":"a\u0000b", "name":"a\nb" }"#, "a\nb", "a\0b"), (r#"{"name":"n","text":"a\nb"}"#, "n", "a\nb"), (r#"{"name":"n"}"#, "n", "")] {
            same(&decode(&format!("saved_item = {v} "), &t.0).unwrap(), &[SavedText::plain(name, text)]);
        }
        // Not ours, or with nothing in them.
        for l in ["; saved_text=a\tb", "saved_text=", "saved_item= \t", "saved_texts=1", "saved_items_x", "x=saved_text=a\tb"] {
            assert_eq!(decode(&format!("{HEAD}{l}\n"), &t.0).unwrap(), [], "{l}");
        }
    }

    /// The value is trimmed, and then its parts, as the settings did.
    #[test]
    fn space_around_a_line_is_where_the_settings_had_it() {
        let (_t, _, dir) = place("legacy-space");
        for (l, name, text) in [
            ("saved_text=\tNotes\tbody", "Notes", "body"),
            ("saved_text=\t\t Notes\tbody", "Notes", "body"),
            ("saved_text= \ta\tb", "a", "b"),
            ("saved_text=\ta text", "a text", ""),
            ("saved_text=Notes\tbody\t", "Notes", "body"),
            ("saved_text=Notes\t\tbody \t ", "Notes", "body"),
            ("saved_text=Notes \t \t", "Notes", ""),
            ("saved_text=\u{a0}Notes\u{a0}\t\u{2003}a\tb\u{2003}", "Notes", "a\tb"),
            ("\t saved_text \t=\tNotes\tbody", "Notes", "body"),
            ("saved_item=\t{\"name\":\" Notes\\t\",\"text\":\"\\tbody \",\"copy\":null}\t", " Notes\t", "\tbody "),
        ] {
            same(&decode(l, &dir).unwrap(), &[SavedText::plain(name, text)]);
        }
        for l in ["saved_text=\t", "saved_text= \t \t ", "saved_item=\t"] {
            assert!(decode(l, &dir).unwrap().is_empty(), "{l:?}");
        }
    }

    /// What's left out at its default may as well be there.
    #[test]
    fn a_default_that_is_written_out_is_read() {
        let t = folder("legacy-default");
        let row = clips::tests::ROWS[0];
        let with = |v: &str| row.replacen('{', &format!(r#"{{"hash_v":{v},"#), 1);
        let item = |copy: &str| format!(r#"saved_item={{"name":"n","text":"x","copy":{copy}}}"#);
        let [plain, explicit] = &decode(&format!("{}\n{}\n", item(row), item(&with("1"))), &t.0).unwrap()[..] else { panic!() };
        assert!(plain.copy == explicit.copy && explicit.copy.as_ref().unwrap().to_json().to_string() == row);
        // Another one is kept, and a wrong one is none.
        let [other] = &decode(&item(&with("2")), &t.0).unwrap()[..] else { panic!() };
        assert_eq!(other.copy.as_ref().unwrap().to_json()["hash_v"], 2);
        for bad in ["null", "\"1\"", "1.0", "-1", "[]"] {
            assert_eq!(damage(&item(&with(bad)), &t.0), [Problem { line: 1, what: Damage::Fields }], "{bad}");
        }
    }

    #[test]
    fn missing_is_not_unreadable() {
        let (_t, path, dir) = place("legacy-missing");
        assert!(read(&path, &dir).unwrap().is_none());
        fs::write(&path, HEAD).unwrap();
        assert_eq!(read(&path, &dir).unwrap(), Some(vec![]));
        let held = File::options().read(true).share_mode(0).open(&path).unwrap();
        assert!(matches!(read(&path, &dir), Err(LegacyError::Unread(_))));
        drop(held);
        for bad in [&b"saved_text=a\tb\xff\n"[..], b""] {
            fs::write(&path, bad).unwrap();
            assert!(read(&path, &dir).is_err());
            assert_eq!(fs::read(&path).unwrap(), bad);
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(matches!(read(&path, &dir), Err(LegacyError::Unread(_))));
        // Nor is a file with nothing of the settings one without items.
        for bad in ["", "\u{feff}", "\n\n", "; saved_text=a\tb\n", "saved_text", "\0\0\0\0", "clip_keep=5\n\0\0\0"] {
            assert!(matches!(decode(bad, &dir), Err(LegacyError::NoSettings)), "{bad:?}");
        }
    }

    #[test]
    fn what_cannot_be_told_is_an_error() {
        let t = folder("legacy-damage");
        let row: Value = serde_json::from_str(clips::tests::ROWS[0]).unwrap();
        let item = |copy: &str| format!(r#"saved_item={{"name":"n","text":"x","copy":{copy}}}"#);
        let mut damaged = vec![
            (Damage::NoName, r#"saved_item={"name":" ","text":"x","copy":null}"#.to_string()),
            (Damage::NoName, r#"saved_item={"text":"x","copy":null}"#.into()),
            (Damage::Key, "Saved_Text=a\tb".into()),
            (Damage::Key, "saved_text".into()),
            (Damage::Key, "saved_text a\tb".into()),
            (Damage::Key, r#"saved_item{"name":"a=b","text":"x","copy":null}"#.into()),
        ];
        let fields = [
            "{", "null", "[]", "3", r#"["n","x",null]"#, r#"{"name":"n","text":"cut off"#, r#"{"name":"n","text":"x","copy":null} x"#,
            r#"{"name":3,"text":"x","copy":null}"#, r#"{"name":"n","text":null,"copy":null}"#, r#"{"name":"n","text":["x"],"copy":null}"#,
            r#"{"name":"n","text":"x","copy":null,"more":1}"#, r#"{"name":"n","text":"x","text":"y","copy":null}"#, r#"{"name":"n","te\u0078t":"x","text":"y"}"#,
        ];
        damaged.extend(fields.map(|v| (Damage::Fields, format!("saved_item={v}"))));
        damaged.extend(["{}", "[]", "\"\"", "false"].map(|copy| (Damage::Fields, item(copy))));
        for key in row.as_object().unwrap().keys() {
            let (mut missing, mut wrong) = (row.clone(), row.clone());
            missing.as_object_mut().unwrap().remove(key);
            wrong[key] = if row[key].is_string() { 1.into() } else { "x".into() };
            damaged.extend([missing, wrong].map(|v| (Damage::Fields, item(&v.to_string()))));
        }
        let mut other = row.clone();
        other["origin"] = "screen".into();
        damaged.push((Damage::Fields, item(&other.to_string())));
        damaged.push((Damage::Fields, item(&row.to_string().replacen('{', r#"{"pinned":true,"#, 1)))); // twice
        // A text has no such, so they'd be lost.
        let mut other = row.clone();
        other["files"] = vec!["C:\\"].into();
        damaged.push((Damage::Fields, item(&other.to_string())));
        for (what, l) in &damaged {
            let all = damage(&format!("{HEAD}saved_text=a\tb\n{l}\nsaved_text=c\td\n"), &t.0);
            assert_eq!(all, [Problem { line: 4, what: *what }], "{l}");
        }
        // All of them, at once.
        let text: String = damaged.iter().map(|(_, l)| format!("{l}\n")).collect();
        assert_eq!(damage(&text, &t.0).len(), damaged.len());
        assert_eq!(files(&t.0), []);
    }

    /// One that keeps the others from moving doesn't hide them.
    #[test]
    fn the_others_can_be_shown() {
        let (_t, _, dir) = place("legacy-readable");
        let items = all_kinds(&dir);
        let text = ini(&items).replacen("saved_text=empty", "saved_text=\t\nSaved_Text=x\ty\nsaved_item={\nsaved_text=empty", 1);
        assert!(decode(&text, &dir).is_err());
        same(&readable(&text, &dir), &items);
        // Nor does a file that's gone.
        for (name, _) in files(&dir) {
            fs::remove_file(dir.join(name)).unwrap();
        }
        assert!(decode(&ini(&items), &dir).is_err());
        same(&readable(&ini(&items), &dir), &items);
        assert!(readable("", &dir).is_empty() && readable("\0\0", &dir).is_empty());
    }

    #[test]
    fn an_item_without_its_files_is_an_error() {
        let (_t, _, dir) = place("legacy-files");
        let items = all_kinds(&dir);
        let text = ini(&items);
        let id = |name: &str| items.iter().find(|t| t.name == name).unwrap().copy.as_ref().unwrap().0.id.clone();
        let line = |name: &str| text.lines().position(|l| l.contains(&format!("\"name\":\"{name}\""))).unwrap() + 1;
        for (name, what) in [("image", "png"), ("long", "txt")] {
            let file = clips::file(&dir, &id(name), what);
            let bytes = fs::read(&file).unwrap();
            fs::write(&file, "").unwrap();
            assert_eq!(damage(&text, &dir), [Problem { line: line(name), what: Damage::FileMissing }]);
            fs::remove_file(&file).unwrap();
            assert_eq!(damage(&text, &dir), [Problem { line: line(name), what: Damage::FileMissing }]);
            for bad in damaged(what, &bytes) {
                fs::write(&file, &bad).unwrap();
                assert_eq!(damage(&text, &dir), [Problem { line: line(name), what: Damage::FileDamaged }], "{what}, {} bytes", bad.len());
            }
            fs::write(&file, bytes).unwrap();
        }
        // Formatting needn't be there, but if it is it's the user's.
        for (name, what) in [("sign", "html"), ("image", "icon.png"), ("image", "png")] {
            let held = File::options().read(true).share_mode(0).open(clips::file(&dir, &id(name), what)).unwrap();
            assert_eq!(damage(&text, &dir), [Problem { line: line(name), what: Damage::FileUnreadable }]);
            drop(held);
        }
        for (name, what) in [("sign", "html"), ("image", "icon.png"), ("image", "view.png")] {
            fs::remove_file(clips::file(&dir, &id(name), what)).unwrap();
        }
        same(&decode(&text, &dir).unwrap(), &items);
    }

    #[test]
    fn a_line_copied_by_hand_is_an_item_of_its_own() {
        let (_t, _, dir) = place("legacy-twice");
        let a = kept("a", image(), &dir);
        let b = SavedText { name: "b".into(), ..a.clone() };
        let text = ini(&[a.clone(), b.clone()]);
        same(&decode(&text, &dir).unwrap(), &[a, b]);
        // But the same files can't be two images.
        let last = text.rfind("\"w\":40").unwrap();
        let text = format!("{}\"w\":41{}", &text[..last], &text[last + 6..]);
        assert_eq!(damage(&text, &dir), [Problem { line: 5, what: Damage::FilesOfAnother }]);
    }

    #[test]
    fn an_error_quotes_nothing() {
        let t = folder("legacy-quiet");
        let why = decode("clip_keep=5\nsaved_item={\"text\":\"hush\"}\nsaved_item={\"name\":\"hush\",\"text\":hush}\nsaved_item hush\n", &t.0).unwrap_err();
        let said = why.about();
        assert!(!format!("{why:?}{said}").contains("hush") && said.contains("line 2") && said.contains("line 4"), "{said}");
        let ini = t.0.join("hush");
        fs::create_dir(&ini).unwrap();
        let why = read(&ini, &t.0).unwrap_err();
        assert!(!format!("{why:?}{}", why.about()).contains("hush"));
        assert!(!format!("{:?}", decode("saved_text=hush\thush\n", &t.0).unwrap()).contains("hush"));
    }
}
