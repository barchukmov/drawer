//! The rules of nicknames, for the search bar and Settings alike.
//!
//! An item may have several; a nickname names one item, ignoring case. A taken
//! one is refused, never moved. A refused change writes nothing. An editor whose
//! field was emptied calls [`remove`] for the nickname it showed.
//!
//! Each of the four edits the file; the `_in` ones are the rules themselves, for
//! an edit that does more. A file edited by hand may have the same name twice.

use super::bias::{self, Bias, Nick};
use crate::core::refs::ItemRef;
use std::fmt;

/// Its text may name an item, so it's never logged.
#[derive(Clone, Debug, PartialEq)]
pub enum NameError {
    Empty,
    /// It has characters that can't be typed or shown, such as NUL.
    Invalid,
    Taken { by: ItemRef },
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

/// Gives the item one more nickname, after the others.
pub fn add(item: &ItemRef, name: &str) -> Result<(), NameError> {
    bias::try_update(|b| add_in(b, item, name))
}

/// Changes one of the item's nicknames where it stands; its icon stays. The
/// item is asked for too, as `old` may be another's by now.
pub fn rename(item: &ItemRef, old: &str, new: &str) -> Result<(), NameError> {
    bias::try_update(|b| rename_in(b, item, old, new))
}

/// Takes one nickname from the item. Fine if it's gone already.
pub fn remove(item: &ItemRef, name: &str) -> Result<(), NameError> {
    bias::try_update(|b| {
        remove_in(b, item, name);
        Ok(())
    })
}

/// Takes all of them.
pub fn clear(item: &ItemRef) -> Result<(), NameError> {
    bias::try_update(|b| {
        clear_in(b, item);
        Ok(())
    })
}

pub fn add_in(b: &mut Bias, item: &ItemRef, name: &str) -> Result<(), NameError> {
    let nick = check(name)?;
    free(b, &nick)?;
    b.nicks.push(Nick { nick, item: item.clone(), icon: None });
    Ok(())
}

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

pub fn clear_in(b: &mut Bias, item: &ItemRef) {
    b.nicks.retain(|n| n.item.id != item.id);
}

fn free(b: &Bias, nick: &str) -> Result<(), NameError> {
    b.nicks.iter().find(|n| same(&n.nick, nick)).map_or(Ok(()), |n| Err(NameError::Taken { by: n.item.clone() }))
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
mod tests {
    use super::*;

    #[test]
    fn the_rules() {
        let item = |id: &str| ItemRef { source: "t".into(), id: id.into(), title: id.to_uppercase() };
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
        clear_in(&mut b, &x);
        assert!(b.nicks.is_empty());
    }
}
