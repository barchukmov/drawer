//! Which row of a list is selected, which one the mouse is on, and where the
//! selection goes when the rows change. No windows and no drawing: a list
//! tells it what happened, then draws what it says.
//!
//! Rows are known by id, never by place, so a selection survives rows being
//! added, removed and reordered around it. An id is anything that can be
//! compared: the histories and Search use a string. A list over several stores
//! uses the store and its own id together, `(Collection, String)`, since two
//! stores may give the same id. There is one cursor over all of its rows, so
//! moving crosses from one store's rows to the other's. Headings between rows
//! aren't rows: they are left out here, and only matter for [`reveal`].
//!
//! There is always a selected row, unless there are no rows.
//!
//! # What the lists did before they shared this
//!
//! The settings picker is the item picker; most of its keys are the `List` of
//! `gpui-component`. The last column is the rule here. `*` marks where it
//! changes what a list does.
//!
//! | | Clipboard | Dictations | Search | Settings picker | Here |
//! |---|---|---|---|---|---|
//! | Selection is | an id | an id | a place, and a "moved" mark | a place; above 0 counts as moved | an id, and a "moved" mark * |
//! | Opening | the newest, even with pinned ones above it | the first | what it was | the first | [`reset`](Cursor::reset), told where to start; Search calls nothing |
//! | Another query | the first | the first | the first; moves made in the rows before it don't count | the first, but a move made while the old rows still show counts | the first; moves in the old rows don't count * |
//! | Another filter | the first | none | none | none | the first |
//! | Esc clears the query | stays on the entry | stays on the entry | no rows | closes the popup | up to the list: [`refresh`](Cursor::refresh) stays |
//! | Same query, new rows | stays on the entry | stays on the entry | the first until moved, then stays on the item | the same | by [`Policy`] |
//! | The selected row went | the row now at its place, or the last | the same | the first; the mark stays, so it then sticks to that one | the first; follows the best again | `Stay`: the row that came after it, or before it *. `Follow`: the first, and follows again * |
//! | Rows ordered again on request | - | - | stays on the item, moved or not | - | [`reorder`](Cursor::reorder) |
//! | From no rows to some | the newest | the first | the first | the first | the first; Clipboard can `reset` to the newest |
//! | Up, Down at an end | stop | stop | stop; Up on the first goes to recent searches | wrap around | stop, unless [`wrapping`](Cursor::wrapping) |
//! | Page Up, Page Down | 7 rows, stop | 7 rows, stop | 7 rows, stop | none | [`page`](Cursor::page), never wraps |
//! | Home, End | the query box's | the query box's | the query box's | the query box's | [`first`](Cursor::first), [`last`](Cursor::last), for a list that wants them |
//! | A key that can't move | nothing | nothing | counts as a move | nothing | counts as a move |
//! | Clicking | the place clicked | the place clicked | the place clicked | the place clicked | [`select`](Cursor::select) by id, so rows that changed since they were drawn can't be mistaken * |
//! | Mouse over a row | only looks | only looks | previews it; selection stays | only looks | [`hover`](Cursor::hover); selection stays |
//! | Hover ends | - | - | on a move, another query, closing | - | the same, and when its row goes * |
//! | Scrolls to the selection | on every change, no further than needed | the same | the same | on keys; to the top on another query | after every change, no further than needed: [`reveal`] |
//!
//! The other two popups on the same `List`, running programs and the ranking,
//! select the first row on another query. The ranking keeps the place, not the
//! row, when one is removed. Both are `Stay` lists.
//!
//! Where they differed:
//! - The plan has two policies: stay on the entry (the histories), or follow
//!   the best result until the user moves (Search, the picker).
//! - "Until the user moves" needs a mark of its own. The picker's "above 0"
//!   forgets a move back to the first row.
//! - If the row the user moved to is gone from the results, there is no choice
//!   left to respect, so the best result is followed again, as in the picker.
//! - Stopping at the ends is the default, as in three of the four. Search can't
//!   wrap, as Up on its first row means something else. The plan doesn't say
//!   whether the picker should keep wrapping, so it can.
//! - "The row now at its place" is the one that came after it, if that is all
//!   that changed. If a copy also arrived on top, it was the one before it.

use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;

/// Where the selection goes when the rows change under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// On the entry it's on, or a neighbour if that one goes.
    Stay,
    /// On the first row, the best result, until the user moves it. Then it
    /// stays on what they moved to while that's there.
    Follow,
}

#[derive(Clone, Debug)]
pub struct Cursor<Id> {
    policy: Policy,
    wraps: bool,
    /// What's shown, in order.
    rows: Vec<Id>,
    /// A place in `rows`; `None` only if there are none. The rows change only
    /// together with it, so it always means the same id.
    selected: Option<usize>,
    /// The user chose the selected row, rather than ending up on it.
    moved: bool,
    hovered: Option<Id>,
}

impl<Id: Clone + Eq + Hash> Cursor<Id> {
    pub fn new(policy: Policy) -> Self {
        Cursor { policy, wraps: false, rows: Vec::new(), selected: None, moved: false, hovered: None }
    }

    /// Up on the first row goes to the last, and Down on the last to the first.
    pub fn wrapping(mut self) -> Self {
        self.wraps = true;
        self
    }

    pub fn rows(&self) -> &[Id] {
        &self.rows
    }

    pub fn selected(&self) -> Option<&Id> {
        self.rows.get(self.selected?)
    }

    /// The selected row's place, to draw and scroll by. Not to be kept.
    pub fn index(&self) -> Option<usize> {
        self.selected
    }

    pub fn hovered(&self) -> Option<&Id> {
        self.hovered.as_ref()
    }

    /// The row to preview: the one the mouse is on, else the selected one.
    pub fn looked_at(&self) -> Option<&Id> {
        self.hovered().or(self.selected())
    }

    /// Whether the user chose the selected row. If not, and its rows are still
    /// those of the query before, Enter should wait for the right ones.
    pub fn moved(&self) -> bool {
        self.moved
    }

    // ------------------------------------------------- the rows change ----

    /// The answer to another question: the list opened, or the query or filter
    /// changed. Starts over on `start`, or on the first row.
    pub fn reset(&mut self, rows: impl IntoIterator<Item = Id>, start: Option<&Id>) {
        self.rows = rows.into_iter().collect();
        self.moved = false;
        self.hovered = None;
        let at = start.and_then(|id| self.place(id)).unwrap_or(0);
        self.selected = (!self.rows.is_empty()).then_some(at);
    }

    /// The same question, answered again: something was added or removed, or
    /// more results came in. The selection goes where the [`Policy`] says.
    pub fn refresh(&mut self, rows: impl IntoIterator<Item = Id>) {
        let keep = self.policy == Policy::Stay || self.moved;
        self.replace(rows.into_iter().collect(), keep);
    }

    /// The user had the rows ordered again (pinned one, say): stays on the
    /// selected one, even if they hadn't moved to it.
    pub fn reorder(&mut self, rows: impl IntoIterator<Item = Id>) {
        self.replace(rows.into_iter().collect(), true);
    }

    /// Another query was typed, but the rows are still those of the one before.
    /// Moves so far don't count for what comes in next, even if that's the
    /// first query again.
    pub fn follow(&mut self) {
        self.moved = false;
    }

    fn replace(&mut self, rows: Vec<Id>, keep: bool) {
        let kept = self.selected().filter(|_| keep).and_then(|id| rows.iter().position(|r| r == id));
        let at = kept.unwrap_or_else(|| {
            self.moved = false;
            match self.policy {
                Policy::Stay => self.neighbour(&rows),
                Policy::Follow => 0,
            }
        });
        self.selected = (!rows.is_empty()).then_some(at);
        self.hovered = self.hovered.take().filter(|id| rows.contains(id));
        self.rows = rows;
    }

    /// The selected row isn't in `rows`: the place there of the nearest one
    /// that came after it, else before it, else whatever is at its place.
    fn neighbour(&self, rows: &[Id]) -> usize {
        let Some(was) = self.selected else { return 0 };
        let places: HashMap<&Id, usize> = rows.iter().enumerate().rev().map(|(i, id)| (id, i)).collect();
        let (before, after) = self.rows.split_at(was);
        let near = after.iter().chain(before.iter().rev()).find_map(|id| places.get(id).copied());
        near.unwrap_or(was.min(rows.len().saturating_sub(1)))
    }

    fn place(&self, id: &Id) -> Option<usize> {
        self.rows.iter().position(|r| r == id)
    }

    // -------------------------------------------------- the user moves ----
    // Each says whether there was a row to select. One that couldn't go any
    // further still counts: the user means the row they are on.

    /// Down by `by` rows, or up if it's negative, and no further than the end.
    pub fn move_by(&mut self, by: isize) -> bool {
        let Some(at) = self.selected else { return false };
        let last = self.rows.len() - 1;
        self.choose(if self.wraps && by < 0 && at == 0 {
            last
        } else if self.wraps && by > 0 && at == last {
            0
        } else {
            at.saturating_add_signed(by).min(last)
        })
    }

    /// Down by `pages` of `rows` rows each, or up if it's negative.
    pub fn page(&mut self, pages: isize, rows: usize) -> bool {
        let Some(at) = self.selected else { return false };
        let by = pages.saturating_mul(isize::try_from(rows.max(1)).unwrap_or(isize::MAX));
        self.choose(at.saturating_add_signed(by).min(self.rows.len() - 1))
    }

    pub fn first(&mut self) -> bool {
        self.choose(0)
    }

    pub fn last(&mut self) -> bool {
        self.choose(self.rows.len().saturating_sub(1))
    }

    /// The user clicked this row or one of its buttons. If it's gone since it
    /// was drawn, nothing changes.
    pub fn select(&mut self, id: &Id) -> bool {
        self.place(id).is_some_and(|at| self.choose(at))
    }

    fn choose(&mut self, at: usize) -> bool {
        if self.rows.is_empty() {
            return false;
        }
        self.selected = Some(at);
        self.moved = true;
        self.hovered = None; // it's about the selection now
        true
    }

    /// The mouse moved onto this row, or off the rows. Only for real moves:
    /// Windows also says so when the rows change under a mouse that's still.
    /// Whether that's another row than before.
    pub fn hover(&mut self, id: Option<&Id>) -> bool {
        let id = id.filter(|id| self.rows.contains(id));
        let changed = self.hovered.as_ref() != id;
        self.hovered = id.cloned();
        changed
    }
}

// --------------------------------------------------------- scrolling ----

/// How far down to scroll so that `row` is in view, moving no further than
/// needed. `scrolled` is how far it is now, `view` the height that shows and
/// `content` the height of everything. A row taller than the view shows its top.
///
/// To show a heading along with the row under it, start `row` at the heading.
pub fn reveal(scrolled: f32, view: f32, content: f32, row: Range<f32>) -> f32 {
    let to = if row.start < scrolled || row.end - row.start > view {
        row.start
    } else if row.end > scrolled + view {
        row.end - view
    } else {
        scrolled
    };
    to.clamp(0., (content - view).max(0.))
}

/// Rows of one height, with `pad` above the first and below the last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rows {
    pub count: usize,
    pub height: f32,
    pub pad: f32,
}

impl Rows {
    /// The height of everything.
    pub fn content(&self) -> f32 {
        self.count as f32 * self.height + 2. * self.pad
    }

    /// [`reveal`] for the row at `at`. The first and last bring the padding
    /// beside them into view, so the list looks scrolled all the way.
    pub fn reveal(&self, scrolled: f32, view: f32, at: usize) -> f32 {
        let top = self.pad + at as f32 * self.height;
        let start = if at == 0 { 0. } else { top };
        let end = if at + 1 >= self.count { self.content() } else { top + self.height };
        reveal(scrolled, view, self.content(), start..end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stay(rows: &[&'static str]) -> Cursor<&'static str> {
        list(Policy::Stay, rows)
    }

    fn follow(rows: &[&'static str]) -> Cursor<&'static str> {
        list(Policy::Follow, rows)
    }

    fn list(policy: Policy, rows: &[&'static str]) -> Cursor<&'static str> {
        let mut c = Cursor::new(policy);
        c.reset(rows.iter().copied(), None);
        c
    }

    fn on(c: &Cursor<&'static str>) -> &'static str {
        c.selected().copied().unwrap_or("-")
    }

    // ------------------------------------------------- the rows change ----

    #[test]
    fn it_starts_on_the_first_row_or_where_it_is_told() {
        assert_eq!(on(&stay(&["a", "b"])), "a");
        // The newest copy, below a pinned one.
        let mut c = stay(&[]);
        c.reset(["pinned", "newest", "older"], Some(&"newest"));
        assert_eq!((on(&c), c.index(), c.moved()), ("newest", Some(1), false));
        c.reset(["a", "b"], Some(&"gone"));
        assert_eq!(on(&c), "a");
    }

    #[test]
    fn another_question_starts_over() {
        for policy in [Policy::Stay, Policy::Follow] {
            let mut c = list(policy, &["a", "b", "c"]);
            c.last();
            c.hover(Some(&"b"));
            c.reset(["b", "c"], None);
            assert_eq!((on(&c), c.moved(), c.hovered()), ("b", false, None));
        }
    }

    #[test]
    fn a_history_stays_on_the_entry() {
        let mut c = stay(&["a", "b", "c"]);
        c.refresh(["new", "a", "b", "c"]); // not moved, but it stays
        assert_eq!((on(&c), c.index()), ("a", Some(1)));
        c.select(&"b");
        c.refresh(["b", "new", "a", "c"]); // it was pinned
        assert_eq!((on(&c), c.index(), c.moved()), ("b", Some(0), true));
        c.refresh(["new", "b"]);
        assert_eq!((on(&c), c.index()), ("b", Some(1)));
    }

    #[test]
    fn a_removed_entry_leaves_the_selection_beside_it() {
        let removed = |sel: &'static str, new: &[&'static str]| {
            let mut c = stay(&["a", "b", "c", "d"]);
            c.select(&sel);
            c.refresh(new.iter().copied());
            assert!(!c.moved());
            on(&c)
        };
        assert_eq!(removed("a", &["b", "c", "d"]), "b");
        assert_eq!(removed("b", &["a", "c", "d"]), "c");
        assert_eq!(removed("d", &["a", "b", "c"]), "c");
        // Several at once: the next that's left, else the one before.
        assert_eq!(removed("b", &["a", "d"]), "d");
        assert_eq!(removed("c", &["a", "b"]), "b");
        assert_eq!(removed("d", &["a"]), "a");
        // The place it had now holds another: "a", if it went by place.
        assert_eq!(removed("b", &["new", "a", "c", "d"]), "c");
        assert_eq!(removed("b", &["d", "c", "a"]), "c");
        // Nothing is left of the old rows: whatever is at its place.
        assert_eq!(removed("b", &["x", "y", "z"]), "y");
        assert_eq!(removed("d", &["x", "y"]), "y");
        assert_eq!(removed("b", &[]), "-");
    }

    #[test]
    fn removing_one_after_another_goes_through_the_list() {
        let mut c = stay(&["a", "b", "c", "d"]);
        c.select(&"b");
        let mut seen = Vec::new();
        while let Some(&id) = c.selected() {
            seen.push(id);
            let left: Vec<_> = c.rows().iter().copied().filter(|r| *r != id).collect();
            c.refresh(left);
        }
        assert_eq!(seen, ["b", "c", "d", "a"]);
    }

    #[test]
    fn results_follow_the_best_until_the_user_moves() {
        let mut c = follow(&["a", "b"]);
        c.refresh(["best", "a", "b"]);
        assert_eq!(on(&c), "best");
        c.move_by(1);
        c.refresh(["better", "best", "b", "a"]);
        assert_eq!((on(&c), c.index()), ("a", Some(3)));
    }

    #[test]
    fn moving_back_to_the_first_result_is_a_move() {
        let mut c = follow(&["a", "b"]);
        c.move_by(1);
        c.move_by(-1);
        c.refresh(["new", "a", "b"]);
        assert_eq!(on(&c), "a");
        // Also if it couldn't go anywhere.
        let mut c = follow(&["a"]);
        c.move_by(1);
        c.refresh(["new", "a"]);
        assert_eq!(on(&c), "a");
    }

    #[test]
    fn when_the_chosen_result_goes_it_follows_the_best_again() {
        let mut c = follow(&["a", "b", "c"]);
        c.select(&"b");
        c.refresh(["a", "c"]);
        assert_eq!((on(&c), c.moved()), ("a", false));
        c.refresh(["best", "a", "c"]);
        assert_eq!(on(&c), "best");
    }

    #[test]
    fn moves_before_another_query_do_not_count() {
        let mut c = follow(&["a", "b"]);
        c.move_by(1);
        c.follow();
        assert_eq!((on(&c), c.moved()), ("b", false)); // until its results come
        c.refresh(["a", "b"]);
        assert_eq!(on(&c), "a");
    }

    #[test]
    fn ordering_again_keeps_the_row_even_if_not_moved_to() {
        let mut c = follow(&["a", "b", "c"]);
        c.reorder(["b", "c", "a"]);
        assert_eq!((on(&c), c.index(), c.moved()), ("a", Some(2), false));
        c.reorder(["b", "c"]);
        assert_eq!(on(&c), "b");
        let mut c = stay(&["a", "b", "c"]);
        c.select(&"b");
        c.reorder(["a", "c"]);
        assert_eq!(on(&c), "c");
    }

    // -------------------------------------------------- the user moves ----

    #[test]
    fn up_and_down_stop_at_the_ends() {
        let mut c = stay(&["a", "b", "c"]);
        assert!(c.move_by(-1));
        assert_eq!(on(&c), "a");
        c.move_by(1);
        assert_eq!(on(&c), "b");
        c.move_by(5);
        assert_eq!(on(&c), "c");
        c.move_by(1);
        assert_eq!(on(&c), "c");
        c.move_by(isize::MIN);
        assert_eq!(on(&c), "a");
        c.move_by(isize::MAX);
        assert_eq!(on(&c), "c");
    }

    #[test]
    fn wrapping_goes_around_from_the_ends_only() {
        let mut c = stay(&["a", "b", "c"]).wrapping();
        c.move_by(-1);
        assert_eq!(on(&c), "c");
        c.move_by(1);
        assert_eq!(on(&c), "a");
        c.move_by(0);
        assert_eq!(on(&c), "a");
        c.move_by(1);
        c.move_by(5); // stops at the end first
        assert_eq!(on(&c), "c");
        c.page(1, 7);
        assert_eq!(on(&c), "c");
        c.first();
        c.page(-1, 7);
        assert_eq!(on(&c), "a");
        let mut one = stay(&["a"]).wrapping();
        assert!(one.move_by(1) && one.move_by(-1));
        assert_eq!(on(&one), "a");
    }

    #[test]
    fn pages_and_ends() {
        let mut c = Cursor::new(Policy::Stay);
        c.reset(0..20, None);
        let mut at = |go: &dyn Fn(&mut Cursor<i32>) -> bool| {
            assert!(go(&mut c));
            c.index().unwrap()
        };
        assert_eq!(at(&|c| c.page(1, 7)), 7);
        assert_eq!(at(&|c| c.page(1, 7)), 14);
        assert_eq!(at(&|c| c.page(1, 7)), 19);
        assert_eq!(at(&|c| c.page(-1, 7)), 12);
        assert_eq!(at(&|c| c.page(-2, 7)), 0);
        assert_eq!(at(&|c| c.last()), 19);
        assert_eq!(at(&|c| c.first()), 0);
        assert_eq!(at(&|c| c.page(1, 0)), 1); // a view too small for a row
        assert_eq!(at(&|c| c.page(isize::MAX, usize::MAX)), 19);
        assert_eq!(at(&|c| c.page(isize::MIN, usize::MAX)), 0);
    }

    #[test]
    fn an_empty_list_has_nothing_selected() {
        for policy in [Policy::Stay, Policy::Follow] {
            let mut c = list(policy, &[]);
            assert!(!c.move_by(1) && !c.move_by(-1) && !c.page(1, 7) && !c.first() && !c.last() && !c.select(&"a") && !c.hover(Some(&"a")));
            assert_eq!((c.selected(), c.index(), c.looked_at(), c.moved()), (None, None, None, false));
            c.refresh([]);
            c.reorder([]);
            assert_eq!(c.selected(), None);
            // The first row to come is selected, not skipped by a later Down.
            c.refresh(["a", "b"]);
            assert_eq!(on(&c), "a");
            c.move_by(1);
            c.refresh([]);
            assert_eq!((c.selected(), c.moved()), (None, false));
            c.refresh(["a", "b"]);
            assert_eq!(on(&c), "a");
        }
    }

    #[test]
    fn clicking_a_row_that_is_gone_does_nothing() {
        let mut c = follow(&["a", "b"]);
        assert!(!c.select(&"gone"));
        assert_eq!((on(&c), c.moved()), ("a", false));
        assert!(c.select(&"b"));
        assert_eq!((on(&c), c.moved()), ("b", true));
    }

    #[test]
    fn a_repeated_id_does_not_trap_the_keys() {
        let mut c = stay(&["a", "b", "a", "c"]);
        c.move_by(1);
        c.move_by(1);
        assert_eq!(c.index(), Some(2));
        c.move_by(1);
        assert_eq!(on(&c), "c");
    }

    // ----------------------------------------------------------- hover ----

    #[test]
    fn hovering_looks_without_selecting() {
        let mut c = follow(&["a", "b", "c"]);
        assert!(c.hover(Some(&"c")));
        assert!(!c.hover(Some(&"c")));
        assert_eq!((on(&c), c.looked_at(), c.moved()), ("a", Some(&"c"), false));
        // So it still follows the best, and the mouse is still on its row.
        c.refresh(["best", "a", "b", "c"]);
        assert_eq!((on(&c), c.hovered()), ("best", Some(&"c")));
        c.reorder(["c", "best"]);
        assert_eq!((on(&c), c.hovered()), ("best", Some(&"c")));
        assert!(c.hover(None));
        assert_eq!(c.looked_at(), Some(&"best"));
        assert!(!c.hover(Some(&"gone")));
    }

    #[test]
    fn hover_ends_when_the_keys_move_or_its_row_goes() {
        let mut c = follow(&["a", "b", "c"]);
        c.hover(Some(&"c"));
        c.move_by(1);
        assert_eq!((c.hovered(), c.looked_at()), (None, Some(&"b")));
        c.hover(Some(&"c"));
        c.refresh(["a", "b"]);
        assert_eq!(c.looked_at(), Some(&"b"));
        c.refresh(["a", "b", "c"]); // back, but the mouse didn't move
        assert_eq!(c.hovered(), None);
    }

    // -------------------------------------------------- several stores ----

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Store {
        Clipboard,
        Dictation,
    }
    use Store::*;

    #[test]
    fn rows_of_two_stores_with_the_same_id_are_told_apart() {
        let mut c = Cursor::new(Policy::Stay);
        c.reset([(Clipboard, "1"), (Dictation, "1"), (Clipboard, "2")], None);
        c.move_by(1);
        assert_eq!(c.selected(), Some(&(Dictation, "1")));
        // The copy with that id goes; the dictation doesn't.
        c.refresh([(Dictation, "1"), (Clipboard, "2")]);
        assert_eq!((c.selected(), c.index()), (Some(&(Dictation, "1")), Some(0)));
        // The dictation goes: a neighbour from the other store.
        c.refresh([(Clipboard, "1"), (Clipboard, "2")]);
        assert_eq!(c.selected(), Some(&(Clipboard, "2")));
    }

    #[test]
    fn one_store_changing_leaves_a_selection_in_the_other() {
        let mut c = Cursor::new(Policy::Stay);
        c.reset([(Clipboard, "1"), (Dictation, "1"), (Clipboard, "2")], None);
        c.select(&(Clipboard, "2"));
        c.refresh([(Dictation, "3"), (Clipboard, "1"), (Dictation, "2"), (Clipboard, "2")]);
        assert_eq!((c.selected(), c.index()), (Some(&(Clipboard, "2")), Some(3)));
        c.reset([(Dictation, "3"), (Dictation, "2")], None); // only dictations
        assert_eq!(c.selected(), Some(&(Dictation, "3")));
    }

    // ------------------------------------------------------- scrolling ----

    #[test]
    fn it_scrolls_no_further_than_needed() {
        // Ten rows of 10, four of which show.
        let to = |scrolled: f32, at: f32| reveal(scrolled, 40., 100., at * 10.0..(at + 1.) * 10.);
        assert_eq!(to(20., 3.), 20.); // in view
        assert_eq!(to(20., 2.), 20.); // just
        assert_eq!(to(20., 5.), 20.);
        assert_eq!(to(20., 6.), 30.); // below
        assert_eq!(to(20., 1.), 10.); // above
        assert_eq!(to(25., 2.), 20.); // cut off
        assert_eq!(to(0., 9.), 60.);
        assert_eq!(to(60., 0.), 0.);
    }

    #[test]
    fn it_never_scrolls_past_the_content() {
        assert_eq!(reveal(60., 40., 50., 40.0..50.), 10.); // rows were removed
        assert_eq!(reveal(30., 40., 20., 10.0..20.), 0.); // everything fits
        assert_eq!(reveal(-5., 40., 100., 0.0..10.), 0.);
        assert_eq!(reveal(0., 40., 0., 0.0..0.), 0.);
    }

    #[test]
    fn a_row_taller_than_the_view_shows_its_top() {
        assert_eq!(reveal(0., 40., 200., 50.0..120.), 50.);
        assert_eq!(reveal(90., 40., 200., 50.0..120.), 50.);
        assert_eq!(reveal(0., 0., 200., 50.0..60.), 50.); // not laid out yet
    }

    #[test]
    fn the_first_and_last_rows_show_the_padding() {
        let rows = Rows { count: 20, height: 48., pad: 6. };
        assert_eq!(rows.content(), 972.);
        assert_eq!(rows.reveal(100., 396., 0), 0.);
        assert_eq!(rows.reveal(0., 396., 19), 576.);
        assert_eq!(rows.reveal(0., 396., 7), 0.);
        assert_eq!(rows.reveal(0., 396., 8), 42.);
        assert_eq!(rows.reveal(300., 396., 1), 54.);
        assert_eq!(Rows { count: 1, ..rows }.reveal(50., 396., 0), 0.);
        assert_eq!(Rows { count: 0, ..rows }.reveal(50., 396., 0), 0.);
    }

    // ------------------------------------------------------ everything ----

    /// Any sequence of events, against what must always hold.
    #[test]
    fn whatever_happens_the_selection_is_a_row() {
        let mut seed = 7u64;
        let mut random = move |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for policy in [Policy::Stay, Policy::Follow] {
            let mut c = Cursor::new(policy);
            for _ in 0..20_000 {
                let mut rows: Vec<u64> = (0..random(9)).map(|_| random(12)).collect();
                rows.sort_by_key(|r| r * 7 % 12);
                rows.dedup();
                let (id, was, moved) = (random(12), c.selected().copied(), c.moved());
                match random(10) {
                    0 => {
                        c.reset(rows, Some(&id));
                        assert!(!c.moved() && c.hovered().is_none());
                    }
                    1 | 2 => {
                        c.refresh(rows.clone());
                        match was.filter(|id| rows.contains(id)) {
                            Some(id) if policy == Policy::Stay || moved => assert_eq!((c.selected(), c.moved()), (Some(&id), moved)),
                            _ if policy == Policy::Follow => assert_eq!((c.selected(), c.moved()), (rows.first(), false)),
                            _ => assert!(!c.moved()),
                        }
                    }
                    3 => {
                        c.reorder(rows.clone());
                        if let Some(id) = was.filter(|id| rows.contains(id)) {
                            assert_eq!((c.selected(), c.moved()), (Some(&id), moved));
                        }
                    }
                    4 => {
                        c.hover(Some(&id));
                        assert_eq!((c.selected().copied(), c.moved()), (was, moved));
                    }
                    5 => assert_eq!(c.select(&id), c.rows().contains(&id)),
                    6 => assert_eq!(c.page(random(5) as isize - 2, 7), was.is_some()),
                    7 => c.follow(),
                    _ => assert_eq!(c.move_by(random(7) as isize - 3), was.is_some()),
                }
                assert_eq!(c.selected().is_none(), c.rows().is_empty());
                assert_eq!(c.index().and_then(|i| c.rows().get(i)), c.selected());
                assert!(c.hovered().is_none_or(|h| c.rows().contains(h)));
                assert!(!c.moved() || c.selected().is_some());
            }
        }
    }
}
