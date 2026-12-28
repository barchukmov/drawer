//! What can be done with a search result: what its source does (open it, show it
//! in its folder, …) and what the bar does with any. The row's menu, the keys and
//! the hints all go by it.

use super::bias::Bias;
use super::history;
use super::keys::{key, offers as of_table, Can, Row};
use super::links::{self, Read};
use super::names::NameBox;
use super::sources::everything::{FileHit, START};
use crate::core::commands::{After, Offer};
use crate::core::refs::{ItemRef, Place};
use crate::core::registry::Registry;
use crate::saved_texts;
use crate::search::item::Item;
use crate::search::registry::Sources;
use crate::search::source::{ADMIN, OPEN, REVEAL};
use std::sync::Arc;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// A result, and what's known of it as it's shown.
#[derive(Clone)]
pub struct Target {
    pub item: Item,
    /// The bias as the user saw it. What a label says, and does, goes by it.
    pub shown: Arc<Bias>,
    /// Whether the user ever picked it.
    pub picked: bool,
    /// How an internet shortcut is read, to copy its address.
    pub read: Read,
}

impl Target {
    pub fn new(item: Item, shown: Arc<Bias>) -> Target {
        let picked = history::picked(&item.id);
        Target { item, shown, picked, read: links::from_disk }
    }
}

// What the bar itself does (`Act::Host`).
pub const PIN: &str = "search:pin";
pub const NICKNAME: &str = "search:nickname";
pub const SHORTCUT: &str = "search:shortcut";
pub const PUSH_DOWN: &str = "search:push-down";
pub const FAVORITE: &str = "search:favorite-folder";
pub const RESET: &str = "search:reset-rank";
pub const CONVERT: &str = "search:convert";

/// In the menu's order, and Settings'.
pub static ROWS: [Row<Target>; 11] = [
    Row {
        id: OPEN,
        title: "Open",
        subtitle: "The result, as Enter does",
        keywords: "start run launch",
        icon: "external-link",
        key: key(0, VK_RETURN),
        late: false,
        offer: |_| None, // its source's
    },
    Row {
        id: REVEAL,
        title: "Show in folder",
        subtitle: "Where the result is, in Explorer",
        keywords: "reveal explorer location containing",
        icon: "folder-open",
        key: key(MOD_CONTROL, VK_RETURN),
        late: false,
        offer: |_| None,
    },
    Row {
        id: ADMIN,
        title: "Open as administrator",
        subtitle: "A program or a script, after Windows asks",
        keywords: "elevated run uac",
        icon: "shield",
        key: key(MOD_CONTROL | MOD_SHIFT, VK_RETURN),
        late: false,
        offer: |_| None,
    },
    Row {
        id: CONVERT,
        title: "Convert",
        subtitle: "A video, an image, a sound or a PDF into something else",
        keywords: "format compress resize trim",
        icon: "refresh-cw",
        key: None,
        late: true,
        offer: |t| file(&t.item).is_some_and(|h| !h.is_dir && super::convert::takes(&h.path)).then(Can::host),
    },
    Row {
        id: "search:copy-url",
        title: "Copy URL",
        subtitle: "The web address the result opens",
        keywords: "link address clipboard",
        icon: "link",
        key: key(MOD_CONTROL | MOD_SHIFT, VK_C),
        late: true,
        offer: |t| {
            let (address, title, read) = (links::of(&t.item)?, t.item.title.clone(), t.read);
            // The tray copies it, as it does everything.
            Some(Can::work(move || {
                let (what, which) = address.copying(&title, read, saved_texts::now)?;
                crate::clipboard::ask(what, &which)?;
                Ok(After::Hide)
            }))
        },
    },
    Row {
        id: PIN,
        title: "Pin",
        subtitle: "First, while the search matches it",
        keywords: "favorite top unpin",
        icon: "pin",
        key: key(MOD_CONTROL, VK_P),
        late: false,
        offer: |t| Some(Can::host().called(pin_label(&t.item, &t.shown)?)),
    },
    Row {
        id: NICKNAME,
        title: "Nickname",
        subtitle: "A short name that finds it",
        keywords: "alias name tag",
        icon: "tag",
        key: key(MOD_CONTROL, VK_N),
        late: false,
        offer: |t| result(t).then(|| Can::host().called(if t.shown.nicks_of(&t.item.id).next().is_some() { "Change nickname" } else { "Give a nickname" })),
    },
    Row {
        id: SHORTCUT,
        title: "Shortcut",
        subtitle: "Keys that open it from anywhere",
        keywords: "hotkey keyboard binding",
        icon: "keyboard",
        key: key(MOD_CONTROL, VK_K),
        late: false,
        offer: |t| result(t).then(|| Can::host().called("Set a shortcut")),
    },
    Row {
        id: FAVORITE,
        title: "Favorite folder",
        subtitle: "Everything in its folder comes higher",
        keywords: "favor boost directory",
        icon: "folder-heart",
        key: key(MOD_CONTROL, VK_F),
        late: false,
        offer: |t| {
            let folder = folder_of(&t.item)?;
            Some(Can::host().called(if t.shown.is_favorite_folder(&folder) { "Stop favoring its folder" } else { "Favor its folder" }))
        },
    },
    Row {
        id: PUSH_DOWN,
        title: "Push down",
        subtitle: "To the back of the results",
        keywords: "bury hide lower",
        icon: "arrow-down",
        key: key(MOD_CONTROL, VK_B),
        late: false,
        offer: |t| result(t).then(|| Can::host().called(if t.shown.is_buried(&t.item.id) { "Stop pushing down" } else { "Push to the back" })),
    },
    Row {
        id: RESET,
        title: "Reset rank",
        subtitle: "Forget how often it was picked",
        keywords: "history clear picks",
        icon: "rotate-ccw",
        key: key(MOD_CONTROL, VK_R),
        late: false,
        offer: |t| t.picked.then(|| Can::host().called("Reset its rank")),
    },
];

/// All of it, by its source and by the bar, in the commands' order. `query`: the
/// search it was found with. Without its source, only the bar's.
pub fn offers(commands: &Registry, sources: &Sources, target: &Target, query: &str) -> Vec<Offer> {
    let mut all = sources.offers(commands, &target.item, query);
    all.extend(of_table(commands, &ROWS, target));
    let order = commands.of(Place::Search);
    all.sort_by_key(|o| order.iter().position(|c| c.meta.id == o.meta.id));
    all
}

fn file(item: &Item) -> Option<&FileHit> {
    item.data()
}

/// Not the row that's there while Everything isn't running: that one is no
/// result, and nothing said of it would ever show.
fn is_result(item: &Item) -> bool {
    item.id != START
}

fn result(t: &Target) -> bool {
    is_result(&t.item)
}

/// What the row's own button says, too. None: it can't be pinned.
pub fn pin_label(item: &Item, shown: &Bias) -> Option<&'static str> {
    is_result(item).then(|| if shown.pin_index(&item.id).is_some() { "Unpin" } else { "Pin to the top" })
}

/// The folder a result's "favorite folder" means: a folder itself, or a
/// file's parent. None for things that aren't files.
fn folder_of(item: &Item) -> Option<String> {
    let hit = file(item)?;
    let dir = if hit.is_dir { Some(hit.path.as_path()) } else { hit.path.parent() };
    dir.map(|d| d.display().to_string())
}

pub fn saved(item: &Item) -> ItemRef {
    ItemRef { source: item.source.to_string(), id: item.id.clone(), title: item.title.clone() }
}

/// Pins it, pushes it down or favors its folder, or undoes that: the opposite of
/// what the user saw, so what the label said, whatever the file (`b`) says.
pub fn flip(b: &mut Bias, id: &str, Target { item, shown, .. }: &Target) -> Result<(), String> {
    match id {
        PIN => b.set_pinned(saved(item), shown.pin_index(&item.id).is_none()),
        PUSH_DOWN => b.set_buried(saved(item), !shown.is_buried(&item.id)),
        FAVORITE => {
            let folder = folder_of(item).ok_or("It isn't in a folder.")?;
            b.set_favorite_folder(&folder, !shown.is_favorite_folder(&folder));
        }
        _ => return Err("The search bar can't do that.".into()),
    }
    Ok(())
}

/// The nickname box opens with the item's first one, and changes that one.
pub fn name_box(item: &Item, b: &Bias) -> NameBox {
    NameBox::new(saved(item), b.nicks_of(&item.id).next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::commands::{offered, Act};
    use crate::features::saved::still_there;
    use crate::saved_texts::tests::now_with;
    use crate::saved_texts::{Now, SOURCE};
    use crate::platform::shell::LaunchOutcome;
    use crate::spotlight::keys::tests::{commands, ids, keys_agree};
    use crate::search::source::{Activation, Source as _};
    use crate::spotlight::sources::actions::{ActionHit, Actions};
    use crate::spotlight::sources::apps::{AppHit, Apps};
    use crate::spotlight::sources::everything::{start, Everything};
    use crate::spotlight::sources::open_only;
    use crate::spotlight::sources::patterns::Patterns;
    use crate::spotlight::sources::texts::Texts;
    use std::path::Path;

    /// An offer never reads: this fails the test.
    const NO_DISK: Read = |_| panic!("an offer read the disk");

    fn target(item: Item) -> Target {
        Target { item, shown: Arc::default(), picked: false, read: NO_DISK }
    }

    fn file(path: &str, is_dir: bool) -> Item {
        Item::new("everything", "file", path.into(), "x".into(), String::new(), 0, Arc::new(FileHit { path: path.into(), is_dir, size: None, modified: None }))
    }

    fn app(target: Option<&str>, store: bool) -> Item {
        let hit = AppHit { parsing: "Some.App".into(), target: target.map(Into::into), package_dir: store.then(|| r"C:\Program Files\WindowsApps\X".into()), store, icon: None };
        Item::new("apps", "app", "app".into(), "X".into(), String::new(), 0, Arc::new(hit))
    }

    /// The commands, for sources to keep.
    fn kept() -> &'static Registry {
        Box::leak(Box::new(commands()))
    }

    /// The ids without "search:", and that keys agree.
    fn offered_for(commands: &'static Registry, item: Item) -> Vec<String> {
        let everything = Everything::new(r"C:\nowhere\Everything.exe", commands);
        let texts = Texts::new(Ok(now_with(&[("note", "x"), ("site", "https://a.b/?key=1")])), commands);
        let sources = Sources::new([Arc::new(everything) as _, Arc::new(Apps(commands)) as _, Arc::new(Actions(commands)) as _, Arc::new(Patterns(commands)) as _, Arc::new(texts) as _]);
        let source = sources.of(&item).unwrap();
        let t = target(item);
        let offers = offers(commands, &sources, &t, "q");
        keys_agree(commands, Place::Search, &offers);
        // What the source refuses isn't offered, and the other way around.
        for how in [Activation::Reveal, Activation::Admin] {
            if !offers.iter().any(|o| o.meta.id == how.id()) {
                assert!(matches!(source.activate(&t.item, how), LaunchOutcome::Failed(_)), "{} {how:?}", t.item.id);
            }
        }
        ids(&offers).iter().map(|id| id.strip_prefix("search:").unwrap().to_string()).collect()
    }

    #[test]
    fn what_can_be_done_with_each_kind_of_result() {
        let r = kept();
        let all = ["nickname", "shortcut", "push-down"];
        let (texts, patterns) = (Texts::new(Ok(now_with(&[("note", "x"), ("site", "https://a.b/?key=1")])), r), Patterns(r));
        let link = crate::patterns::matching(r, "https://youtu.be/jNQXAC9IVRw").remove(0);
        let link = patterns.resolve(&crate::patterns::item_id(&link.0.meta, &link.1)).unwrap();
        for (what, item, own) in [
            ("a file", file(r"C:\none\a.txt", false), vec!["open", "reveal", "pin", "favorite-folder"]),
            ("a program", file(r"C:\none\a.exe", false), vec!["open", "reveal", "admin", "pin", "favorite-folder"]),
            ("a video", file(r"C:\none\a.mp4", false), vec!["open", "reveal", "convert", "pin", "favorite-folder"]),
            ("a folder", file(r"C:\none\a.mp4", true), vec!["open", "reveal", "pin", "favorite-folder"]),
            ("a .url", file(r"C:\none\a.url", false), vec!["open", "reveal", "copy-url", "pin", "favorite-folder"]),
            ("a website's app", app(Some("https://a.b"), false), vec!["open", "copy-url", "pin"]),
            ("a program's app", app(Some(r"C:\none\a.exe"), false), vec!["open", "reveal", "admin", "pin"]),
            ("a store app", app(None, true), vec!["open", "reveal", "pin"]),
            ("an app of no file", app(None, false), vec!["open", "pin"]),
            ("a command", Actions(r).resolve("action:zed").unwrap(), vec!["open", "pin"]),
            ("a mode", Actions(r).resolve("action:clipboard").unwrap(), vec!["open", "pin"]),
            ("a link's command", link, vec!["open", "copy-url", "pin"]),
            ("a saved text", texts.resolve("saved:1-1").unwrap(), vec!["open", "pin"]),
            ("a saved link", texts.resolve("saved:2-1").unwrap(), vec!["open", "copy-url", "pin"]),
        ] {
            let mut want: Vec<_> = own.into_iter().chain(all).map(String::from).collect();
            want.sort_by_key(|id| ROWS.iter().position(|r| r.id.strip_prefix("search:") == Some(id)));
            assert_eq!(offered_for(r, item), want, "{what}");
        }
        // Not a result.
        assert_eq!(offered_for(r, start(Path::new(r"C:\nowhere\Everything.exe"))), ["open"]);
    }

    #[test]
    fn every_saved_kind_opens_and_no_more() {
        let r = kept();
        for icon in ["copy", "file-image", "file", "file-text"] {
            let item = Item::new(SOURCE, "action", "saved:1-1".into(), "note".into(), String::new(), 0, Arc::new(ActionHit { icon: icon.into(), text: None }));
            assert_eq!(offered_for(r, item), ["open", "pin", "nickname", "shortcut", "push-down"], "{icon}");
        }
    }

    /// Of a source that says no more than how to open (`sources::open_only`).
    #[test]
    fn enter_asks_the_owner_and_the_outcome_is_heard() {
        let r = commands();
        for (outcome, then) in [(LaunchOutcome::Opened, Ok(After::Opened)), (LaunchOutcome::Declined, Ok(After::Stay)), (LaunchOutcome::Failed("no water".into()), Err("no water"))] {
            let sources = open_only::some(outcome);
            let it = open_only::searched(&sources).items.remove(0).item;
            let offers = offers(&r, &sources, &target(it), "");
            keys_agree(&r, Place::Search, &offers);
            let Act::Work(open) = &offers.iter().find(|o| o.meta.id == OPEN).unwrap().act else { panic!() };
            assert_eq!(open().map_err(|p| p.text), then.map_err(String::from));
        }
    }

    #[test]
    fn nothing_is_made_up_for_a_source_that_only_opens() {
        let (r, sources) = (commands(), open_only::some(LaunchOutcome::Opened));
        let it = open_only::searched(&sources).items.remove(0).item;
        assert!(!sources.is_lasting(&it)); // so it's refused a shortcut, and isn't in the picker
        assert!(sources.files(&it).is_empty() && sources.preview(&it).is_none());
        assert_eq!(ids(&offers(&r, &sources, &target(it.clone()), "")), [OPEN, PIN, NICKNAME, SHORTCUT, PUSH_DOWN]);
        // Without it, only what the bar does.
        assert_eq!(ids(&offers(&r, &Sources::default(), &target(it), "")), [PIN, NICKNAME, SHORTCUT, PUSH_DOWN]);
    }

    #[test]
    fn labels_say_what_is_done_next() {
        let r = commands();
        let mut t = target(file(r"C:\a\b.txt", false));
        let said = |t: &Target| -> Vec<String> { offers(&r, &Sources::default(), t, "").iter().map(|o| o.label().to_string()).collect() };
        assert_eq!(said(&t), ["Pin to the top", "Give a nickname", "Set a shortcut", "Favor its folder", "Push to the back"]);
        let mut b = Bias::default();
        b.set_buried(saved(&t.item), true);
        super::super::names::add_in(&mut b, &saved(&t.item), "n").unwrap();
        b.set_favorite_folder(r"C:\a", true);
        (t.shown, t.picked) = (Arc::new(b.clone()), true);
        assert_eq!(said(&t), ["Pin to the top", "Change nickname", "Set a shortcut", "Stop favoring its folder", "Stop pushing down", "Reset its rank"]);
        b.set_pinned(saved(&t.item), true);
        t.shown = Arc::new(b);
        assert_eq!(said(&t)[0], "Unpin");
    }

    /// The menu says "Pin to the top", so it never unpins; the same for the
    /// others, and the other way around.
    #[test]
    fn an_action_does_what_its_label_said() {
        let blank = target(file(r"C:\a\b.txt", false)); // as after a failed read
        for id in [PIN, PUSH_DOWN, FAVORITE] {
            let mut done = Bias::default();
            done.set_pinned(saved(&file(r"C:\other", false)), true);
            let undone = done.clone();
            flip(&mut done, id, &blank).unwrap();
            assert_ne!(done, undone, "{id}");
            let mut b = done.clone();
            flip(&mut b, id, &blank).unwrap(); // it's so already
            assert_eq!(b, done, "{id}");
            let shown = Target { shown: Arc::new(done.clone()), ..blank.clone() };
            flip(&mut b, id, &shown).unwrap();
            assert_eq!(b, undone, "{id}");
            flip(&mut b, id, &shown).unwrap(); // undone already
            assert_eq!(b, undone, "{id}");
        }
        assert!(flip(&mut Bias::default(), RESET, &blank).is_err());
    }

    /// The row is another thing by the time the menu's entry is picked.
    #[test]
    fn what_changed_meanwhile_is_refused() {
        let r = commands();
        let (menu, now) = (offers(&r, &Sources::default(), &target(file(r"C:\a.mp4", false)), ""), offers(&r, &Sources::default(), &target(file(r"C:\a.mp4", true)), ""));
        let convert = menu.iter().find(|o| o.meta.id == CONVERT).unwrap();
        assert!(matches!(convert.act, Act::Host));
        assert_eq!(crate::spotlight::keys::by_label(&now, convert).err().unwrap().text, "\"Convert\" can't be done here.");
        assert!(offered(&now, &convert.meta).is_err());
    }

    /// The address is read when it's asked for, by the reader the target has.
    #[test]
    fn a_file_with_no_address_says_so_when_asked() {
        let r = commands();
        let mut t = target(file(r"C:\none\a.url", false));
        for (read, why) in [((|_| Ok(b"[InternetShortcut]\nURL=steam://run/1".to_vec())) as Read, "x has no URL."), (|_| Err(std::io::ErrorKind::NotFound.into()), "Could not read x")] {
            t.read = read;
            let offers = offers(&r, &Sources::default(), &t, "");
            let Act::Work(work) = &offers.iter().find(|o| o.meta.id == "search:copy-url").unwrap().act else { panic!() };
            let said = work().unwrap_err().text;
            assert!(said.starts_with(why), "{said}");
        }
    }

    /// The bar shows an item, and Settings removes it or gives it another name.
    #[test]
    fn a_saved_item_that_was_removed_is_refused_and_one_that_was_renamed_is_the_same() {
        use crate::spotlight::bias::tests::Fixture;
        use crate::spotlight::names::NameError;
        let list = || Ok(now_with(&[("mail", "x")]));
        let shown = now_with(&[("m", "x"), ("gone", "y")]);
        let (renamed, removed) = (shown.items[0].item_ref(), shown.items[1].item_ref());
        assert_eq!(still_there(&renamed, list), Ok(()));
        assert!(still_there(&removed, list).unwrap_err().contains("was removed"));
        // Unreadable isn't "there", nor "gone".
        assert_eq!(still_there(&renamed, || Err("unreadable".into())), Err("unreadable".into()));
        // Others don't ask.
        assert_eq!(still_there(&saved(&file(r"C:\a", false)), || panic!("asked")), Ok(()));

        // As the bar does it, in the edit itself.
        let dir = Fixture::new("renamed");
        let item = |of: &ItemRef| Item::new(SOURCE, "action", of.id.clone(), of.title.clone(), String::new(), 0, Arc::new(()));
        let flipped = |stale: &Target, id| {
            dir.try_update::<String>(|b| {
                still_there(&saved(&stale.item), list)?;
                flip(b, id, stale)
            })
        };
        // The pin made before Settings saved the new name, or after, is on it.
        flipped(&target(item(&renamed)), PIN).unwrap();
        let now: Now = list().unwrap();
        assert_eq!(now.of_ref(&dir.load().pinned[0].id).unwrap().name, "mail");
        let before = dir.bytes();
        let stale = target(item(&removed));
        assert!([PIN, PUSH_DOWN].iter().all(|id| flipped(&stale, id).is_err()));
        let named = name_box(&stale.item, &Bias::default()).save("nick", |edit| {
            dir.try_update(|b| {
                still_there(&removed, list)?;
                edit(b)
            })
        });
        assert!(matches!(named, Err(NameError::File(_))));
        assert_eq!(dir.bytes(), before);
    }

    #[test]
    fn nicknames_keep_the_rules() {
        use crate::spotlight::names::tests::World;
        let item = file(r"C:\a", false);
        let world = |name| World::new(name, saved(&item));
        world("bar-add").check_adds(|| name_box(&item, &Bias::default()));
        world("bar-edit").check_edits(|b, nick| {
            // It opens with the first one: that's to be this one.
            let mut b = b.clone();
            b.nicks.sort_by_key(|n| n.nick != nick);
            name_box(&item, &b)
        });
    }
}
