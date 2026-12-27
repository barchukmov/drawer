//! What the user copies often, each under a name: search for the name, press
//! Enter, and it's on the clipboard. Kept in drawer.ini, edited in
//! Settings → Clipboard. Like anything the search finds, one can have a
//! shortcut, a pin or a nickname; those know it by its name (`item_id`).
//!
//! Plain text is all in the ini. Anything else is a clipboard entry of its
//! own (`Kept`), as in the history but never trimmed: its files are in
//! `clipboard\saved`, written once by whoever saves it.

use crate::clipboard::store::{self, Copied, Entry};
use crate::collections::Record as _;
use crate::core::content::{Body, Content, Origin};
use crate::settings::{Secret, Settings};
use crate::spotlight::bias::{Bias, Saved};
use serde_json::{json, Value};
use std::path::PathBuf;

/// The search window's source of these.
pub const SOURCE: &str = "texts";
/// Item ids are `text:<name>`.
const PREFIX: &str = "text:";
/// The drawer.ini key: `saved_text=<name>\t<text>`, one line each.
pub const KEY: &str = "saved_text";
/// The key of those that don't fit such a line: JSON with `name`, `text`, and
/// `copy`, the entry.
pub const ITEM_KEY: &str = "saved_item";

#[derive(Clone, Debug, PartialEq, Default)]
pub struct SavedText {
    pub name: String,
    /// May hold a key or a password: `Secret` keeps it out of the log. Empty
    /// if `copy` isn't a text, or is a long one.
    pub text: Secret,
    /// All there is to it but a plain text. Of a short text, its formatting.
    pub copy: Option<Kept>,
}

/// An entry with files in `dir()`.
#[derive(Clone, PartialEq)]
pub struct Kept(pub Entry);

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{:?} {}", self.0.content.body, self.0.id)
    }
}

impl SavedText {
    pub fn plain(name: &str, text: &str) -> SavedText {
        SavedText { name: name.into(), text: Secret(text.into()), copy: None }
    }

    /// Whether there's something to copy.
    pub fn is_set(&self) -> bool {
        self.text.is_set() || self.copy.is_some()
    }

    /// What isn't a text to edit: an image, files, or a long text.
    pub fn whole(&self) -> Option<&Entry> {
        self.copy.as_ref().map(|k| &k.0).filter(|e| !matches!(&e.content.body, Body::Text(t) if t.full.is_none()))
    }

    /// What it copies.
    pub fn content(&self) -> Content {
        // The line ends Windows programs expect.
        let text = || self.text.0.replace('\n', "\r\n");
        let Some(Kept(e)) = &self.copy else { return Content::plain(text(), Origin::Unknown) };
        let mut content = e.content.clone();
        // Of a formatted text, the text is kept here.
        if let Body::Text(t) = &mut content.body {
            if t.full.is_none() {
                t.start = text();
            }
        }
        content
    }
}

pub fn dir() -> PathBuf {
    store::dir().join("saved")
}

/// For a new one: its text and the rest. `e` was just written to `dir()`.
fn made(mut e: Entry) -> (Secret, Option<Kept>) {
    let Body::Text(t) = &mut e.content.body else { return (Secret::default(), Some(Kept(e))) };
    if t.full.is_some() {
        // The start, to tell it by.
        t.start = t.start.trim_start().chars().take(200).collect();
        return (Secret::default(), Some(Kept(e)));
    }
    let text = Secret(std::mem::take(&mut t.start).replace("\r\n", "\n"));
    let formatted = t.is_formatted();
    (text, formatted.then_some(Kept(e)))
}

/// Keeps an entry of the history. Copies files, so not for the UI thread.
pub fn keep(e: &Entry) -> Result<(Secret, Option<Kept>), String> {
    store::copy_to(e, &store::dir(), dir()).map(made)
}

/// Keeps something just copied, or dropped.
pub fn keep_new(copied: Copied) -> Result<(Secret, Option<Kept>), String> {
    store::write_to(copied, dir()).map(made)
}

/// Deletes the files of one that's no longer in the settings.
pub fn discard(copy: Option<Kept>) {
    if let Some(Kept(e)) = copy {
        std::thread::spawn(move || store::delete_from(&e, &dir()));
    }
}

/// The saved one a search item is.
fn of_item(id: &str) -> Option<SavedText> {
    find(&crate::settings::load().saved_texts, name_of(id)?).cloned()
}

/// The link a search item is, if it's a saved link.
pub fn link(id: &str) -> Option<String> {
    of_item(id)?.content().link().map(String::from)
}

/// The files a search item stands for, if it's a saved image or files.
pub fn files(id: &str) -> Vec<PathBuf> {
    of_item(id).map_or(Vec::new(), |t| t.content().files())
}

pub fn item_id(name: &str) -> String {
    format!("{PREFIX}{name}")
}

pub fn name_of(id: &str) -> Option<&str> {
    id.strip_prefix(PREFIX)
}

pub fn find<'a>(list: &'a [SavedText], name: &str) -> Option<&'a SavedText> {
    list.iter().find(|t| same(&t.name, name))
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// A `saved_text=` value.
pub fn parse(v: &str) -> Option<SavedText> {
    let (name, text) = v.split_once('\t').unwrap_or((v, ""));
    let name = name.trim();
    (!name.is_empty()).then(|| SavedText::plain(name, text.trim()))
}

/// A `saved_item=` value.
pub fn parse_item(v: &str) -> Option<SavedText> {
    let v: Value = serde_json::from_str(v).ok()?;
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let copy = Entry::from_json(&v["copy"], &dir()).map(Kept);
    Some(SavedText { name: s("name"), text: Secret(s("text")), copy }).filter(|t| !t.name.trim().is_empty())
}

/// Its line of drawer.ini.
pub fn line(t: &SavedText) -> String {
    let name = t.name.replace(['\n', '\r', '\t'], " ");
    let text = &t.text.0;
    if t.copy.is_none() && !text.contains(['\n', '\r']) && text.trim() == text {
        return format!("{KEY}={name}\t{text}");
    }
    let copy = t.copy.as_ref().map_or(Value::Null, |k| k.0.to_json());
    format!("{ITEM_KEY}={}", json!({ "name": name, "text": text, "copy": copy }))
}

/// `base`, or with a number after it if that's taken.
pub fn free_name(list: &[SavedText], base: &str) -> String {
    let base = base.split_whitespace().collect::<Vec<_>>().join(" ");
    let base = if base.is_empty() { "Untitled".into() } else { base };
    (1..).map(|n| if n == 1 { base.clone() } else { format!("{base} {n}") }).find(|n| find(list, n).is_none()).unwrap_or(base)
}

/// A name as typed, with single spaces; not empty, and not another's
/// (`except`: the one being renamed).
pub fn check_name(list: &[SavedText], typed: &str, except: Option<&str>) -> Result<String, String> {
    let name = typed.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("A saved item needs a name.".into());
    }
    match find(list, &name).filter(|t| !except.is_some_and(|e| same(e, &t.name))) {
        Some(t) => Err(format!("There is a saved item named {} already.", t.name)),
        None => Ok(name),
    }
}

/// Renames one, and its shortcut with it. `follow` does the same for the
/// search's pins and nicknames, which are in a file of their own.
pub fn rename(s: &mut Settings, old: &str, typed: &str) -> Result<String, String> {
    let name = check_name(&s.saved_texts, typed, Some(old))?;
    let t = s.saved_texts.iter_mut().find(|t| t.name == old).ok_or("That saved item is gone.")?;
    t.name = name.clone();
    let (from, to) = (item_id(old), item_id(&name));
    for b in s.bindings.iter_mut().filter(|b| b.item.id == from) {
        (b.item.id, b.item.title) = (to.clone(), name.clone());
    }
    for r in s.shortcuts_off.iter_mut().filter(|r| r.item == from) {
        r.item = to.clone();
    }
    Ok(name)
}

/// Removes one, and its shortcut. Gives back what to `discard`, once saved.
pub fn remove(s: &mut Settings, name: &str) -> Option<Kept> {
    let at = s.saved_texts.iter().position(|t| t.name == name)?;
    s.bindings.retain(|b| b.item.id != item_id(name));
    s.saved_texts.remove(at).copy
}

/// Whether pins or nicknames name this text.
pub fn is_in(b: &Bias, name: &str) -> bool {
    let id = item_id(name);
    b.pinned.iter().chain(&b.buried_items).chain(b.nicks.iter().map(|n| &n.item)).any(|s| s.id == id)
}

/// Pins and nicknames after a text was renamed, or removed (`to` is None).
pub fn follow(b: &mut Bias, old: &str, to: Option<&str>) {
    let id = item_id(old);
    let Some(name) = to else {
        b.pinned.retain(|s| s.id != id);
        b.buried_items.retain(|s| s.id != id);
        b.nicks.retain(|n| n.item.id != id);
        return;
    };
    let items = b.pinned.iter_mut().chain(&mut b.buried_items).chain(b.nicks.iter_mut().map(|n| &mut n.item));
    for s in items.filter(|s| s.id == id) {
        *s = Saved { source: SOURCE.into(), id: item_id(name), title: name.into() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Hotkey;

    fn text(name: &str, text: &str) -> SavedText {
        SavedText::plain(name, text)
    }

    /// Back from its line.
    fn again(t: &SavedText) -> Option<SavedText> {
        let line = line(t);
        assert_eq!(line.lines().count(), 1);
        let (key, v) = line.split_once('=').unwrap();
        // The ini's lines are trimmed.
        if key == KEY { parse(v.trim()) } else { parse_item(v.trim()) }
    }

    fn item(name: &str) -> Saved {
        Saved { source: SOURCE.into(), id: item_id(name), title: name.into() }
    }

    #[test]
    fn lines_round_trip() {
        for t in [text("notes", "https://example.com/?key=a=b#+$7;x"), text("My e-mail", "me@example.com"), text("empty", ""), text("שלום", "a\tb")] {
            assert!(line(&t).starts_with("saved_text="));
            assert_eq!(again(&t), Some(t));
        }
        for t in [text("a", "one\nshortcut=x\n\n\t\"quoted\" \\n"), text("b", "  led in")] {
            assert_eq!(again(&t), Some(t));
        }
        assert_eq!(parse("\tno name"), None);
    }

    #[test]
    fn never_in_the_log() {
        let mut e = store::tests::entry("hush", &dir());
        let shorter = SavedText { copy: Some(Kept(e.clone())), ..text("notes", "hush") };
        assert!(!format!("{shorter:?}").contains("hush"));
        let Body::Text(long) = &mut e.content.body else { unreachable!() };
        long.full = Some(PathBuf::new());
        let t = SavedText { copy: Some(Kept(e)), ..text("notes", "hush") };
        assert!(!format!("{t:?}").contains("hush"));
    }

    #[test]
    fn copies_round_trip() {
        let mut files = store::tests::entry("", &dir());
        files.content.body = Body::Files(vec![r"C:\a b\c.txt".into()]);
        let t = SavedText { copy: Some(Kept(files)), ..text("cv", "") };
        assert_eq!(again(&t).as_ref(), Some(&t));
        assert!(t.is_set() && t.whole().is_some());

        // of a formatted text, the text is the one that's edited
        let t = SavedText { copy: Some(Kept(store::tests::entry("", &dir()))), ..text("sign", "Best,\nBar") };
        assert_eq!(again(&t).as_ref(), Some(&t));
        assert!(t.whole().is_none());
        assert_eq!(t.content().text().unwrap().unwrap(), "Best,\r\nBar");
    }

    /// drawer.ini's lines are the ones written before items held a `Content`.
    #[test]
    fn older_lines_are_written_the_same() {
        for row in store::tests::ROWS {
            for text in [r#""""#, r#""one\nשתיים \"3\"""#] {
                let v = format!(r#"{{"name":"n ש","text":{text},"copy":{row}}}"#);
                assert_eq!(line(&parse_item(&v).unwrap()), format!("saved_item={v}"));
            }
        }
        let v = r#"{"name":"two","text":"a\nb","copy":null}"#;
        assert_eq!(line(&parse_item(v).unwrap()), format!("saved_item={v}"));
    }

    #[test]
    fn what_a_search_item_copies() {
        let copied = |t: &SavedText| t.content().text().unwrap().map(|t| t.into_owned());
        let t = text("a", "one\ntwo");
        assert_eq!((copied(&t).as_deref(), t.content().link()), (Some("one\r\ntwo"), None));
        assert_eq!(text("a", "https://a.b").content().link(), Some("https://a.b"));
        // of a formatted one, the text as it's kept here
        let mut e = store::tests::entry("", &dir());
        assert_eq!(copied(&SavedText { copy: Some(Kept(e.clone())), ..text("a", "x\ny") }).as_deref(), Some("x\r\ny"));
        e.content.body = Body::Files(vec![r"C:\a".into()]);
        let t = SavedText { copy: Some(Kept(e)), ..text("a", "") };
        assert_eq!((copied(&t), t.content().files()), (None, vec![r"C:\a".into()]));
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let list = [text("Image", "x"), text("image 2", "y")];
        assert_eq!((free_name(&list, "Image"), free_name(&list, " My \n cv"), free_name(&list, " ")), ("Image 3".into(), "My cv".into(), "Untitled".into()));
    }

    #[test]
    fn a_renamed_one_keeps_its_shortcut_and_pin() {
        let mut s = Settings { saved_texts: vec![text("notes", "x"), text("mail", "y")], ..Settings::default() };
        s.bind(Hotkey { mods: 3, vk: 'N' as u32 }, item("notes")).unwrap();
        let mut b = Bias::default();
        b.toggle_pin(item("notes"));
        b.set_nick("n", item("notes")).unwrap();

        assert!(rename(&mut s, "notes", "MAIL").is_err() && rename(&mut s, "notes", " ").is_err());
        let name = rename(&mut s, "notes", " My  notes ").unwrap();
        follow(&mut b, "notes", Some(&name));
        assert_eq!(s.saved_texts[0], text("My notes", "x"));
        assert!(s.bindings.iter().any(|b| b.item == item("My notes")));
        assert_eq!((&b.pinned[0], &b.nicks[0].item), (&item("My notes"), &item("My notes")));
        assert_eq!(rename(&mut s, "My notes", "my notes").as_deref(), Ok("my notes")); // only its case

        assert_eq!(remove(&mut s, "my notes"), None);
        follow(&mut b, "My notes", None);
        assert!(s.shortcut_of("text:my notes").is_none() && s.saved_texts.len() == 1);
        assert!(!is_in(&b, "My notes"));
    }
}
