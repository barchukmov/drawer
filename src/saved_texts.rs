//! What the user copies often, each under a name: search for the name, press
//! Enter, and it's on the clipboard. Kept in drawer.ini, edited in
//! Settings → Clipboard. Like anything the search finds, one can have a
//! shortcut, a pin or a nickname; those know it by its name (`item_id`).
//!
//! Plain text is all in the ini. Anything else is a clipboard entry of its
//! own (`Kept`), as in the history but never trimmed: its files are in
//! `clipboard\saved`, written once by whoever saves it.
//!
//! They're about to be a collection with ids of their own: `store` has it, and
//! `legacy` reads what's here for the move, which is `migration`. That's off
//! until nothing here is used any more.

pub mod legacy;
pub mod migration;
pub mod store;

pub use self::store::{dir, Kept};
use crate::base::messages::LinkMark;
use crate::base::storage;
use crate::clipboard::store::{self as clips, Copied, Entry};
use crate::collections::{Policy as _, Record as _};
use crate::core::content::Content;
use crate::core::refs::ItemRef;
use crate::settings::{Secret, Settings};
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
        store::whole(self.copy.as_ref())
    }

    /// What it copies.
    pub fn content(&self) -> Content {
        store::content(&self.text, self.copy.as_ref())
    }
}

/// Keeps an entry of the history. Copies files, so not for the UI thread.
pub fn keep(e: &Entry) -> Result<(Secret, Option<Kept>), String> {
    writing(|| clips::copy_to(e, &clips::dir(), dir()).map(store::made))
}

/// Keeps something just copied, or dropped.
pub fn keep_new(copied: Copied) -> Result<(Secret, Option<Kept>), String> {
    writing(|| clips::write_to(copied, dir()).map(store::made))
}

/// Writes or deletes files of items, but not while those are being moved.
fn writing<T>(write: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::fs::create_dir_all(dir()).map_err(|e| format!("Could not create the saved items' folder: {e}"))?;
    let _ours = storage::enter(&dir().join(store::Saved::LIST)).map_err(|e| e.about("the saved item"))?;
    write()
}

/// Deletes the files of one that's no longer in the settings.
pub fn discard(copy: Option<Kept>) {
    if let Some(copy) = copy {
        std::thread::spawn(move || {
            // If that's refused, a file is left that nobody needs.
            let _ = writing(|| {
                clips::delete_from(&copy.0, &dir());
                Ok(())
            });
        });
    }
}

/// The saved one a search item is.
fn of_item(id: &str) -> Option<SavedText> {
    find(&crate::settings::load().saved_texts, name_of(id)?).cloned()
}

/// The files a search item stands for, if it's a saved image or files.
pub fn files(id: &str) -> Vec<PathBuf> {
    of_item(id).map_or(Vec::new(), |t| t.content().files())
}

pub fn item_id(name: &str) -> String {
    format!("{PREFIX}{name}")
}

/// What a shortcut, a pin or a nickname for it points at.
pub fn item(name: &str) -> ItemRef {
    ItemRef { source: SOURCE.into(), id: item_id(name), title: name.into() }
}

pub fn name_of(id: &str) -> Option<&str> {
    id.strip_prefix(PREFIX)
}

pub fn find<'a>(list: &'a [SavedText], name: &str) -> Option<&'a SavedText> {
    store::named(list, name, |t| &t.name)
}

/// The saved link that was offered as `link`. Refused if it holds anything else
/// by now: that may be a password, and nobody asked for it.
pub fn same_link<'a>(list: &'a [SavedText], name: &str, link: LinkMark) -> Result<&'a SavedText, String> {
    let t = find(list, name).filter(|t| t.is_set()).ok_or("That saved item is gone.")?;
    if t.content().link().map(LinkMark::of) != Some(link) {
        return Err(format!("{} has changed. Search again.", t.name));
    }
    Ok(t)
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
    let copy = Entry::from_json(&v["copy"], &dir()).map(Kept::from);
    Some(SavedText { name: s("name"), text: Secret(s("text")), copy }).filter(|t| !t.name.trim().is_empty())
}

/// Its line of drawer.ini.
pub fn line(t: &SavedText) -> String {
    let name = t.name.replace(['\n', '\r', '\t'], " ");
    let text = &t.text.0;
    if t.copy.is_none() && !text.contains(['\n', '\r']) && text.trim() == text {
        return format!("{KEY}={name}\t{text}");
    }
    let copy = t.copy.as_ref().map_or(Value::Null, Kept::to_json);
    format!("{ITEM_KEY}={}", json!({ "name": name, "text": text, "copy": copy }))
}

/// `base`, or with a number after it if that's taken.
pub fn free_name(list: &[SavedText], base: &str) -> String {
    store::free(base, |n| find(list, n).is_some())
}

/// A name as typed, with single spaces; not empty, and not another's
/// (`except`: the one being renamed).
pub fn check_name(list: &[SavedText], typed: &str, except: Option<&str>) -> Result<String, String> {
    store::checked(typed, |name| {
        let itself = |t: &&SavedText| except.is_some_and(|e| store::same(e, &t.name));
        find(list, name).filter(|t| !itself(t)).map(|t| format!("There is a saved item named {} already.", t.name))
    })
}

/// Renames one, and its shortcut with it. The search's pins and nicknames are in
/// a file of their own: `Bias::follow` is for those.
pub fn rename(s: &mut Settings, old: &str, typed: &str) -> Result<String, String> {
    let name = check_name(&s.saved_texts, typed, Some(old))?;
    let t = s.saved_texts.iter_mut().find(|t| t.name == old).ok_or("That saved item is gone.")?;
    t.name = name.clone();
    let (from, to) = (item_id(old), item(&name));
    for b in s.bindings.iter_mut().filter(|b| b.item.id == from) {
        b.item = to.clone();
    }
    for r in s.shortcuts_off.iter_mut().filter(|r| r.item == from) {
        r.item = to.id.clone();
    }
    Ok(name)
}

/// Removes one, and its shortcut. Gives back what to `discard`, once saved.
pub fn remove(s: &mut Settings, name: &str) -> Option<Kept> {
    let at = s.saved_texts.iter().position(|t| t.name == name)?;
    s.bindings.retain(|b| b.item.id != item_id(name));
    s.saved_texts.remove(at).copy
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::content::Body;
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
    fn copies_round_trip() {
        let mut files = clips::tests::entry("", &dir());
        files.content.body = Body::Files(vec![r"C:\a b\c.txt".into()]);
        let t = SavedText { copy: Some(files.into()), ..text("cv", "") };
        assert_eq!(again(&t).as_ref(), Some(&t));

        // of a formatted text, the text is the one that's edited
        let t = SavedText { copy: Some(clips::tests::entry("", &dir()).into()), ..text("sign", "Best,\nBar") };
        assert_eq!(again(&t).as_ref(), Some(&t));
    }

    /// drawer.ini's lines are the ones written before items held a `Content`.
    #[test]
    fn older_lines_are_written_the_same() {
        for row in clips::tests::ROWS {
            for text in [r#""""#, r#""one\nשתיים \"3\"""#] {
                let v = format!(r#"{{"name":"n ש","text":{text},"copy":{row}}}"#);
                assert_eq!(line(&parse_item(&v).unwrap()), format!("saved_item={v}"));
            }
        }
        let v = r#"{"name":"two","text":"a\nb","copy":null}"#;
        assert_eq!(line(&parse_item(v).unwrap()), format!("saved_item={v}"));
    }

    #[test]
    fn a_link_that_changed_is_refused() {
        let link = LinkMark::of("https://a.b/?key=1");
        let look = |now: &str| same_link(&[text("Site", now)], "site", link).map(|t| t.text.0.clone());
        for same in ["https://a.b/?key=1", " https://a.b/?key=1\n"] {
            assert_eq!(look(same), Ok(same.into()));
        }
        for other in ["hunter2", "https://a.b/?key=2", "see https://a.b/?key=1"] {
            assert_eq!(look(other), Err("Site has changed. Search again.".into()));
        }
        assert_eq!(look(""), Err("That saved item is gone.".into()));
        assert!(same_link(&[], "site", link).is_err());
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let list = [text("Image", "x"), text("image 2", "y")];
        assert_eq!((free_name(&list, "Image"), free_name(&list, " My \n cv"), free_name(&list, " ")), ("Image 3".into(), "My cv".into(), "Untitled".into()));
    }

    #[test]
    fn a_renamed_one_keeps_its_shortcut() {
        let mut s = Settings { saved_texts: vec![text("notes", "x"), text("mail", "y")], ..Settings::default() };
        s.bind(Hotkey { mods: 3, vk: 'N' as u32 }, item("notes")).unwrap();

        assert!(rename(&mut s, "notes", "MAIL").is_err() && rename(&mut s, "notes", " ").is_err());
        assert_eq!(rename(&mut s, "notes", " My  notes ").as_deref(), Ok("My notes"));
        assert_eq!(s.saved_texts[0], text("My notes", "x"));
        assert!(s.bindings.iter().any(|b| b.item == item("My notes")));
        assert_eq!(rename(&mut s, "My notes", "my notes").as_deref(), Ok("my notes")); // only its case

        assert_eq!(remove(&mut s, "my notes"), None);
        assert!(s.shortcut_of("text:my notes").is_none() && s.saved_texts.len() == 1);
    }
}
