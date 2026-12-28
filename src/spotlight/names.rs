//! The rules of nicknames, for the search bar and Settings alike.
//!
//! An item may have several; a nickname names one item, ignoring case. A taken
//! one is refused, never moved. A refused change writes nothing. A [`NameBox`] is
//! what every editor types them in; emptied, it removes the nickname it showed.
//!
//! [`in_file`] and [`remove`] edit the file; the `_in` ones are the rules
//! themselves, for an edit that does more. A file edited by hand may have the
//! same name twice.

use super::bias::{self, Bias, Nick};
use crate::core::refs::ItemRef;
use std::fmt;
use std::sync::OnceLock;

/// Its text may name an item, so it's never logged.
#[derive(Clone, Debug, PartialEq)]
pub enum NameError {
    Empty,
    /// It has control characters, such as NUL: pasted, as they can't be typed or
    /// seen. Not tabs and line breaks, which become spaces.
    Invalid,
    Taken { by: ItemRef },
    /// The one that has it was removed, so no search finds that one.
    TakenByRemoved { by: ItemRef },
    /// The nickname to rename isn't the item's any more.
    Gone,
    /// The file couldn't be read or saved: why.
    File(String),
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NameError::Empty => f.write_str("A nickname can't be empty."),
            NameError::Invalid => f.write_str("A nickname can't have control characters."),
            NameError::Taken { by } => write!(f, "That's already the nickname of {}.", by.title),
            NameError::TakenByRemoved { by } => write!(f, "That's still the nickname of {}, which was removed. You can remove the nickname in Settings → Search.", by.title),
            NameError::Gone => f.write_str("That nickname has changed meanwhile."),
            NameError::File(why) => f.write_str(why),
        }
    }
}

impl From<String> for NameError {
    fn from(why: String) -> Self {
        NameError::File(why)
    }
}

/// Gives an item as it's called now, or None if it was removed.
type LookUp = fn(&ItemRef) -> Option<ItemRef>;

static LOOK_UP: OnceLock<LookUp> = OnceLock::new();

/// How to look up whose nickname it is, when one is refused. It's given from
/// above, as saved items can't be seen from here.
pub fn look_up_with(f: LookUp) {
    let _ = LOOK_UP.set(f);
}

/// Takes one nickname from the item. Fine if it's gone already.
pub fn remove(item: &ItemRef, name: &str) -> Result<(), NameError> {
    bias::try_update(|b| {
        remove_in(b, item, name);
        Ok(())
    })
}

/// Gives the item one more nickname, after the others.
pub fn add_in(b: &mut Bias, item: &ItemRef, name: &str) -> Result<(), NameError> {
    let nick = check(name)?;
    free(b, &nick)?;
    b.nicks.push(Nick { nick, item: item.clone(), icon: None });
    Ok(())
}

/// Changes one of the item's nicknames where it stands; its icon stays. The
/// item is asked for too, as `old` may be another's by now.
pub fn rename_in(b: &mut Bias, item: &ItemRef, old: &str, new: &str) -> Result<(), NameError> {
    let at = b.nicks.iter().position(|n| n.item.id == item.id && same(&n.nick, old)).ok_or(NameError::Gone)?;
    let nick = check(new)?;
    if !same(&nick, old) {
        free(b, &nick)?;
    }
    b.nicks[at].nick = nick;
    Ok(())
}

pub fn remove_in(b: &mut Bias, item: &ItemRef, name: &str) {
    b.nicks.retain(|n| n.item.id != item.id || !same(&n.nick, name));
}

/// A change to the list that may be refused.
pub type Edit<'a> = &'a mut dyn FnMut(&mut Bias) -> Result<(), NameError>;

/// Makes the change in the file, for [`NameBox::save`].
pub fn in_file(edit: Edit) -> Result<(), NameError> {
    bias::try_update(edit)
}

/// The box one nickname of an item is typed in.
pub struct NameBox {
    item: ItemRef,
    /// The nickname it's for, as last saved. None: a new one, or removed.
    nick: Option<String>,
}

impl NameBox {
    pub fn new(item: ItemRef, nick: Option<&str>) -> NameBox {
        NameBox { item, nick: nick.map(String::from) }
    }

    pub fn item(&self) -> &ItemRef {
        &self.item
    }

    /// What the box shows until something is typed.
    pub fn nick(&self) -> &str {
        self.nick.as_deref().unwrap_or_default()
    }

    /// Adds, renames or (nothing typed) removes the nickname, by `save`, which
    /// isn't called if there's nothing to change. So it's fine to save again
    /// when Enter closed the box, and the box then loses the focus.
    pub fn save(&mut self, typed: &str, save: impl FnOnce(Edit) -> Result<(), NameError>) -> Result<(), NameError> {
        let typed = tidy(typed);
        if typed == tidy(self.nick()) {
            return Ok(());
        }
        save(&mut |b| match &self.nick {
            None => add_in(b, &self.item, &typed),
            Some(old) if typed.is_empty() => {
                remove_in(b, &self.item, old);
                Ok(())
            }
            Some(old) => rename_in(b, &self.item, old, &typed),
        })?;
        self.nick = Some(typed).filter(|n| !n.is_empty());
        Ok(())
    }
}

fn free(b: &Bias, nick: &str) -> Result<(), NameError> {
    match b.nicks.iter().find(|n| same(&n.nick, nick)) {
        Some(n) => Err(taken(&n.item, |item| LOOK_UP.get().map_or_else(|| Some(item.clone()), |f| f(item)))),
        None => Ok(()),
    }
}

fn taken(by: &ItemRef, now: impl FnOnce(&ItemRef) -> Option<ItemRef>) -> NameError {
    match now(by) {
        Some(by) => NameError::Taken { by },
        None => NameError::TakenByRemoved { by: by.clone() },
    }
}

/// As it's kept: with single spaces, its case as typed.
fn check(typed: &str) -> Result<String, NameError> {
    let nick = tidy(typed);
    if nick.is_empty() {
        return Err(NameError::Empty);
    }
    if nick.contains(char::is_control) {
        return Err(NameError::Invalid);
    }
    Ok(nick)
}

fn tidy(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn same(a: &str, b: &str) -> bool {
    tidy(a).to_lowercase() == tidy(b).to_lowercase()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::spotlight::bias::tests::Fixture;

    pub(crate) fn item(id: &str) -> ItemRef {
        ItemRef { source: "t".into(), id: id.into(), title: id.to_uppercase() }
    }

    /// A list in a file, to check the rules on through an editor's own box.
    pub(crate) struct World {
        file: Fixture,
        item: ItemRef,
    }

    impl World {
        pub(crate) fn new(name: &str, item: ItemRef) -> World {
            World { file: Fixture::new(name), item }
        }

        /// The item gets two nicknames, the first with an icon. Another item's
        /// is between them.
        fn fill(&self) -> Bias {
            let nick = |nick: &str, item: &ItemRef, icon: Option<&str>| Nick { nick: nick.into(), item: item.clone(), icon: icon.map(String::from) };
            let list = vec![nick("one two", &self.item, Some("i")), nick("Ae", &item("other"), None), nick("three", &self.item, None)];
            self.edit(|b| b.nicks = list);
            self.file.load()
        }

        fn edit(&self, f: impl FnOnce(&mut Bias)) {
            let edit = |b: &mut Bias| {
                f(b);
                Ok(())
            };
            self.file.try_update::<String>(edit).unwrap();
        }

        /// Types in the box and saves. Gives the nicknames then; if it's
        /// refused, the file is the same to the byte.
        fn save(&self, name: &mut NameBox, typed: &str) -> Result<Vec<Nick>, NameError> {
            let before = self.file.bytes();
            let saved = name.save(typed, |edit| self.file.try_update(edit));
            if saved.is_err() {
                assert_eq!(self.file.bytes(), before, "{typed:?}");
            }
            saved.map(|_| self.file.load().nicks)
        }

        /// `open`: the editor's box for this one of the item's nicknames.
        pub(crate) fn check_edits(&self, open: impl Fn(&Bias, &str) -> NameBox) {
            let refused = [
                ("aE", NameError::Taken { by: item("other") }),
                (" THREE ", NameError::Taken { by: self.item.clone() }),
                ("a\0b", NameError::Invalid),
                ("\u{1b}", NameError::Invalid),
            ];
            for (typed, why) in refused {
                let mut name = open(&self.fill(), "one two");
                assert_eq!(self.save(&mut name, typed), Err(why), "{typed:?}");
                assert_eq!(name.nick(), "one two");
            }
            // It keeps its place, its item and its icon; the others stay.
            for (nick, at, typed, want) in [("one two", 0, "One TWO", "One TWO"), ("one two", 0, " f\to\nur ", "f o ur"), ("three", 2, "four", "four")] {
                let b = self.fill();
                let mut name = open(&b, nick);
                assert_eq!((name.nick(), name.item()), (nick, &self.item));
                let mut after = b.nicks;
                after[at].nick = want.into();
                assert_eq!(self.save(&mut name, typed), Ok(after), "{typed:?}");
                name.save(typed, |_| panic!("saved twice")).unwrap();
            }
            // Emptied, only that one goes.
            for (nick, at) in [("one two", 0), ("three", 2)] {
                let b = self.fill();
                let mut name = open(&b, nick);
                let mut after = b.nicks;
                after.remove(at);
                assert_eq!(self.save(&mut name, " \t"), Ok(after), "{nick}");
                name.save("", |_| panic!("saved twice")).unwrap();
            }
            // It's removed meanwhile, then given to the other item.
            let mut name = open(&self.fill(), "one two");
            self.edit(|b| remove_in(b, &self.item, "one two"));
            assert_eq!(self.save(&mut name, "four"), Err(NameError::Gone));
            self.edit(|b| add_in(b, &item("other"), "one two").unwrap());
            assert_eq!(self.save(&mut name, "four"), Err(NameError::Gone));
            let now = self.file.load().nicks;
            assert_eq!(self.save(&mut name, ""), Ok(now));
            // Nothing was changed in the box.
            open(&self.fill(), "one two").save(" one two", |_| panic!("saved")).unwrap();
        }

        /// `open`: the editor's box for one more nickname of the item.
        pub(crate) fn check_adds(&self, open: impl Fn() -> NameBox) {
            let mut after = self.fill().nicks;
            for (typed, why) in [("AE", NameError::Taken { by: item("other") }), ("Three", NameError::Taken { by: self.item.clone() }), ("a\0b", NameError::Invalid)] {
                assert_eq!(self.save(&mut open(), typed), Err(why), "{typed:?}");
            }
            open().save(" ", |_| panic!("saved nothing")).unwrap();
            let mut name = open();
            assert_eq!((name.nick(), name.item()), ("", &self.item));
            after.push(Nick { nick: "New One".into(), item: self.item.clone(), icon: None });
            assert_eq!(self.save(&mut name, " New  One"), Ok(after));
            name.save("New One", |_| panic!("saved twice")).unwrap();
        }
    }

    /// Reads the editors' code: why a nickname was refused may name an item, so
    /// it's shown and never logged.
    #[test]
    fn no_editor_logs_a_name() {
        // Whoever has a nickname to save or take away, wherever it is.
        fn read(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
            for path in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
                if path.is_dir() {
                    read(&path, out);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    out.push((path.file_name().unwrap().to_string_lossy().into(), std::fs::read_to_string(&path).unwrap()));
                }
            }
        }
        let mut all = Vec::new();
        read(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut all);
        let edits = |text: &str| ["NameBox", "NameError", "name_in_file(", "names::", "bias::try_update("].iter().any(|e| text.contains(e));
        let editors: Vec<(String, String)> = all.into_iter().filter(|(_, text)| edits(text)).collect();
        for known in ["bar.rs", "edits.rs", "search.rs", "texts.rs", "bias.rs", "names.rs", "saved.rs", "offers.rs"] {
            assert!(editors.iter().any(|(name, _)| name == known), "{known}");
        }
        let logged: Vec<&str> = editors.iter().map(|(_, text)| text).flat_map(|s| s.split(concat!("log", "!(")).skip(1)).map(|l| &l[..l.find(");").unwrap_or(l.len())]).collect();
        assert!(logged.len() > 10, "{}", logged.len());
        for line in logged {
            for private in ["{e", ", e", "&e", "title", "typed", "nick}", "name}", "result}"] {
                assert!(!line.contains(private), "{private} in log!({line})");
            }
        }
    }

    #[test]
    fn a_removed_items_nickname_is_said_to_be_that() {
        let old = item("mail");
        let said = taken(&old, |_| None).to_string();
        assert!(said.contains("MAIL, which was removed") && said.contains("Settings → Search"), "{said}");
        // One that's there goes by its name now.
        assert_eq!(taken(&old, |_| Some(item("post"))), NameError::Taken { by: item("post") });
    }

    #[test]
    fn the_rules() {
        let (x, y) = (item("x"), item("y"));
        let mut b = Bias::default();
        add_in(&mut b, &x, " one  two ").unwrap();
        add_in(&mut b, &x, "three").unwrap();
        b.nicks[0].icon = Some("i".into());
        let before = b.clone();
        let taken = || Err(NameError::Taken { by: item("x") });
        assert_eq!(add_in(&mut b, &y, "ONE TWO"), taken());
        assert_eq!(rename_in(&mut b, &x, "three", "one two"), taken());
        assert_eq!((add_in(&mut b, &y, " \t"), add_in(&mut b, &y, "a\0b")), (Err(NameError::Empty), Err(NameError::Invalid)));
        assert_eq!((rename_in(&mut b, &x, "nope", "z"), rename_in(&mut b, &y, "three", "z")), (Err(NameError::Gone), Err(NameError::Gone)));
        remove_in(&mut b, &y, "three");
        assert_eq!(b, before);
        // In place, with its icon; the case alone may change.
        rename_in(&mut b, &x, "one two", "One Two").unwrap();
        rename_in(&mut b, &x, "one two", "four").unwrap();
        assert_eq!(b.nicks[0], Nick { nick: "four".into(), item: x.clone(), icon: Some("i".into()) });
        remove_in(&mut b, &x, "FOUR");
        assert!(b.nicks_of("x").eq(["three"]));
    }
}
