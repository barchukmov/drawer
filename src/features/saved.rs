//! The saved items, for the rest of Drawer: the thread that changes them, for
//! the windows' process, and what binds them to pins, nicknames and shortcuts.
//!
//! What points at an item has its id, so nothing has to follow when it gets
//! another name or other content. When it's removed, what pointed at it stays
//! and says that it's gone, as with a file.

pub mod search;

use crate::base::gate;
use crate::base::refs::SAVED;
use crate::clipboard::store::Copied;
use crate::collections::{Change, Outcome, Policy as _, Refusal, Reply, Worker};
use crate::core::content::file_name;
use crate::core::refs::ItemRef;
use crate::core::registry::{self, Registry};
use crate::saved_texts::store::{self, Name, Saved, SavedId, SavedItem, Store, What};
use crate::saved_texts::{self, Now};
use crate::spotlight::bias::{self, Bias};
use crate::spotlight::names::{self, Edit, NameError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Whoever changes them, in order. A list that couldn't be opened is tried again
/// at the next change: nobody begins one, so it can only be the one there was.
struct Editor {
    open: Mutex<Option<Open>>,
    /// The rows with something typed that may not be saved yet. They're here so
    /// that it outlives the window it was typed in.
    rows: Mutex<Vec<Row>>,
}

struct Open {
    worker: Worker<Saved>,
    /// None once it's known that it is.
    opened: Option<Receiver<Outcome<()>>>,
}

static EDITOR: Editor = Editor::new();

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Editor {
    const fn new() -> Editor {
        Editor { open: Mutex::new(None), rows: Mutex::new(Vec::new()) }
    }

    fn worker(&self, dir: impl FnOnce() -> PathBuf) -> Result<Worker<Saved>, Refusal> {
        let mut open = lock(&self.open);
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

    fn typed(&self, dir: impl FnOnce() -> PathBuf, row: &Row, name: String, text: String) -> RowAsked {
        let mut rows = lock(&self.rows);
        if !rows.iter().any(|r| r.is(row)) {
            rows.push(row.clone());
        }
        drop(rows);
        let (turn, save) = row.typed(name, text);
        RowAsked { row: row.clone(), turn, asked: self.change(dir, save) }
    }

    /// Asks again for what these rows have that isn't saved.
    fn again(&self, dir: impl Fn() -> PathBuf, which: impl Fn(&Row) -> bool) -> Vec<RowAsked> {
        let rows: Vec<Row> = lock(&self.rows).iter().filter(|r| which(r)).cloned().collect();
        let ask = |row: Row| {
            let (turn, save) = row.last_typed();
            RowAsked { row, turn, asked: self.change(&dir, save) }
        };
        rows.into_iter().map(ask).collect()
    }

    fn kept(&self, key: u64) -> Option<(Row, String, String)> {
        let row = lock(&self.rows).iter().find(|r| r.key == key).cloned()?;
        let Typed { name, text } = lock(&row.seen).typed.clone()?;
        Some((row, name, text))
    }

    fn settle(&self) {
        lock(&self.rows).retain(Row::is_due);
    }

    fn finish(&self, dir: impl Fn() -> PathBuf, limit: Duration) {
        drop(self.again(dir, Row::is_due));
        let worker = lock(&self.open).as_ref().map(|o| o.worker.clone());
        if let Some(worker) = worker {
            let _ = worker.read(|_| Ok(())).into_receiver().recv_timeout(limit);
        }
        let lost = lock(&self.rows).iter().filter(|r| r.is_due()).count();
        if lost > 0 {
            crate::log!("{lost} saved items could not be saved before the end");
        }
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

/// Before the process ends: asks once more for what couldn't be saved, and waits
/// for all that was asked for, but not forever.
pub fn finish() {
    EDITOR.finish(saved_texts::dir, Duration::from_secs(3));
}

/// The items to show, and since which change. Reads files.
pub fn look() -> (Result<Now, String>, u64) {
    names::look_up_with(called_now);
    let turn = TURN.load(Ordering::SeqCst);
    (saved_texts::now(), turn)
}

// ------------------------------------------------------------ a row ----

/// What a row of Settings is typed for. The thread that saves it knows first
/// whether it's an item yet, so that one letter after another makes only one.
#[derive(Clone, Default)]
pub struct Row {
    /// Which row it is to the page.
    key: u64,
    /// Held while it's being saved, so only for the thread that does.
    id: Arc<Mutex<Option<SavedId>>>,
    seen: Arc<Mutex<Seen>>,
}

/// What's in a row's boxes. It's the user's, so it can't be logged.
#[derive(Clone)]
struct Typed {
    name: String,
    text: String,
}

/// What windows may ask of a row at any time.
#[derive(Default)]
struct Seen {
    /// How many times something was typed.
    last: u64,
    /// The last of it: those before it needn't be saved.
    typed: Option<Typed>,
    /// Whether that's still to be saved.
    due: bool,
    /// Why it couldn't be, until it is.
    why: Option<String>,
    /// The name of its item in the list.
    name: Option<String>,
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
    /// None: the empty one.
    pub fn of(key: u64, item: Option<(SavedId, String)>) -> Row {
        let (id, name) = item.unzip();
        Row { key, id: Arc::new(Mutex::new(id)), seen: Arc::new(Mutex::new(Seen { name, ..Seen::default() })) }
    }

    pub fn key(&self) -> u64 {
        self.key
    }

    fn is(&self, other: &Row) -> bool {
        Arc::ptr_eq(&self.seen, &other.seen)
    }

    /// Whether nothing was ever typed.
    pub fn is_untouched(&self) -> bool {
        lock(&self.seen).last == 0
    }

    /// Whether nothing was typed since.
    pub fn is_last(&self, turn: Turn) -> bool {
        lock(&self.seen).last == turn.0
    }

    /// Whether what's typed isn't saved: it's on its way, or couldn't be.
    fn is_due(&self) -> bool {
        lock(&self.seen).due
    }

    fn has_failed(&self) -> bool {
        let seen = lock(&self.seen);
        seen.due && seen.why.is_some()
    }

    /// The name its item has in the list.
    pub fn name(&self) -> Option<String> {
        lock(&self.seen).name.clone()
    }

    /// Whether that's its name, and nothing that was typed can still change it.
    pub fn is_saved_as(&self, name: &str) -> bool {
        let seen = lock(&self.seen);
        !seen.due && seen.name.as_deref() == Some(name)
    }

    /// All that's in the row's boxes, for [`change`]: gives the item its text and
    /// its name, or makes it one once it has both. None: something newer was
    /// typed, and will be saved instead.
    fn typed(&self, name: String, text: String) -> (Turn, impl FnOnce(&mut Store) -> Result<Option<Stands>, Refusal> + Send + 'static) {
        let mut seen = lock(&self.seen);
        seen.last += 1;
        (seen.typed, seen.due) = (Some(Typed { name, text }), true);
        drop(seen);
        self.last_typed()
    }

    /// The same for what was typed last. None also if it's saved by now.
    fn last_typed(&self) -> (Turn, impl FnOnce(&mut Store) -> Result<Option<Stands>, Refusal> + Send + 'static) {
        let (turn, row) = (Turn(lock(&self.seen).last), self.clone());
        let save = move |s: &mut Store| {
            let typed = {
                let seen = lock(&row.seen);
                seen.typed.clone().filter(|_| seen.due && seen.last == turn.0)
            };
            let Some(Typed { name, text }) = typed else { return Ok(None) };
            let stands = row.save(s, &name, &text)?;
            let mut seen = lock(&row.seen);
            if let Some((_, name)) = &stands.item {
                seen.name = Some(name.clone());
            }
            if seen.last == turn.0 {
                (seen.due, seen.why) = (false, None);
            }
            drop(seen);
            Ok(Some(stands))
        };
        (turn, save)
    }

    fn save(&self, s: &mut Store, typed: &str, text: &str) -> Result<Stands, Refusal> {
        let mut own = lock(&self.id);
        if own.as_ref().is_some_and(|id| is_provisional(id) && s.get(id.as_str()).is_none()) {
            if let Some(why) = gate::closed() {
                return Err(why.into());
            }
            // Typed before the items were moved, which gave this one its id. If it
            // can't be told which it is, it's a new one: nothing goes over another.
            let name = self.name().unwrap_or_default();
            let mut same = s.entries().iter().filter(|t| t.name == name);
            let found = same.next().filter(|_| same.next().is_none()).map(|t| t.id.clone());
            if found.is_none() && !text.is_empty() {
                let id = s.save(Name::Like(typed.into()), What::Text(text.into())).outcome.whole()?;
                let name = s.get(id.as_str()).map(|t| t.name.clone()).unwrap_or_default();
                *own = Some(id.clone());
                return Ok(Stands { item: Some((id, name)), bad_name: None });
            }
            *own = found;
        }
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

    /// The image or files that `new` has for the row, for [`change`]: under the
    /// name typed, else one of their own. None: there are none, or it holds
    /// something by now.
    pub fn filled(&self, typed: String, new: impl FnOnce() -> Result<Option<Copied>, Refusal> + Send + 'static) -> impl FnOnce(&mut Store) -> Result<Option<(SavedId, String)>, Refusal> + Send + 'static {
        let row = self.clone();
        move |s| {
            let new = match new()? {
                Some(new) if !matches!(new, Copied::Text { .. }) => new,
                _ => return Ok(None),
            };
            if lock(&row.seen).typed.as_ref().is_some_and(|t| !t.text.is_empty()) {
                return Ok(None); // a text was typed meanwhile
            }
            let (id, name) = {
                let mut own = lock(&row.id);
                if let Some(id) = own.clone() {
                    let now = s.get(id.as_str()).ok_or(Refusal::Missing)?;
                    if now.is_set() {
                        return Ok(None);
                    }
                    let name = now.name.clone();
                    s.replace(&id, What::Copied(new)).outcome.whole()?;
                    (id, name)
                } else {
                    let name = match store::check(s.entries(), &typed, None) {
                        Ok(name) => Name::Typed(name),
                        Err(_) => Name::Like(own_name(&new)),
                    };
                    let id = s.save(name, What::Copied(new)).outcome.whole()?;
                    *own = Some(id.clone());
                    let name = s.get(id.as_str()).map(|t| t.name.clone()).unwrap_or_default();
                    (id, name)
                }
            };
            lock(&row.seen).name = Some(name.clone());
            Ok(Some((id, name)))
        }
    }
}

/// Whether it's only the item's line in drawer.ini, which it goes by until the
/// items are moved. Those made for good begin with the time.
fn is_provisional(id: &SavedId) -> bool {
    id.as_str().starts_with("0-")
}

/// What was typed in a row, asked for like any [`change`].
pub struct RowAsked {
    row: Row,
    turn: Turn,
    asked: Asked<Option<Stands>>,
}

impl RowAsked {
    pub fn row(&self) -> &Row {
        &self.row
    }

    pub fn turn(&self) -> Turn {
        self.turn
    }

    /// As [`Asked::wait`]. If it couldn't be saved, the row keeps what was typed
    /// and why, for [`again`] and [`unsaved`].
    pub fn wait(self) -> (Result<Option<Stands>, String>, Option<Listed>) {
        let (result, listed) = self.asked.wait();
        if let Err(why) = &result {
            let mut seen = lock(&self.row.seen);
            if seen.due {
                seen.why = Some(why.clone());
            }
        }
        (result, listed)
    }
}

/// Asks to save all that's in the row's boxes, in place of what was typed there
/// before.
pub fn typed(row: &Row, name: String, text: String) -> RowAsked {
    EDITOR.typed(saved_texts::dir, row, name, text)
}

/// Asks once more for what couldn't be saved, in any row.
pub fn again() -> Vec<RowAsked> {
    EDITOR.again(saved_texts::dir, Row::has_failed)
}

/// The row with this key and what's in its boxes, if that may not be saved yet:
/// the list doesn't have it, so the boxes start with it when they're drawn anew.
pub fn kept(key: u64) -> Option<(Row, String, String)> {
    EDITOR.kept(key)
}

/// Once the page knows how the changes went: forgets the rows that are saved.
pub fn settle() {
    EDITOR.settle();
}

/// What couldn't be saved of what was typed, and why, for the user. It stays
/// until that row is saved, whatever else is.
pub fn unsaved() -> Vec<String> {
    lock(&EDITOR.rows).iter().filter_map(Row::problem).collect()
}

impl Row {
    fn problem(&self) -> Option<String> {
        let seen = lock(&self.seen);
        let why = seen.why.as_ref().filter(|_| seen.due)?;
        let typed = seen.typed.as_ref().map(|t| t.name.trim().to_string());
        Some(match seen.name.clone().or(typed).filter(|n| !n.is_empty()) {
            Some(name) => format!("Change to {name} not saved. {why}"),
            None => format!("Change not saved. {why}"),
        })
    }
}

/// Reads something on a thread of its own, now, for a change that's asked for
/// at once and gets it when it's its turn: so whoever waits for the change (see
/// [`finish`]) waits for the reading too. After `limit` that's given up.
fn reading(read: impl FnOnce() -> Option<Copied> + Send + 'static, limit: Duration) -> impl FnOnce() -> Result<Option<Copied>, Refusal> + Send + 'static {
    let (done, read_by) = mpsc::channel();
    let started = std::thread::Builder::new().name("read for a saved item".into()).spawn(move || drop(done.send(read())));
    move || {
        started.map_err(Refusal::File)?;
        read_by.recv_timeout(limit).map_err(|e| match e {
            RecvTimeoutError::Timeout => "What you pasted took too long to read. Paste it again.".into(),
            RecvTimeoutError::Disconnected => "What you pasted couldn't be read. Paste it again.".into(),
        })
    }
}

/// [`Row::filled`] with what `read` gets, which begins now.
pub fn fill(row: &Row, typed: String, read: impl FnOnce() -> Option<Copied> + Send + 'static) -> Asked<Option<(SavedId, String)>> {
    change(row.filled(typed, reading(read, Duration::from_secs(20))))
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

/// The bias list with the saved items and the commands as they're called now: it
/// has the names from when something was said of them. Only to show and to
/// match, not to save.
pub fn titled(b: &Bias, now: &Now) -> Bias {
    titled_with(registry::shared(), b, now)
}

fn titled_with(commands: &Registry, b: &Bias, now: &Now) -> Bias {
    b.titled(|item| if item.source == SAVED { now.of_ref(&item.id).map(SavedItem::item_ref) } else { commands.find(&item.id).map(|c| c.item()).filter(|i| i.source == item.source) })
}

/// Whether the item is still there. A new pin or nickname for a saved item that
/// was removed would be nobody's; if that can't be told, it's refused too.
/// `now`: the saved items, as they are now.
pub fn still_there(item: &ItemRef, now: impl FnOnce() -> Result<Now, String>) -> Result<(), String> {
    names::look_up_with(called_now); // a nickname may be refused next
    if item.source != SAVED || now()?.of_ref(&item.id).is_some() {
        return Ok(());
    }
    Err(format!("{} was removed. Search again.", item.title))
}

/// The item as it's called now, None if it was removed. If that can't be told,
/// it's as it was.
fn called_in(item: &ItemRef, now: impl FnOnce() -> Result<Now, String>) -> Option<ItemRef> {
    if item.source != SAVED {
        return Some(item.clone());
    }
    now().map_or_else(|_| Some(item.clone()), |now| now.of_ref(&item.id).map(SavedItem::item_ref))
}

/// For the rules of nicknames, which can't see the saved items. Reads files.
fn called_now(item: &ItemRef) -> Option<ItemRef> {
    // Until they're moved, some may be missing that weren't removed.
    called_in(item, || gate::closed().map_or_else(saved_texts::now, Err))
}

/// What a row for `item` shows, such as its shortcut's: the item as it's called
/// now, and whether it was removed. `now`: None if it isn't known which there are.
pub fn pointed_at(item: ItemRef, now: Option<&Now>) -> (ItemRef, bool) {
    let Some(now) = now.filter(|_| item.source == SAVED) else { return (item, false) };
    match now.of_ref(&item.id) {
        // It's still what the file has: also its id.
        Some(t) => (ItemRef { title: t.name.clone(), ..item }, false),
        None => (item, true),
    }
}

/// Gives the item a new nickname (`edit`), if it's still there.
pub fn name_in_file(item: &ItemRef, edit: Edit) -> Result<(), NameError> {
    bias::try_update(|b| {
        still_there(item, saved_texts::now)?;
        edit(b)
    })
}

/// What to say of what points at a saved item that's gone. None for another's.
pub fn says_gone(item: &ItemRef) -> Option<&'static str> {
    (item.source == SAVED).then_some("Missing. This saved item was removed.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::store::tests::picture_of;
    use crate::core::registry::Registry;
    use crate::settings::{Hotkey, OffRule, Settings};
    use crate::spotlight::bias::tests::Fixture;
    use super::search::Texts;
    use crate::search::rank::{Ranked, Ranker as _, Relevance};
    use crate::search::source::Source as _;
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
            let mut items = w.store.entries().iter().map(|t| Ranked::new(texts.resolve(&t.id.to_ref()).unwrap(), texts.weight())).collect();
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

    /// The History was two windows, each with its name on an action.
    #[test]
    fn a_pinned_action_goes_by_its_title_now() {
        let r = Registry::default();
        crate::actions::tests::register(&r);
        let item = |id: &str, title: &str| ItemRef { source: "actions".into(), id: id.into(), title: title.into() };
        let b = Bias { pinned: vec![item("action:clipboard", "Clipboard history"), item("action:gone", "Gone")], ..Bias::default() };
        let now = crate::saved_texts::tests::now_with(&[]);
        assert_eq!(titled_with(&r, &b, &now).pinned, [item("action:clipboard", "History"), item("action:gone", "Gone")]);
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
            let row = Row::of(1, Some((id.clone(), "it".into())));
            assert!(before.copy.is_some() && w.types(&row, "it2", &text).item == Some((id.clone(), "it2".into())));
            assert!(w.store.get(id.as_str()).unwrap().copy == before.copy);
            w.store.remove(id.as_str()).outcome.whole().unwrap();
        }
    }

    #[test]
    fn a_name_is_only_saved_once_nothing_can_change_it() {
        let mut w = World::new("esc");
        let row = Row::of(1, Some((w.id.clone(), "mail".into())));
        assert!(row.is_saved_as("mail") && row.is_untouched());
        // A letter, and Esc before it's saved: the old name is typed again.
        let (_, letter) = row.typed("mail2".into(), "x".into());
        assert!(!row.is_saved_as("mail") && !row.is_saved_as("mail2"));
        letter(&mut w.store).unwrap().unwrap();
        // Saved, whether the window heard of it or not.
        assert!(!row.is_saved_as("mail") && row.is_saved_as("mail2"));
        let ((_, letter), (_, esc)) = (row.typed("mail3".into(), "x".into()), row.typed("mail".into(), "x".into()));
        assert!(letter(&mut w.store).unwrap().is_none() && esc(&mut w.store).unwrap().is_some());
        assert!(row.is_saved_as("mail") && w.names() == ["mail"]);
        // A name that can't be isn't its name.
        w.store.save(Name::Typed("b".into()), What::Text("y".into())).outcome.whole().unwrap();
        w.types(&row, "B", "x");
        assert!(row.is_saved_as("mail") && !row.is_saved_as("B"));
    }

    #[test]
    fn what_was_typed_before_the_move_finds_its_item() {
        let mut w = World::new("moved");
        let row = |line: u32, name: &str| Row::of(1, Some((SavedId::parse(&format!("0-{line}")).unwrap(), name.into())));
        let moved = row(3, "mail");
        assert_eq!(w.types(&moved, "post", "y").item, Some((w.id.clone(), "post".into())));
        assert_eq!(w.store.get(w.id.as_str()).unwrap().text.0, "y");
        // One that can't be found goes over nothing, and isn't lost.
        assert_eq!(w.types(&row(4, "gone"), "post", "z").item.unwrap().1, "post 2");
        assert_eq!((w.names(), w.store.get(w.id.as_str()).unwrap().text.0.as_str()), (vec!["post", "post 2"], "y"));
    }

    #[test]
    fn an_image_goes_where_there_is_nothing_yet() {
        let mut w = World::new("filled");
        w.store.save(Name::Typed("Image".into()), What::Text("x".into())).outcome.whole().unwrap();
        let files = || Copied::Files(vec![r"C:\a\x.txt".into(), r"C:\b".into()]);
        for (typed, new, name) in [("", png(), "Image 2"), ("mail", files(), "x.txt and 1 more"), ("logo", png(), "logo")] {
            let row = Row::default();
            let (id, given) = row.filled(typed.into(), move || Ok(Some(new)))(&mut w.store).unwrap().unwrap();
            assert_eq!(given, name);
            // Its row goes on with it, and nothing goes over it.
            assert_eq!(row.filled(String::new(), move || Ok(Some(files())))(&mut w.store).unwrap(), None);
            assert_eq!(w.types(&row, &given, "").item, Some((id.clone(), given)));
            assert!(w.store.get(id.as_str()).unwrap().whole().is_some());
        }
        let row = Row::of(1, Some((w.id.clone(), "mail".into())));
        assert_eq!(row.filled(String::new(), || Ok(Some(png())))(&mut w.store).unwrap(), None);
        w.types(&row, "mail", "");
        assert_eq!(row.filled("other".into(), || Ok(Some(png())))(&mut w.store).unwrap(), Some((w.id.clone(), "mail".into())));
        assert!(w.store.get(w.id.as_str()).unwrap().whole().is_some());
        w.store.remove(w.id.as_str()).outcome.whole().unwrap();
        assert!(row.filled("mail".into(), || Ok(Some(png())))(&mut w.store).is_err());
    }

    #[test]
    fn an_image_does_not_go_over_a_text_typed_while_it_was_read() {
        let mut w = World::new("meanwhile");
        let row = Row::default();
        let fill = row.filled(String::new(), || Ok(Some(png())));
        let _ = row.typed(String::new(), "a".into());
        assert_eq!(fill(&mut w.store).unwrap(), None);
        // What isn't an image or files, or couldn't be read, makes no item.
        let row = Row::default();
        assert_eq!(row.filled("a".into(), || Ok(None))(&mut w.store).unwrap(), None);
        assert_eq!(row.filled("a".into(), || Ok(Some(formatted("x"))))(&mut w.store).unwrap(), None);
        assert!(row.filled("a".into(), || Err("slow".into()))(&mut w.store).is_err());
        assert_eq!(w.names(), ["mail"]);
    }

    // ---------------------------------------------------- the changes ----

    #[test]
    fn a_list_that_could_not_be_opened_is_tried_again() {
        let editor = Editor::new();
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

    /// An editor on a list of its own, which can be taken away.
    struct Desk {
        editor: Editor,
        dir: Temp,
    }

    impl Desk {
        fn new(name: &str) -> Desk {
            let (dir, store) = temp(&format!("feature-{name}"));
            drop(store);
            Desk { editor: Editor::new(), dir }
        }

        fn types(&self, row: &Row, name: &str, text: &str) -> RowAsked {
            self.editor.typed(|| self.dir.0.clone(), row, name.into(), text.into())
        }

        fn again(&self) -> Vec<RowAsked> {
            self.editor.again(|| self.dir.0.clone(), Row::has_failed)
        }

        fn problems(&self) -> Vec<String> {
            lock(&self.editor.rows).iter().filter_map(Row::problem).collect()
        }

        /// Takes the list away, or puts it back.
        fn list_is_there(&self, there: bool) {
            let (list, away) = (self.dir.0.join("items.jsonl"), self.dir.0.join("away"));
            if there { fs::rename(away, list) } else { fs::rename(list, away) }.unwrap();
        }

        fn finish(&self) {
            self.editor.finish(|| self.dir.0.clone(), Duration::from_secs(10));
        }

        /// The names and texts on disk.
        fn saved(&self) -> Vec<(String, String)> {
            store::read(&self.dir.0).unwrap().unwrap().into_iter().map(|t| (t.name, t.text.0)).collect()
        }
    }

    fn pairs(all: &[(&str, &str)]) -> Vec<(String, String)> {
        all.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    /// One row's text can't be saved. That another's is changes nothing about it.
    #[test]
    fn what_could_not_be_saved_stays_until_it_is() {
        let desk = Desk::new("unsaved");
        let (a, b) = (Row::of(1, None), Row::of(2, None));
        for (row, name) in [(&a, "a"), (&b, "b")] {
            desk.types(row, name, "old").wait().0.unwrap();
        }
        desk.editor.settle();
        assert!(desk.editor.kept(1).is_none() && desk.problems().is_empty());

        *lock(&desk.editor.open) = None; // so that it's opened again
        desk.list_is_there(false);
        assert!(desk.types(&a, "a2", "new").wait().0.is_err());
        desk.list_is_there(true);
        let warned = |desk: &Desk| matches!(&desk.problems()[..], [one] if one.starts_with("Change to a not saved. "));
        assert!(warned(&desk));
        desk.types(&b, "b", "newer").wait().0.unwrap();
        desk.editor.settle();
        assert!(warned(&desk) && desk.saved() == pairs(&[("a", "old"), ("b", "newer")]));
        // The page is left, or the window closed: its boxes start with it again.
        let (row, name, text) = desk.editor.kept(1).unwrap();
        assert!(row.is(&a) && (name.as_str(), text.as_str()) == ("a2", "new"));
        assert!(!a.is_saved_as("a") && desk.editor.kept(2).is_none());

        let [asked] = <[RowAsked; 1]>::try_from(desk.again()).ok().unwrap();
        assert_eq!(asked.row().key(), 1);
        assert_eq!(asked.wait().0.unwrap().unwrap().item.unwrap().1, "a2");
        assert_eq!(desk.saved(), pairs(&[("a2", "new"), ("b", "newer")]));
        assert!(desk.problems().is_empty() && desk.again().is_empty() && a.is_saved_as("a2"));
        // Kept until the page knows.
        assert!(desk.editor.kept(1).is_some());
        desk.editor.settle();
        assert!(desk.editor.kept(1).is_none());
    }

    #[test]
    fn the_end_waits_for_what_is_read_and_tries_again_what_failed() {
        let desk = Desk::new("finish");
        desk.list_is_there(false);
        let typed = Row::of(1, None);
        assert!(desk.types(&typed, "typed", "x").wait().0.is_err());
        desk.list_is_there(true);
        let (pasted, dir) = (Row::of(2, None), desk.dir.0.clone());
        let read = || {
            std::thread::sleep(Duration::from_millis(300));
            Some(png())
        };
        // Nobody waits for it, as when the window is gone.
        drop(desk.editor.change(|| dir, pasted.filled("logo".into(), reading(read, Duration::from_secs(10)))));
        desk.finish();
        let mut names: Vec<String> = desk.saved().into_iter().map(|t| t.0).collect();
        names.sort();
        assert_eq!(names, ["logo", "typed"]);
    }

    #[test]
    fn a_reading_is_not_waited_for_forever() {
        let (hold, held) = mpsc::channel::<()>();
        let slow = reading(move || held.recv().ok().and(None), Duration::from_millis(20));
        assert!(slow().is_err());
        drop(hold);
        assert!(reading(|| None, Duration::from_secs(10))().unwrap().is_none());
    }

    // --------------------------------------------- rows that point at one ----

    #[test]
    fn a_row_says_that_its_item_was_removed_only_if_that_is_known() {
        let mut w = World::new("pointed");
        let bound = w.item();
        w.rename("post");
        assert_eq!(pointed_at(bound.clone(), Some(&w.now())), (w.item(), false));
        w.store.remove(w.id.as_str()).outcome.whole().unwrap();
        assert_eq!(pointed_at(bound.clone(), Some(&w.now())), (bound.clone(), true));
        assert_eq!(pointed_at(bound.clone(), None), (bound, false)); // not read
        let app = ItemRef { source: "apps".into(), id: "x".into(), title: "X".into() };
        assert_eq!(pointed_at(app.clone(), Some(&w.now())), (app.clone(), false));
        assert!(says_gone(&ItemRef { source: SAVED.into(), ..app.clone() }).is_some() && says_gone(&app).is_none());
    }

    #[test]
    fn a_nickname_is_of_the_item_as_it_is_now() {
        let mut w = World::new("called");
        let old = w.item();
        w.rename("post");
        assert_eq!(called_in(&old, || Ok(w.now())), Some(w.item()));
        w.store.remove(w.id.as_str()).outcome.whole().unwrap();
        assert_eq!(called_in(&old, || Ok(w.now())), None);
        assert_eq!(called_in(&old, || Err("unreadable".into())), Some(old));
        let app = ItemRef { source: "apps".into(), id: "x".into(), title: "X".into() };
        assert_eq!(called_in(&app, || panic!("asked")), Some(app.clone()));
    }
}
