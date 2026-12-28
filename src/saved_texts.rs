//! What the user copies often, each under a name: search for the name, press
//! Enter, and it's on the clipboard. Edited in Settings → Clipboard. Like
//! anything the search finds, one can have a shortcut, a pin or a nickname;
//! those know it by its id (`saved:<id>`), so its name is only a label.
//!
//! - `store` is the list, and changing it;
//! - `migration` moved them there from drawer.ini, as the tray started;
//! - `legacy` reads what older builds had in drawer.ini, for that.
//!
//! Who shows or copies one reads them with [`now`]. That also has them while
//! they couldn't be moved. What the rest of Drawer does with them, and the
//! thread that changes them, is in `crate::features::saved`.

pub mod legacy;
pub mod migration;
pub mod store;

pub use self::migration::now;
pub use self::store::{dir, SavedId, SavedItem};
use crate::base::messages::LinkMark;

/// The search window's source of these.
pub const SOURCE: &str = crate::base::refs::SAVED;

/// The saved items, to show or copy. Not for changing them: a change starts from
/// the list itself.
#[derive(Clone, Default)]
pub struct Now {
    pub items: Vec<SavedItem>,
    /// The ids by the names they had in drawer.ini, until all of it is moved:
    /// what points at an item may still have its name.
    names: Vec<(String, SavedId)>,
}

impl Now {
    /// Those of the list, which is all there is after the move.
    pub fn listed(items: Vec<SavedItem>) -> Now {
        Now { items, names: Vec::new() }
    }

    /// What an `ItemRef::id` points at. None if it's gone, or not one of these.
    pub fn of_ref(&self, id: &str) -> Option<&SavedItem> {
        match SavedId::of_ref(id) {
            Some(id) => self.get(&id),
            None => {
                let name = id.strip_prefix("text:")?;
                // The first, as ever, if there are two.
                self.get(&self.names.iter().find(|(n, _)| store::same(n, name))?.1)
            }
        }
    }

    pub fn get(&self, id: &SavedId) -> Option<&SavedItem> {
        self.items.iter().find(|t| t.id == *id)
    }
}

/// Whether it's still the link that was offered as `link`. If it holds anything
/// else by now, that may be a password, and nobody asked for it.
pub fn same_link(t: &SavedItem, link: LinkMark) -> Result<(), String> {
    if t.content().link().map(LinkMark::of) != Some(link) {
        return Err(format!("{} has changed. Search again.", t.name));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::settings::Secret;

    /// Plain texts, by their names and with ids `n-1` from 1.
    pub fn items(all: &[(&str, &str)]) -> Vec<SavedItem> {
        let item = |(i, (name, text)): (usize, &(&str, &str))| SavedItem {
            id: SavedId::parse(&format!("{}-1", i + 1)).unwrap(),
            name: name.to_string(),
            private: true,
            text: Secret(text.to_string()),
            copy: None,
        };
        all.iter().enumerate().map(item).collect()
    }

    pub fn now_with(all: &[(&str, &str)]) -> Now {
        Now::listed(items(all))
    }

    #[test]
    fn a_link_that_changed_is_refused() {
        let link = LinkMark::of("https://a.b/?key=1");
        let look = |now: &str| same_link(&items(&[("Site", now)])[0], link);
        for same in ["https://a.b/?key=1", " https://a.b/?key=1\n"] {
            assert_eq!(look(same), Ok(()));
        }
        for other in ["", "hunter2", "https://a.b/?key=2", "see https://a.b/?key=1"] {
            assert_eq!(look(other), Err("Site has changed. Search again.".into()));
        }
    }

    /// After the move, what's still by name points at one that was gone then. A
    /// new item of that name isn't it.
    #[test]
    fn names_mean_something_only_until_the_move() {
        let mut now = now_with(&[("notes", "a"), ("Notes", "b")]);
        assert_eq!(now.of_ref("saved:2-1").unwrap().text.0, "b");
        for gone in ["saved:3-1", "saved:notes", "text:notes", "notes", r"C:\notes"] {
            assert!(now.of_ref(gone).is_none(), "{gone}");
        }
        now.names = now.items.iter().map(|t| (t.name.clone(), t.id.clone())).collect();
        assert_eq!(now.of_ref("text:NOTES").unwrap().text.0, "a");
        assert!(now.of_ref("text:gone").is_none());
    }
}
