//! The visible order and selection change together. No window or event loop.
use crate::core::commands::Offer;
use crate::core::cursor::{Cursor, Policy};

pub enum Change {
    /// A new question, optionally starting on a particular row.
    Reset(Option<String>),
    Refresh,
    Reorder,
}

pub struct Model<R, T> {
    pub(super) all: Vec<R>,
    visible: Vec<usize>,
    id: fn(&R) -> &String,
    pub(in crate::ui) cursor: Cursor<String>,
    pub(super) menu: Option<Menu<T>>,
    // A failed read doesn't replace the last good snapshot. Navigation and
    // filtering can't dismiss its warning either.
    pub(super) read_error: Option<String>,
}

pub struct Menu<T> {
    pub(super) id: String,
    pub(super) target: T,
    pub(super) offers: Vec<Offer>,
    pub(super) on: Option<usize>,
}

impl<R, T> Model<R, T> {
    pub(in crate::ui) fn new(policy: Policy, id: fn(&R) -> &String) -> Self {
        Self { all: Vec::new(), visible: Vec::new(), id, cursor: Cursor::new(policy), menu: None, read_error: None }
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn get(&self, ix: usize) -> Option<&R> {
        self.all.get(*self.visible.get(ix)?)
    }

    pub fn current(&self) -> Option<&R> {
        self.get(self.cursor.index()?)
    }

    pub fn find(&self, id: &str) -> Option<&R> {
        self.all.iter().find(|row| (self.id)(row) == id)
    }

    pub(in crate::ui) fn arrange(&mut self, visible: Vec<usize>, change: Change) {
        let ids = visible.iter().map(|&i| (self.id)(&self.all[i]).clone());
        match change {
            Change::Reset(start) => {
                self.menu = None;
                self.cursor.reset(ids, start.as_ref());
            }
            Change::Refresh => self.cursor.refresh(ids),
            Change::Reorder => self.cursor.reorder(ids),
        }
        self.visible = visible;
        if self.menu.as_ref().is_some_and(|menu| !self.cursor.rows().contains(&menu.id)) {
            self.menu = None;
        }
    }

    pub(in crate::ui) fn read(&mut self, result: Result<Vec<R>, String>, change: Change, filter: impl FnOnce(&[R]) -> Vec<usize>) {
        match result {
            Ok(rows) => {
                self.read_error = None;
                self.all = rows;
                self.arrange(filter(&self.all), change);
            }
            Err(error) => {
                self.read_error = Some(error);
                self.menu = None;
            }
        }
    }

    /// Never claim that an unreadable store has no entries.
    pub fn empty<'a>(&'a self, empty: &'a str) -> Option<&'a str> {
        if self.len() != 0 {
            None
        } else if let Some(error) = &self.read_error {
            Some(error)
        } else if self.all.is_empty() {
            Some(empty)
        } else {
            Some("No matches")
        }
    }

    pub(super) fn navigate(&mut self, key: &str) -> Option<bool> {
        use crate::spotlight::chrome::PAGE;
        Some(match key {
            "up" => self.cursor.move_by(-1),
            "down" => self.cursor.move_by(1),
            "pageup" => self.cursor.page(-1, PAGE),
            "pagedown" => self.cursor.page(1, PAGE),
            _ => return None,
        })
    }

    pub(super) fn open_menu(&mut self, target: T, offers: Vec<Offer>) {
        let Some(id) = self.cursor.selected().cloned() else { return };
        self.menu = (!offers.is_empty()).then_some(Menu { id, target, offers, on: None });
    }
}

impl<T> Menu<T> {
    /// Menu arrows wrap. Result arrows always stop.
    pub(super) fn step(&mut self, down: bool) {
        let n = self.offers.len();
        self.on = Some(if down { self.on.map_or(0, |i| (i + 1) % n) } else { self.on.map_or(n - 1, |i| (i + n - 1) % n) });
    }
}

#[cfg(test)]
mod tests {
    use super::{Change::*, Model, Policy};
    use crate::spotlight::keys::tests::{commands, ids};

    type List = Model<String, ()>;

    fn rows(list: &mut List, names: &str, change: super::Change) {
        list.read(Ok(names.split_whitespace().map(String::from).collect()), change, |all| (0..all.len()).collect());
    }

    #[test]
    fn insertion_removal_and_trimming_follow_the_entry_then_its_surviving_neighbour() {
        let mut list = List::new(Policy::Stay, |id| id);
        rows(&mut list, "pin a b c d", Reset(Some("a".into())));
        assert_eq!(list.cursor.index(), Some(1));
        list.navigate("down");
        rows(&mut list, "pin new a b c d", Refresh);
        assert_eq!(list.current().unwrap(), "b");
        rows(&mut list, "pin newer new a c", Refresh);
        assert_eq!(list.current().unwrap(), "c");
        rows(&mut list, "pin newer new", Refresh);
        assert_eq!(list.current().unwrap(), "new");
        rows(&mut list, "", Refresh);
        assert!(list.current().is_none());
    }

    #[test]
    fn trimming_reconciles_visible_neighbours_instead_of_store_positions() {
        let mut list = List::new(Policy::Stay, |id| id);
        rows(&mut list, "a hidden b pinned c", Reset(None));
        list.arrange(vec![3, 0, 2, 4], Reset(None));
        list.navigate("down");
        assert_eq!(list.current().unwrap(), "a");
        let trimmed = ["new", "hidden", "pinned", "c"].map(String::from);
        list.read(Ok(trimmed.into()), Refresh, |_| vec![2, 0, 3]);
        assert_eq!(list.current().unwrap(), "c");
        assert_eq!(list.cursor.index(), Some(2));
        assert!(!list.cursor.select(&"a".into())); // A click from the previous frame.
        assert_eq!(list.current().unwrap(), "c");
    }

    #[test]
    fn an_explicit_rerank_keeps_the_untouched_result_and_a_menu_follows_its_id() {
        use crate::core::commands::{Act, Offer};
        let mut list = List::new(Policy::Follow, |id| id);
        rows(&mut list, "a b", Refresh);
        let meta = commands().find("search:pin").unwrap().meta;
        list.open_menu((), vec![Offer { meta, label: Some("Unpin".into()), act: Act::Host }]);
        rows(&mut list, "b a", Reorder);
        assert_eq!(list.current().unwrap(), "a");
        assert_eq!(list.menu.as_ref().unwrap().offers[0].label(), "Unpin");
        rows(&mut list, "b a", Reset(None));
        assert!(list.menu.is_none());
        assert_eq!(list.current().unwrap(), "b");
    }

    #[test]
    fn a_read_failure_is_neither_empty_nor_a_filter_and_keeps_the_snapshot() {
        let mut list = List::new(Policy::Stay, |id| id);
        let fail = |l: &mut List| l.read(Err("Unreadable".into()), Refresh, |_| unreachable!());
        fail(&mut list);
        assert_eq!(list.empty("Nothing here"), Some("Unreadable"));
        rows(&mut list, "a b", Refresh);
        list.navigate("down");
        fail(&mut list);
        assert_eq!(list.current().unwrap(), "b");
        assert_eq!(list.read_error.as_deref(), Some("Unreadable"));
        list.arrange(vec![], Reset(None));
        assert_eq!(list.empty("Nothing here"), Some("Unreadable"));
        rows(&mut list, "a", Refresh);
        list.arrange(vec![], Reset(None));
        assert_eq!(list.empty("Nothing here"), Some("No matches"));
        rows(&mut list, "", Refresh);
        assert_eq!(list.empty("Nothing here"), Some("Nothing here"));
        assert_eq!(list.navigate("up"), Some(false));
    }

    #[test]
    fn an_untouched_picker_follows_the_best_even_after_an_old_query_move() {
        let mut list = List::new(Policy::Follow, |id| id);
        rows(&mut list, "a b", Reset(None));
        list.navigate("down");
        rows(&mut list, "c b", Reset(None));
        rows(&mut list, "d c b", Refresh);
        assert_eq!(list.current().unwrap(), "d");
        list.navigate("down");
        list.navigate("up");
        rows(&mut list, "e d b", Refresh);
        assert_eq!(list.current().unwrap(), "d");
        rows(&mut list, "e b", Refresh);
        assert_eq!(list.current().unwrap(), "e");
        list.navigate("up");
        assert_eq!(list.current().unwrap(), "e");
        list.navigate("pagedown");
        list.navigate("down");
        assert_eq!(list.current().unwrap(), "b");
        list.navigate("pageup");
        assert_eq!(list.current().unwrap(), "e");
    }

    #[test]
    fn a_menu_uses_only_the_offers_in_order_and_closes_when_its_row_goes() {
        use crate::core::commands::{Act, Offer};
        let mut list = List::new(Policy::Stay, |id| id);
        rows(&mut list, "a b", Refresh);
        list.open_menu((), vec![]);
        assert!(list.menu.is_none());
        let registry = commands();
        let offers: Vec<_> =
            ["clipboard:pin", "clipboard:copy"].into_iter().map(|id| Offer { meta: registry.find(id).unwrap().meta, label: Some("Shown".into()), act: Act::Host }).collect();
        list.open_menu((), offers.clone());
        let menu = list.menu.as_mut().unwrap();
        assert_eq!(ids(&menu.offers), ids(&offers));
        menu.step(false);
        assert_eq!(menu.on, Some(offers.len() - 1));
        menu.step(true);
        assert_eq!(menu.on, Some(0));
        rows(&mut list, "b", Refresh);
        assert!(list.menu.is_none());
    }
}
