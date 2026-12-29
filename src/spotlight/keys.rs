//! What can be done with what's selected in Drawer's own windows (the search
//! bar, the History), and the keys for it.
//!
//! Each has a table of [`Row`]s, the History one for each kind of row. One entry there is all a command takes:
//! it's registered from it, so Settings lists it and it can have keys, and the
//! window makes its offers from it, so it's in the menu or the toolbar, with its
//! keys, exactly where it can be done.
//!
//! The keys are bindings like the ones that work anywhere (recorded, saved and
//! removed the same way), but only their window listens to them.

use crate::base::notices::Problem;
use crate::bindings::{self, Binding};
use crate::core::commands::{offered, Act, After, Command, Does, Meta, Offer};
use crate::core::refs::Place;
use crate::core::registry::{self, Registry};
use crate::platform::shell::LaunchOutcome;
use crate::settings::{describe, Hotkey};
use std::future::Future;
use std::sync::{mpsc, Arc, Mutex, OnceLock};

/// A command on what's selected in a window (`T`).
pub struct Row<T: 'static> {
    /// Its window's source, then its own name. Saved in drawer.ini: don't
    /// change one.
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub keywords: &'static str,
    pub icon: &'static str,
    pub key: Option<Hotkey>,
    /// See [`Command::late`]: true for a new one.
    pub late: bool,
    /// None where it can't be done. It never reads the disk.
    pub offer: fn(&T) -> Option<Can>,
}

/// An [`Offer`] of a row's command.
pub struct Can {
    label: Option<String>,
    act: Act,
}

impl Can {
    pub fn work(work: impl Fn() -> Result<After, Problem> + Send + Sync + 'static) -> Can {
        Can { label: None, act: Act::Work(Arc::new(work)) }
    }

    /// The window does it itself.
    pub fn host() -> Can {
        Can { label: None, act: Act::Host }
    }

    /// In place of its title.
    pub fn called(self, label: impl Into<String>) -> Can {
        Can { label: Some(label.into()), ..self }
    }

    /// As the command with this id. None if that isn't registered.
    pub fn offer(self, commands: &Registry, id: &str) -> Option<Offer> {
        Some(Offer { meta: commands.find(id)?.meta, label: self.label, act: self.act })
    }
}

pub const fn key(mods: u32, vk: u16) -> Option<Hotkey> {
    Some(Hotkey { mods, vk: vk as u32 })
}

/// As each process starts.
pub fn register(to: &Registry) {
    super::offers::register(to);
    crate::ui::history::commands::register(to);
}

pub fn register_rows<T>(to: &Registry, rows: &[Row<T>]) {
    for r in rows {
        let meta = Meta {
            id: r.id.into(),
            title: r.title.into(),
            subtitle: r.subtitle.into(),
            keywords: r.keywords.into(),
            icon: r.icon.into(),
            default_key: r.key,
            place: Place::of(r.id.split(':').next().unwrap_or_default()),
        };
        to.register(Command { meta: Arc::new(meta), late: r.late, does: Does::Offered }).unwrap_or_else(|e| crate::log!("{e}"));
    }
}

/// What of a window's table can be done with `target`, in the table's order.
pub fn offers<T>(commands: &Registry, rows: &[Row<T>], target: &T) -> Vec<Offer> {
    rows.iter()
        .filter_map(|r| (r.offer)(target)?.offer(commands, r.id))
        .collect()
}

/// A built-in command, for what a click does.
pub fn meta(id: &str) -> Option<Arc<Meta>> {
    registry::shared().find(id).map(|c| c.meta)
}

/// What a key does, going by what's offered `now`.
pub fn by_key(now: &[Offer], what: &Meta) -> Result<Offer, Problem> {
    offered(now, what).cloned()
}

/// What a menu's entry or a button does, shown some time ago: what its label
/// said, if it can still be done.
pub fn by_label(now: &[Offer], shown: &Offer) -> Result<Offer, Problem> {
    offered(now, &shown.meta).map(|_| shown.clone())
}

/// Does the work of an [`Act::Work`] on a thread of its own, from this moment.
pub fn work(meta: &Meta, work: Arc<dyn Fn() -> Result<After, Problem> + Send + Sync>) -> impl Future<Output = Result<After, Problem>> + use<> {
    let (tell, told) = futures::channel::oneshot::channel();
    // It logs the command that failed, and never why.
    let done = crate::jobs::launch_then(meta.id.clone(), move || match work() {
        Ok(after) => {
            let _ = tell.send(after);
            // What opened may still need the thread.
            if after == After::Opened { LaunchOutcome::Opened } else { LaunchOutcome::Declined }
        }
        Err(e) => LaunchOutcome::Failed(e.text),
    });
    async move {
        match crate::jobs::launched(done.await) {
            LaunchOutcome::Failed(why) => Err(why.into()),
            _ => Ok(told.await.unwrap_or(After::Stay)),
        }
    }
}

/// What one window asks of the tray, or changes in the user's files, on one thread
/// and in the order it was asked for: a Delete must not get ahead of the
/// "Transcribe again" before it. Not for
/// what opens something: that has a thread of its own ([`work`]).
pub struct Asks(OnceLock<mpsc::Sender<Box<dyn FnOnce() + Send>>>);

impl Asks {
    pub const fn new() -> Asks {
        Asks(OnceLock::new())
    }

    /// As [`work`], after what was asked before it.
    pub fn work(&self, meta: &Meta, work: Arc<dyn Fn() -> Result<After, Problem> + Send + Sync>) -> impl Future<Output = Result<After, Problem>> + use<> {
        let what = meta.id.clone();
        let done = self.run(move || {
            let since = std::time::Instant::now();
            work().map_err(|e| crate::jobs::failed(&what, since, e))
        });
        async move { done.await? }
    }

    /// Does this after what was asked before it, also if nobody waits for what it
    /// gives.
    pub fn run<T: Send + 'static, F: FnOnce() -> T + Send + 'static>(&self, what: F) -> impl Future<Output = Result<T, Problem>> + use<T, F> {
        let line = self.0.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
            // If the thread can't start, `rx` is dropped and each request says so.
            let _ = std::thread::Builder::new().name("asks".into()).spawn(move || {
                for ask in rx {
                    // One that panics must not take the later ones with it.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(ask));
                }
            });
            tx
        });
        let (tell, told) = futures::channel::oneshot::channel();
        let _ = line.send(Box::new(move || _ = tell.send(what())));
        async move { told.await.map_err(|_| "Could not ask for it.".into()) }
    }
}

/// In the windows' process: the keys in use, read again whenever one shows.
static CURRENT: Mutex<Vec<Binding>> = Mutex::new(Vec::new());

pub fn set_current(list: Vec<Binding>) {
    *CURRENT.lock().unwrap_or_else(|p| p.into_inner()) = list;
}

#[cfg(test)]
pub fn current() -> Vec<Binding> {
    CURRENT.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// The command `hotkey` is for in the window of `place`, or what to say if that
/// one is missing.
pub fn pressed(place: Place, hotkey: Hotkey) -> Option<Result<Command, Problem>> {
    registry::shared().pressed(&CURRENT.lock().unwrap_or_else(|p| p.into_inner()), place, hotkey)
}

/// The keys for a command as text, for hints. None if it has none.
pub fn hint(id: &str) -> Option<String> {
    hint_in(&CURRENT.lock().unwrap_or_else(|p| p.into_inner()), id)
}

fn hint_in(keys: &[Binding], id: &str) -> Option<String> {
    bindings::of(keys, id).map(|b| describe(b.hotkey))
}

/// A label with its keys, for a tooltip.
pub fn tip(label: &str, id: &str) -> String {
    hint(id).map_or(label.into(), |keys| format!("{label} ({keys})"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

    pub(crate) fn commands() -> Registry {
        let r = Registry::default();
        crate::register_commands(&r);
        r
    }

    pub(crate) fn ids(offers: &[Offer]) -> Vec<&str> {
        offers.iter().map(|o| o.meta.id.as_str()).collect()
    }

    /// Whatever is offered, a key runs, and nothing else.
    pub(crate) fn keys_agree(commands: &Registry, place: Place, offers: &[Offer]) {
        let keys = commands.defaults(place);
        for c in commands.of(place) {
            let there = offers.iter().any(|o| o.meta.id == c.meta.id);
            let runs = |id: &str| offered(offers, &commands.find(id).unwrap().meta).is_ok();
            assert_eq!(runs(&c.meta.id), there, "{}", c.meta.id);
            if let Some(key) = c.meta.default_key {
                let pressed = commands.pressed(&keys, place, key).unwrap().unwrap();
                assert_eq!((pressed.meta.id.as_str(), runs(&pressed.meta.id)), (c.meta.id.as_str(), there));
            }
        }
    }

    #[test]
    fn keys_find_their_command() {
        let r = commands();
        let mut list = [Place::Search, Place::Clipboard].map(|p| r.defaults(p)).concat();
        let find = |list: &[Binding], place, mods, vk: u16| r.pressed(list, place, Hotkey { mods, vk: vk as u32 }).map(|c| c.unwrap().meta.id.clone());
        let is = |id: &str| Some(id.to_string());
        assert_eq!(find(&list, Place::Search, 0, VK_RETURN), is("search:open"));
        assert_eq!(find(&list, Place::Search, MOD_CONTROL | MOD_SHIFT, VK_RETURN), is("search:admin"));
        assert_eq!(find(&list, Place::Search, MOD_SHIFT, VK_RETURN), None);
        assert_eq!(find(&list, Place::Search, MOD_CONTROL | MOD_SHIFT, VK_C), is("search:copy-url"));
        // the other window has its own for the same keys
        assert_eq!(find(&list, Place::Clipboard, 0, VK_RETURN), is("clipboard:copy"));
        assert_eq!(hint_in(&list, "search:pin").as_deref(), Some("Ctrl+P"));
        bindings::assign(&mut list, Hotkey { mods: 0, vk: VK_F7 as u32 }, r.find("search:pin").unwrap().item());
        assert_eq!((find(&list, Place::Search, 0, VK_F7), find(&list, Place::Search, MOD_CONTROL, VK_P)), (is("search:pin"), None));
        assert_eq!((hint_in(&list, "search:pin").as_deref(), hint_in(&list, "search:convert")), (Some("F7"), None));
    }

    /// They're in the users' files: a default that changes takes a line in
    /// `core::registry`'s `REKEYED`.
    #[test]
    fn the_ids_and_keys_are_the_ones_people_have() {
        let r = commands();
        let of = |place| -> Vec<(String, String)> { r.defaults(place).into_iter().map(|b| (b.item.id, describe(b.hotkey))).collect() };
        let want = |list: &[(&str, &str)]| -> Vec<(String, String)> { list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() };
        let mut search = of(Place::Search);
        search.sort();
        let mut old = want(&[("search:open", "Enter"), ("search:reveal", "Ctrl+Enter"), ("search:admin", "Ctrl+Shift+Enter"), ("search:pin", "Ctrl+P"), ("search:nickname", "Ctrl+N"), ("search:shortcut", "Ctrl+K"), ("search:push-down", "Ctrl+B"), ("search:favorite-folder", "Ctrl+F"), ("search:reset-rank", "Ctrl+R"), ("search:copy-url", "Ctrl+Shift+C"), ("search:copy-cleaned", "Ctrl+E")]);
        old.sort();
        assert_eq!(search, old);
        let mut clipboard = of(Place::Clipboard);
        clipboard.sort();
        let mut old = want(&[("clipboard:copy", "Enter"), ("clipboard:copy-plain", "Shift+Enter"), ("clipboard:copy-cleaned", "Ctrl+E"), ("clipboard:open", "Ctrl+Enter"), ("clipboard:read-image", "Ctrl+T"), ("clipboard:pin", "Ctrl+P"), ("clipboard:remove", "Delete"), ("clipboard:save", "Ctrl+S"), ("clipboard:next-type", "Tab")]);
        old.sort();
        assert_eq!(clipboard, old);
        let mut dictation = of(Place::Dictation);
        dictation.sort();
        let mut old = want(&[("dictation:copy", "Enter"), ("dictation:copy-raw", "Shift+Enter"), ("dictation:again", "Ctrl+R"), ("dictation:play", "Ctrl+Space"), ("dictation:keep", "Ctrl+P"), ("dictation:remove", "Delete")]);
        old.sort();
        assert_eq!(dictation, old);
    }

    #[test]
    fn every_window_command_can_be_drawn_and_found() {
        let r = commands();
        for c in [Place::Search, Place::Clipboard, Place::Dictation].into_iter().flat_map(|p| r.of(p)) {
            let m = &c.meta;
            assert_eq!(crate::icons::bundled(&m.icon), m.icon, "{}", m.id);
            assert!(![&m.title, &m.subtitle, &m.keywords].iter().any(|s| s.is_empty()), "{}", m.id);
        }
    }

    /// A key for a command that's gone says so, rather than nothing.
    #[test]
    fn a_missing_command_says_so() {
        let r = commands();
        for (place, source) in [(Place::Search, "search"), (Place::Clipboard, "clipboard"), (Place::Dictation, "dictation")] {
            let item = crate::core::refs::ItemRef { source: source.into(), id: format!("{source}:gone"), title: "Gone one".into() };
            let key = Hotkey { mods: MOD_CONTROL, vk: VK_J as u32 };
            let keys = [r.defaults(place), vec![Binding { hotkey: key, item: item.clone() }]].concat();
            assert_eq!(r.pressed(&keys, place, key).unwrap().err(), Some(registry::missing(&item)));
            assert!(registry::missing(&item).text.contains("Gone one"));
        }
    }

    /// One entry in a table is all it takes.
    #[test]
    fn a_new_command_shows_everywhere() {
        const NEW: [Row<bool>; 1] = [Row {
            id: "search:water",
            title: "Water it",
            subtitle: "A test's",
            keywords: "plants",
            icon: "pin",
            key: key(MOD_CONTROL, VK_J),
            late: true,
            offer: |dry| dry.then(|| Can::work(|| Ok(After::Changed)).called("Water it now")),
        }];
        let r = commands();
        register_rows(&r, &NEW);
        // The menu, where it makes sense...
        let menu = offers(&r, &NEW, &true);
        assert_eq!((ids(&menu), menu[0].label()), (vec!["search:water"], "Water it now"));
        assert!(offers(&r, &NEW, &false).is_empty());
        // ...the key, which does the same or says it can't...
        let keys = r.defaults(Place::Search);
        let command = r.pressed(&keys, Place::Search, NEW[0].key.unwrap()).unwrap().unwrap();
        assert!(offered(&menu, &command.meta).is_ok());
        assert_eq!(offered(&[], &command.meta).err().unwrap().text, "\"Water it\" can't be done here.");
        // ...its hint, and what Settings lists and gives a key to.
        assert_eq!(hint_in(&keys, "search:water").as_deref(), Some("Ctrl+J"));
        assert!(r.of(Place::Search).iter().any(|c| c.meta.title == "Water it"));
        assert!(r.late(Place::Search).iter().any(|b| b.item.id == "search:water"));
    }

    #[test]
    fn a_menu_does_what_its_label_said_or_nothing() {
        let r = commands();
        let offer = |label: &str, after| Offer { meta: r.find("search:pin").unwrap().meta, label: Some(label.into()), act: Act::Work(Arc::new(move || Ok(after))) };
        let shown = offer("Pin", After::Changed);
        let done = by_label(&[offer("Unpin", After::Stay)], &shown).unwrap();
        let Act::Work(work) = &done.act else { panic!() };
        assert_eq!((done.label(), work()), ("Pin", Ok(After::Changed)));
        assert_eq!(by_label(&[], &shown).err().unwrap().text, "\"Pin\" can't be done here.");
        // A key does what can be done now.
        assert_eq!(by_key(&[offer("Unpin", After::Stay)], &shown.meta).unwrap().label(), "Unpin");
        assert!(by_key(&[], &shown.meta).is_err());
    }

    /// The first takes a while to get to the tray; the second must not pass it.
    #[test]
    fn a_window_s_requests_keep_their_order() {
        static ASKS: Asks = Asks::new();
        let r = commands();
        let meta = |id| r.find(id).unwrap().meta;
        let (sent, tray) = mpsc::channel();
        let ask = |id: &'static str, before: Box<dyn Fn() + Send + Sync>, then: Result<After, Problem>| {
            let sent = sent.clone();
            ASKS.work(&meta(id), Arc::new(move || {
                before();
                sent.send(id).unwrap();
                then.clone()
            }))
        };
        let (go, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let again = ask("dictation:again", Box::new(move || wait.lock().unwrap().recv().unwrap()), Ok(After::Changed));
        let broken = ask("dictation:copy", Box::new(|| panic!("a test's")), Ok(After::Hide));
        let remove = ask("dictation:remove", Box::new(|| ()), Err("no".into()));
        // What opens something doesn't wait for them.
        assert_eq!(futures::executor::block_on(work(&meta("clipboard:open"), Arc::new(|| Ok(After::Opened)))), Ok(After::Opened));
        assert!(tray.recv_timeout(std::time::Duration::from_millis(100)).is_err());
        go.send(()).unwrap();
        assert_eq!(futures::executor::block_on(async { (again.await, broken.await.is_err(), remove.await) }), (Ok(After::Changed), true, Err("no".into())));
        assert_eq!(tray.try_iter().collect::<Vec<_>>(), ["dictation:again", "dictation:remove"]);
    }

    #[test]
    fn work_gives_back_what_to_do_or_why_not() {
        let r = commands();
        let meta = r.find("search:open").unwrap().meta;
        let ended = |f: fn() -> Result<After, Problem>| futures::executor::block_on(work(&meta, Arc::new(f)));
        for after in [After::Opened, After::Hide, After::Changed, After::Stay] {
            let f: fn() -> Result<After, Problem> = match after {
                After::Opened => || Ok(After::Opened),
                After::Hide => || Ok(After::Hide),
                After::Changed => || Ok(After::Changed),
                After::Stay => || Ok(After::Stay),
            };
            assert_eq!(ended(f), Ok(after));
        }
        assert_eq!(ended(|| Err("no".into())), Err("no".into()));
        assert!(ended(|| panic!("a test's")).is_err());
    }
}
