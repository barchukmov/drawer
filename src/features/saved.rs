//! The saved items, for the rest of Drawer: the thread that changes them, for
//! the windows' process, and what binds them to pins, nicknames and shortcuts.
//!
//! What points at an item has its id, so nothing has to follow when it gets
//! another name or other content. When it's removed, what pointed at it stays
//! and says that it's gone, as with a file.

use crate::base::gate;
use crate::base::refs::SAVED;
use crate::clipboard::store::Copied;
use crate::collections::{Change, Outcome, Policy as _, Refusal, Reply, Worker};
use crate::core::content::file_name;
use crate::core::refs::ItemRef;
use crate::saved_texts::store::{self, Name, Saved, SavedId, SavedItem, Store, What};
use crate::saved_texts::{self, Now};
use crate::spotlight::bias::{self, Bias};
use crate::spotlight::names::{Edit, NameError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Whoever changes them, in order. A list that couldn't be opened is tried again
/// at the next change: nobody begins one, so it can only be the one there was.
struct Editor(Mutex<Option<Open>>);

struct Open {
    worker: Worker<Saved>,
    /// None once it's known that it is.
    opened: Option<Receiver<Outcome<()>>>,
}

static EDITOR: Editor = Editor(Mutex::new(None));

impl Editor {
    fn worker(&self, dir: impl FnOnce() -> PathBuf) -> Result<Worker<Saved>, Refusal> {
        let mut open = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(o) = open.as_mut() {
            match o.opened.as_ref().map(Receiver::try_recv) {
                None | Some(Err(TryRecvError::Empty)) => {}
                Some(Ok(Outcome::Refused(_)) | Err(TryRecvError::Disconnected)) => *open = None,
                Some(Ok(_)) => o.opened = None,
            }
        }
        if let Some(o) = open.as_ref() {
            return Ok(o.worker.clone());
        }
        // Who asks for a change hears of it, and nobody else changes them.
        let (worker, opened) = Worker::start(dir(), Saved, || {})?;
        *open = Some(Open { worker: worker.clone(), opened: Some(opened.into_receiver()) });
        Ok(worker)
    }

    fn change<T: Send + 'static>(&self, dir: impl FnOnce() -> PathBuf, f: impl FnOnce(&mut Store) -> Result<T, Refusal> + Send + 'static) -> Asked<T> {
        Asked(self.worker(dir).map(|w| {
            w.change(move |s| {
                let result = f(s);
                // Also after a change that failed: some of it may be saved.
                let turn = TURN.fetch_add(1, Ordering::SeqCst) + 1;
                Change::none((result, Listed { items: s.entries().to_vec(), turn }))
            })
        }))
    }
}

/// How many changes there were.
static TURN: AtomicU64 = AtomicU64::new(0);

/// All items, as of a change. Results may be heard out of order: the higher
/// `turn` is the newer.
#[derive(Clone)]
pub struct Listed {
    pub items: Vec<SavedItem>,
    pub turn: u64,
}

/// A change that will be made when it's its turn, also if nobody waits for it.
pub struct Asked<T>(Result<Reply<(Result<T, Refusal>, Listed)>, Refusal>);

/// Asks for a change. It never waits, so any thread may; they're made one after
/// the other, in the order they were asked for.
pub fn change<T: Send + 'static>(f: impl FnOnce(&mut Store) -> Result<T, Refusal> + Send + 'static) -> Asked<T> {
    EDITOR.change(saved_texts::dir, f)
}

impl<T> Asked<T> {
    /// How it went, with why not in words for the user, and the items after it
    /// if that's all of them. Not for a thread with windows.
    pub fn wait(self) -> (Result<T, String>, Option<Listed>) {
        let (result, listed) = match self.0.map(|reply| reply.wait().whole()) {
            Ok(Ok((result, listed))) => (result, Some(listed)),
            Ok(Err(why)) | Err(why) => (Err(why), None),
        };
        // Until they're moved, the list hasn't all there is to show, if there is
        // one at all: that's why, then.
        let closed = gate::closed();
        if result.is_err() {
            crate::log!("a change of the saved items was refused");
        }
        let listed = listed.filter(|_| closed.is_none());
        (result.map_err(|why| closed.unwrap_or_else(|| Saved::says(&why))), listed)
    }
}

/// Before the process ends: waits for the changes asked for, but not forever.
pub fn finish() {
    let worker = EDITOR.0.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|o| o.worker.clone());
    if let Some(worker) = worker {
        let _ = worker.read(|_| Ok(())).into_receiver().recv_timeout(Duration::from_secs(3));
    }
}

/// The items to show, and since which change. Reads files.
pub fn look() -> (Result<Now, String>, u64) {
    let turn = TURN.load(Ordering::SeqCst);
    (saved_texts::now(), turn)
}

// ------------------------------------------------------------ a row ----

/// What a row of Settings is typed for. The thread that saves it knows first
/// whether it's an item yet, so that one letter after another makes only one.
#[derive(Clone, Default)]
pub struct Row {
    id: Arc<Mutex<Option<SavedId>>>,
    /// Of what's typed, the last: those before it needn't be saved.
    last: Arc<AtomicU64>,
}

/// How a row stands after its turn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stands {
    /// None: it isn't an item, or not any more.
    pub item: Option<(SavedId, String)>,
    /// Why it hasn't the name that was typed.
    pub bad_name: Option<String>,
}

/// One time something was typed, for [`Row::is_last`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn(u64);

impl Row {
    pub fn of(id: Option<SavedId>) -> Row {
        Row { id: Arc::new(Mutex::new(id)), last: Arc::default() }
    }

    /// Whether nothing was ever typed.
    pub fn is_untouched(&self) -> bool {
        self.last.load(Ordering::SeqCst) == 0
    }

    /// Whether nothing was typed since.
    pub fn is_last(&self, turn: Turn) -> bool {
        self.last.load(Ordering::SeqCst) == turn.0
    }

    /// All that's in the row's boxes, for [`change`]: gives the item its text and
    /// its name, or makes it one once it has both. None: something newer was
    /// typed, and will be saved instead.
    pub fn typed(&self, name: String, text: String) -> (Turn, impl FnOnce(&mut Store) -> Result<Option<Stands>, Refusal> + Send + 'static) {
        let turn = Turn(self.last.fetch_add(1, Ordering::SeqCst) + 1);
        let row = self.clone();
        let save = move |s: &mut Store| {
            if !row.is_last(turn) {
                return Ok(None);
            }
            row.save(s, &name, &text).map(Some)
        };
        (turn, save)
    }

    fn save(&self, s: &mut Store, typed: &str, text: &str) -> Result<Stands, Refusal> {
        let mut own = self.id.lock().unwrap_or_else(|p| p.into_inner());
        let Some(id) = own.clone() else {
            let name = match store::check(s.entries(), typed, None) {
                Ok(name) if !text.is_empty() => name,
                other => return Ok(Stands { item: None, bad_name: other.err() }),
            };
            let id = s.save(Name::Typed(name.clone()), What::Text(text.into())).outcome.whole()?;
            *own = Some(id.clone());
            return Ok(Stands { item: Some((id, name)), bad_name: None });
        };
        let Some(now) = s.get(id.as_str()).cloned() else { return Ok(Stands::default()) }; // just removed
        // The same text keeps its formatting, and what it was saved with around it.
        if now.whole().is_none() && now.text.0.trim() != text {
            s.set_text(&id, text).outcome.whole()?;
        }
        if typed == now.name {
            return Ok(Stands { item: Some((id, now.name)), bad_name: None });
        }
        match store::check(s.entries(), typed, Some(&id)) {
            Ok(name) => {
                let name = s.rename(&id, &name).outcome.whole()?;
                Ok(Stands { item: Some((id, name)), bad_name: None })
            }
            Err(why) => Ok(Stands { item: Some((id, now.name)), bad_name: Some(why) }),
        }
    }

    /// An image or files for the row, for [`change`]: under the name typed, else
    /// one of their own. None: it holds something by now.
    pub fn filled(&self, typed: String, new: Copied) -> impl FnOnce(&mut Store) -> Result<Option<(SavedId, String)>, Refusal> + Send + 'static {
        let row = self.clone();
        move |s| {
            let mut own = row.id.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(id) = own.clone() {
                let now = s.get(id.as_str()).ok_or(Refusal::Missing)?;
                if now.is_set() {
                    return Ok(None);
                }
                let name = now.name.clone();
                s.replace(&id, What::Copied(new)).outcome.whole()?;
                return Ok(Some((id, name)));
            }
            let name = match store::check(s.entries(), &typed, None) {
                Ok(name) => Name::Typed(name),
                Err(_) => Name::Like(own_name(&new)),
            };
            let id = s.save(name, What::Copied(new)).outcome.whole()?;
            *own = Some(id.clone());
            let name = s.get(id.as_str()).map(|t| t.name.clone()).unwrap_or_default();
            Ok(Some((id, name)))
        }
    }
}

/// What to call an image or files until the user does.
fn own_name(new: &Copied) -> String {
    match new {
        Copied::Files(files) => {
            let first = files.first().map_or("", |f| file_name(f));
            if files.len() > 1 { format!("{first} and {} more", files.len() - 1) } else { first.into() }
        }
        Copied::Image { .. } => "Image".into(),
        Copied::Text { .. } => String::new(),
    }
}

// ------------------------------------------------- what points at one ----

/// The bias list with the saved items as they're called now: it has the names
/// from when something was said of them. Only to show and to match, not to save.
pub fn titled(b: &Bias, now: &Now) -> Bias {
    b.titled(|item| (item.source == SAVED).then(|| now.of_ref(&item.id).map(SavedItem::item_ref)).flatten())
}

/// Whether the item is still there. A new pin or nickname for a saved item that
/// was removed would be nobody's; if that can't be told, it's refused too.
/// `now`: the saved items, as they are now.
pub fn still_there(item: &ItemRef, now: impl FnOnce() -> Result<Now, String>) -> Result<(), String> {
    if item.source != SAVED || now()?.of_ref(&item.id).is_some() {
        return Ok(());
    }
    Err(format!("{} was removed. Search again.", item.title))
}

/// Gives the item a new nickname (`edit`), if it's still there.
pub fn name_in_file(item: &ItemRef, edit: Edit) -> Result<(), NameError> {
    bias::try_update(|b| {
        still_there(item, saved_texts::now)?;
        edit(b)
    })
}

/// The files a search item stands for, if it's a saved image or files.
pub fn files(id: &str) -> Vec<PathBuf> {
    saved_texts::now().ok().and_then(|now| now.of_ref(id).map(|t| t.content().files())).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::store::tests::picture_of;
    use crate::core::registry::Registry;
    use crate::settings::{Hotkey, OffRule, Settings};
    use crate::spotlight::bias::tests::Fixture;
    use crate::spotlight::rank::{Ranker as _, Relevance};
    use crate::spotlight::source::Source as _;
    use crate::spotlight::sources::texts::Texts;
    use crate::spotlight::{history, names};
    use saved_texts::store::tests::{formatted, temp, Temp};
    use std::fs;

    fn png() -> Copied {
        picture_of(include_bytes!("../../assets/logo.png"))
    }

    /// One item, `mail`, and what the user can have for it.
    struct World {
        _dir: Temp,
        store: Store,
        id: SavedId,
    }

    impl World {
        fn new(name: &str) -> World {
            let (dir, mut store) = temp(&format!("feature-{name}"));
            let id = store.save(Name::Typed("mail".into()), What::Text("x".into())).outcome.whole().unwrap();
            World { _dir: dir, store, id }
        }

        /// The item as it was, for what points at it.
        fn item(&self) -> ItemRef {
            self.store.get(self.id.as_str()).unwrap().item_ref()
        }

        fn rename(&mut self, to: &str) {
            self.store.rename(&self.id, to).outcome.whole().unwrap();
        }

        fn now(&self) -> Now {
            Now::listed(self.store.entries().to_vec())
        }

        fn names(&self) -> Vec<&str> {
            self.store.entries().iter().map(|t| t.name.as_str()).collect()
        }

        /// What's typed in a row's boxes, and saved when it's its turn.
        fn types(&mut self, row: &Row, name: &str, text: &str) -> Stands {
            row.typed(name.into(), text.into()).1(&mut self.store).unwrap().unwrap()
        }
    }

    // What the user has for an item stays the item's when it's renamed.

    #[test]
    fn a_rename_keeps_the_shortcut() {
        let mut w = World::new("shortcut");
        let mut s = Settings::default();
        s.bind(Hotkey { mods: 3, vk: 120 }, w.item()).unwrap();
        s.shortcuts_off.push(OffRule { exe: "game.exe".into(), item: w.item().id });
        w.rename("post");
        let bound = s.bindings.iter().find(|b| b.hotkey.vk == 120).unwrap();
        assert!(crate::settings::is_off(&s.shortcuts_off, "game.exe", &w.item().id));
        // As the tray opens it.
        let commands = Registry::default();
        let found = Texts::new(Ok(w.now()), &commands).resolve(&bound.item.id).unwrap();
        assert_eq!((found.title.as_str(), &found.id), ("post", &bound.item.id));
        // Another item of the old name isn't it.
        w.store.save(Name::Typed("mail".into()), What::Text("y".into())).outcome.whole().unwrap();
        assert_eq!(w.now().of_ref(&bound.item.id).unwrap().name, "post");
    }

    #[test]
    fn a_rename_keeps_the_nicknames() {
        let (mut w, dir) = (World::new("nick"), Fixture::new("feature-nick"));
        dir.try_update(|b| names::add_in(b, &w.item(), "m")).unwrap();
        let before = dir.bytes();
        w.rename("post");
        let b = titled(&dir.load(), &w.now());
        assert_eq!(b.nicks_of(&w.item().id).collect::<Vec<_>>(), ["m"]);
        assert_eq!(b.wanted("m"), [w.item()]);
        assert!(w.item().title == "post" && dir.bytes() == before); // nothing had to be written
    }

    #[test]
    fn a_rename_keeps_the_pin_also_one_made_meanwhile() {
        let (mut w, dir) = (World::new("pin"), Fixture::new("feature-pin"));
        let shown = w.item();
        let pin = |now: Now, on| {
            dir.try_update::<String>(|b| {
                still_there(&shown, || Ok(now))?;
                b.set_pinned(shown.clone(), on);
                Ok(())
            })
        };
        pin(w.now(), true).unwrap();
        w.rename("post");
        assert_eq!(titled(&dir.load(), &w.now()).pinned, [w.item()]);
        // The bar still shows the old name when it's unpinned, and pinned again.
        pin(w.now(), false).unwrap();
        assert!(dir.load().pinned.is_empty());
        pin(w.now(), true).unwrap();
        assert_eq!(titled(&dir.load(), &w.now()).pinned, [w.item()]);
        // The old name is free for another, which isn't pinned.
        let other = w.store.save(Name::Typed("mail".into()), What::Text("y".into())).outcome.whole().unwrap();
        assert_eq!(dir.load().pin_index(&other.to_ref()), None);
    }

    #[test]
    fn a_rename_keeps_the_rank() {
        let mut w = World::new("rank");
        w.rename("post b");
        w.store.save(Name::Typed("post a".into()), What::Text("y".into())).outcome.whole().unwrap();
        w.store.move_to(&w.id, 1).outcome.whole().unwrap();
        let first = |w: &World| {
            let commands = Registry::default();
            let texts = Texts::new(Ok(w.now()), &commands);
            let mut items = w.store.entries().iter().map(|t| texts.resolve(&t.id.to_ref()).unwrap()).collect();
            Relevance.rank("post", &mut items);
            items[0].id.clone()
        };
        assert_ne!(first(&w), w.item().id);
        history::record("post", &w.item().id);
        assert_eq!(first(&w), w.item().id);
        w.rename("post c");
        assert_eq!((first(&w), history::picks("post", &w.item().id)), (w.item().id, (1, 1)));
        history::reset(&w.item().id).unwrap();
        let file = std::env::current_exe().unwrap().with_file_name("drawer-history.tsv");
        let _ = (fs::remove_file(file.with_extension("lock")), fs::remove_file(file));
    }

    /// As with a file that was deleted: the user can take them away, and they
    /// never become another item's.
    #[test]
    fn what_points_at_a_removed_item_stays_and_leads_nowhere() {
        let (mut w, dir) = (World::new("removed"), Fixture::new("feature-removed"));
        let gone = w.item();
        dir.try_update::<String>(|b| {
            b.set_pinned(gone.clone(), true);
            names::add_in(b, &gone, "m").map_err(|e| e.to_string())
        })
        .unwrap();
        w.store.remove(w.id.as_str()).outcome.whole().unwrap();
        w.store.save(Name::Typed("mail".into()), What::Text("another".into())).outcome.whole().unwrap();
        let (b, now) = (dir.load(), w.now());
        assert!(now.of_ref(&gone.id).is_none());
        assert!(titled(&b, &now) == b && b.pinned == [gone.clone()] && b.nicks[0].item == gone);
        assert_eq!(still_there(&gone, || Ok(now)), Err("mail was removed. Search again.".into()));
        dir.try_update::<String>(|b| {
            b.set_pinned(gone.clone(), false);
            Ok(names::remove_in(b, &gone, "m"))
        })
        .unwrap();
        assert!(dir.load().pinned.is_empty() && dir.load().nicks.is_empty());
    }

    // ---------------------------------------------------------- a row ----

    #[test]
    fn one_row_makes_one_item_however_fast_it_is_typed() {
        let mut w = World::new("typed");
        let row = Row::default();
        assert_eq!(w.types(&row, "no", ""), Stands::default());
        assert_eq!(w.types(&row, "", "a").bad_name.unwrap(), "A saved item needs a name.");
        // All asked for before the first is saved: only the last counts.
        let [(first, a), (_, b), (last, c)] = ["n", "no", "not"].map(|name| row.typed(name.into(), "a".into()));
        assert!(!row.is_last(first) && row.is_last(last));
        assert!(a(&mut w.store).unwrap().is_none() && b(&mut w.store).unwrap().is_none());
        let id = c(&mut w.store).unwrap().unwrap().item.unwrap().0;
        assert_eq!(w.names(), ["mail", "not"]);
        // From here on it's that one.
        assert_eq!(w.types(&row, " note ", "a\nb").item, Some((id.clone(), "note".into())));
        assert_eq!((w.names(), w.store.get(id.as_str()).unwrap().text.0.as_str()), (vec!["mail", "note"], "a\nb"));
        // Another's name on the way: the text is saved, and it keeps its own.
        let stands = w.types(&row, "MAIL", "c");
        assert_eq!(stands, Stands { item: Some((id.clone(), "note".into())), bad_name: Some("A saved item already has that name.".into()) });
        assert_eq!(w.store.get(id.as_str()).unwrap().text.0, "c");
        assert_eq!(w.types(&row, "mail2", "").item, Some((id.clone(), "mail2".into())));
        assert!(!w.store.get(id.as_str()).unwrap().is_set()); // emptied, not removed
        // Removed, and a last letter after it: it doesn't come back.
        w.store.remove(id.as_str()).outcome.whole().unwrap();
        assert_eq!(w.types(&row, "mail3", "c"), Stands::default());
        assert_eq!(w.names(), ["mail"]);
    }

    #[test]
    fn a_name_typed_leaves_the_content_as_it_is() {
        let mut w = World::new("content");
        for new in [formatted("Best,\r\nBar"), png()] {
            let id = w.store.save(Name::Like("it".into()), What::Copied(new)).outcome.whole().unwrap();
            let before = w.store.get(id.as_str()).unwrap().clone();
            // What the box has of an image is nothing.
            let text = before.text.0.trim().to_string();
            let row = Row::of(Some(id.clone()));
            assert!(before.copy.is_some() && w.types(&row, "it2", &text).item == Some((id.clone(), "it2".into())));
            assert!(w.store.get(id.as_str()).unwrap().copy == before.copy);
            w.store.remove(id.as_str()).outcome.whole().unwrap();
        }
    }

    #[test]
    fn an_image_goes_where_there_is_nothing_yet() {
        let mut w = World::new("filled");
        w.store.save(Name::Typed("Image".into()), What::Text("x".into())).outcome.whole().unwrap();
        let files = || Copied::Files(vec![r"C:\a\x.txt".into(), r"C:\b".into()]);
        for (typed, new, name) in [("", png(), "Image 2"), ("mail", files(), "x.txt and 1 more"), ("logo", png(), "logo")] {
            let row = Row::default();
            let (id, given) = row.filled(typed.into(), new)(&mut w.store).unwrap().unwrap();
            assert_eq!(given, name);
            // Its row goes on with it, and nothing goes over it.
            assert_eq!(row.filled(String::new(), files())(&mut w.store).unwrap(), None);
            assert_eq!(w.types(&row, &given, "").item, Some((id.clone(), given)));
            assert!(w.store.get(id.as_str()).unwrap().whole().is_some());
        }
        let row = Row::of(Some(w.id.clone()));
        assert_eq!(row.filled(String::new(), png())(&mut w.store).unwrap(), None);
        w.types(&row, "mail", "");
        assert_eq!(row.filled("other".into(), png())(&mut w.store).unwrap(), Some((w.id.clone(), "mail".into())));
        assert!(w.store.get(w.id.as_str()).unwrap().whole().is_some());
        w.store.remove(w.id.as_str()).outcome.whole().unwrap();
        assert!(row.filled("mail".into(), png())(&mut w.store).is_err());
    }

    // ---------------------------------------------------- the changes ----

    #[test]
    fn a_list_that_could_not_be_opened_is_tried_again() {
        let editor = Editor(Mutex::new(None));
        let (dir, store) = temp("feature-editor");
        let (list, away) = (dir.0.join("items.jsonl"), dir.0.join("away"));
        drop(store);
        let add = |name: &str| {
            let name = name.to_string();
            editor.change(|| dir.0.clone(), move |s| s.save(Name::Typed(name), What::Text("x".into())).outcome.whole())
        };
        fs::rename(&list, &away).unwrap();
        let (result, listed) = add("a").wait();
        assert!(result.is_err() && listed.is_none() && !list.exists()); // never begun anew
        fs::rename(&away, &list).unwrap();
        // In the order they're asked for, also if nobody waits for the first.
        drop(add("a"));
        let (b, taken) = (add("b"), add("A"));
        let (result, listed) = b.wait();
        let first = listed.unwrap();
        assert_eq!(first.items.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(result.unwrap(), first.items[1].id);
        // Refused: with what there is all the same.
        let (result, listed) = taken.wait();
        assert_eq!(result.unwrap_err(), "A saved item already has that name.");
        let second = listed.unwrap();
        assert!(second.items == first.items && second.turn > first.turn);
    }
}
