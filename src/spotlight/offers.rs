//! What can be done with a search result: what its source does (open it, show it
//! in its folder, …) and what the bar does with any. The row's menu, the keys and
//! the hints all go by it.

use super::bias::Bias;
use super::history;
use super::keys::{key, offers as of_table, register_rows, Can, Row};
use super::names::NameBox;
use crate::core::commands::Offer;
use crate::base::refs::SEARCH;
use crate::core::refs::{ItemRef, Place};
use crate::core::registry::Registry;
use crate::core::steps;
use crate::search::item::Item;
use crate::search::registry::Sources;
use crate::search::source::{Preview, ADMIN, COPY_URL, OPEN, REVEAL};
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
    /// The file or folder it is, if it's one.
    pub file: Option<Preview>,
}

impl Target {
    pub fn new(item: Item, shown: Arc<Bias>, sources: &Sources) -> Target {
        let (picked, file) = (history::picked(&item.id), sources.preview(&item));
        Target { item, shown, picked, file }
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

/// In the menu's order, and Settings'. The text steps, which saved items offer,
/// come in at [`STEPS_AT`].
static ROWS: [Row<Target>; 11] = [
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
        title: "Run as administrator",
        subtitle: "A program or a script, after Windows asks",
        keywords: "elevated open uac",
        icon: "shield",
        key: key(MOD_CONTROL | MOD_SHIFT, VK_RETURN),
        late: false,
        offer: |_| None,
    },
    Row {
        id: CONVERT,
        title: "Convert",
        subtitle: "A video, an image, an audio file or a PDF into something else",
        keywords: "format compress resize trim",
        icon: "refresh-cw",
        key: None,
        late: true,
        offer: |t| t.file.as_ref().is_some_and(|f| !f.is_dir && crate::convert_ui::takes(&f.path)).then(Can::host),
    },
    Row {
        id: COPY_URL,
        title: "Copy URL",
        subtitle: "The web address the result opens",
        keywords: "link address clipboard",
        icon: "link",
        key: key(MOD_CONTROL | MOD_SHIFT, VK_C),
        late: true,
        offer: |_| None,
    },
    Row {
        id: PIN,
        title: "Pin",
        subtitle: "First, while the search matches it",
        keywords: "favorite top unpin",
        icon: "pin",
        key: key(MOD_CONTROL, VK_P),
        late: false,
        offer: |t| Some(Can::host().called(pin_label(&t.item, &t.shown))),
    },
    Row {
        id: NICKNAME,
        title: "Alias",
        subtitle: "A short name that finds it",
        keywords: "nickname name tag",
        icon: "tag",
        key: key(MOD_CONTROL, VK_N),
        late: false,
        offer: |t| Some(Can::host().called(if t.shown.nicks_of(&t.item.id).next().is_some() { "Change alias" } else { "Add alias" })),
    },
    Row {
        id: SHORTCUT,
        title: "Shortcut",
        subtitle: "Keys that open it from anywhere",
        keywords: "hotkey keyboard binding",
        icon: "keyboard",
        key: key(MOD_CONTROL, VK_K),
        late: false,
        offer: |_| Some(Can::host().called("Set a shortcut")),
    },
    Row {
        id: FAVORITE,
        title: "Rank its folder higher",
        subtitle: "Everything in that folder comes higher in the results",
        keywords: "favorite favor boost directory",
        icon: "folder-heart",
        key: key(MOD_CONTROL, VK_F),
        late: false,
        offer: |t| {
            let folder = folder_of(t)?;
            Some(Can::host().called(if t.shown.is_favorite_folder(&folder) { "Stop ranking its folder higher" } else { "Rank its folder higher" }))
        },
    },
    Row {
        id: PUSH_DOWN,
        title: "Rank lower",
        subtitle: "It comes further down in the results",
        keywords: "push down back bury hide",
        icon: "arrow-down",
        key: key(MOD_CONTROL, VK_B),
        late: false,
        offer: |t| Some(Can::host().called(if t.shown.is_buried(&t.item.id) { "Stop ranking lower" } else { "Rank lower" })),
    },
    Row {
        id: RESET,
        title: "Reset ranking",
        subtitle: "Forget how often you picked it",
        keywords: "history clear picks",
        icon: "rotate-ccw",
        key: key(MOD_CONTROL, VK_R),
        late: false,
        offer: |t| t.picked.then(|| Can::host().called("Reset its ranking")),
    },
];

/// After those that open or copy.
const STEPS_AT: usize = 5;

/// As each process starts.
pub fn register(to: &Registry) {
    register_rows(to, &ROWS[..STEPS_AT]);
    steps::register(to, SEARCH);
    register_rows(to, &ROWS[STEPS_AT..]);
}

/// All of it, by its source and by the bar, in the commands' order. `query`: the
/// search it was found with. Without its source, only the bar's.
pub fn offers(commands: &Registry, sources: &Sources, target: &Target, query: &str) -> Vec<Offer> {
    let mut all = sources.offers(commands, &target.item, query);
    all.extend(of_table(commands, &ROWS, target));
    let order = commands.of(Place::Search);
    all.sort_by_key(|o| order.iter().position(|c| c.meta.id == o.meta.id));
    all
}

/// What the row's own button says, too.
pub fn pin_label(item: &Item, shown: &Bias) -> &'static str {
    if shown.pin_index(&item.id).is_some() { "Unpin" } else { "Pin to the top" }
}

/// The folder a result's "favorite folder" means: a folder itself, or a
/// file's parent. None for things that aren't files.
fn folder_of(t: &Target) -> Option<String> {
    let file = t.file.as_ref()?;
    let dir = if file.is_dir { Some(file.path.as_path()) } else { file.path.parent() };
    dir.map(|d| d.display().to_string())
}

pub fn saved(item: &Item) -> ItemRef {
    ItemRef { source: item.source.to_string(), id: item.id.clone(), title: item.title.clone() }
}

/// Pins it, pushes it down or favors its folder, or undoes that: the opposite of
/// what the user saw, so what the label said, whatever the file (`b`) says.
pub fn flip(b: &mut Bias, id: &str, target @ Target { item, shown, .. }: &Target) -> Result<(), String> {
    match id {
        PIN => b.set_pinned(saved(item), shown.pin_index(&item.id).is_none()),
        PUSH_DOWN => b.set_buried(saved(item), !shown.is_buried(&item.id)),
        FAVORITE => {
            let folder = folder_of(target).ok_or("It isn't in a folder.")?;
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
    use crate::core::commands::{offered, Act, After};
    use crate::features::saved::still_there;
    use crate::saved_texts::tests::now_with;
    use crate::saved_texts::{Now, SOURCE};
    use crate::features::saved::search::Texts;
    use crate::platform::shell::LaunchOutcome;
    use crate::spotlight::keys::tests::{commands, ids, keys_agree};
    use crate::search::engine::{self, Outcome};
    use crate::search::fake::{self, Clock};
    use crate::search::item::Query;
    use crate::search::rank::Relevance;
    use crate::search::source::{Activation, Answer, Source};
    use crate::spotlight::sources::actions::Actions;
    use crate::spotlight::sources::apps::{sample as app, Apps};
    use crate::spotlight::sources::everything::{sample as file, Everything};
    use crate::spotlight::sources::patterns::Patterns;
    use std::sync::atomic::AtomicBool;

    /// The source of files, which fails the test if an offer reads one.
    fn files(commands: &'static Registry) -> Everything<'static> {
        Everything::new(r"C:\nowhere\Everything.exe", commands).reading(|_| panic!("an offer read the disk"))
    }

    fn target(item: Item) -> Target {
        let file = files(crate::core::registry::shared()).preview(&item);
        Target { item, shown: Arc::default(), picked: false, file }
    }

    /// The commands, for sources to keep.
    fn kept() -> &'static Registry {
        Box::leak(Box::new(commands()))
    }

    /// The ids without "search:", and that keys agree.
    fn offered_for(commands: &'static Registry, item: Item) -> Vec<String> {
        let texts = Texts::new(Ok(now_with(&[("note", "x"), ("site", "https://a.b/?key=1")])), commands);
        let sources = Sources::new([Arc::new(files(commands)) as _, Arc::new(Apps(commands)) as _, Arc::new(Actions(commands)) as _, Arc::new(Patterns(commands)) as _, Arc::new(texts) as _]);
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
            ("a saved text", texts.resolve("saved:1-1").unwrap(), vec!["open", "copy-cleaned", "copy-shouted", "pin"]),
            ("a saved link", texts.resolve("saved:2-1").unwrap(), vec!["open", "copy-url", "pin"]),
        ] {
            let mut want: Vec<_> = own.into_iter().chain(all).map(String::from).collect();
            let order: Vec<_> = r.of(Place::Search).iter().map(|c| c.meta.id.clone()).collect();
            want.sort_by_key(|id| order.iter().position(|o| o.strip_prefix("search:") == Some(id)));
            assert_eq!(offered_for(r, item), want, "{what}");
        }
    }

    /// A source with a name, a search and a way to open what it finds, as a
    /// plugin's may be.
    struct OpenOnly(LaunchOutcome);

    impl Source for OpenOnly {
        fn name(&self) -> &str {
            "plugin"
        }

        fn search(&self, _: &Query, _: &AtomicBool) -> Answer {
            Ok(vec![fake::item("plugin", "water the plants")])
        }

        fn activate(&self, _: &Item, _: Activation) -> LaunchOutcome {
            self.0.clone()
        }
    }

    #[test]
    fn a_source_that_only_opens_is_enough() {
        let r = commands();
        for (outcome, then) in [(LaunchOutcome::Opened, Ok(After::Opened)), (LaunchOutcome::Declined, Ok(After::Stay)), (LaunchOutcome::Failed("no water".into()), Err("no water"))] {
            let sources = Sources::new([Arc::new(OpenOnly(outcome)) as Arc<dyn Source>]);
            let (mut found, clock) = (Outcome::empty(), Clock::default());
            let search = engine::Search::new(sources.clone(), "water".into(), 9, Arc::default(), clock.clone());
            clock.follow(search, |_, _, answers| found = engine::merge("water", answers.iter().flatten(), &sources, &Relevance, 9, |_| true));
            let it = found.items.remove(0).item;
            assert!(!sources.is_lasting(&it)); // so it's refused a shortcut, and isn't in the picker
            assert!(sources.files(&it).is_empty() && sources.preview(&it).is_none());
            let offers = offers(&r, &sources, &target(it), "");
            assert_eq!(ids(&offers), [OPEN, PIN, NICKNAME, SHORTCUT, PUSH_DOWN]);
            keys_agree(&r, Place::Search, &offers);
            let Act::Work(open) = &offers[0].act else { panic!() };
            assert_eq!(open().map_err(|p| p.text), then.map_err(String::from));
        }
    }

    #[test]
    fn labels_say_what_is_done_next() {
        let r = commands();
        let mut t = target(file(r"C:\a\b.txt", false));
        let said = |t: &Target| -> Vec<String> { offers(&r, &Sources::default(), t, "").iter().map(|o| o.label().to_string()).collect() };
        assert_eq!(said(&t), ["Pin to the top", "Add alias", "Set a shortcut", "Rank its folder higher", "Rank lower"]);
        let mut b = Bias::default();
        b.set_buried(saved(&t.item), true);
        super::super::names::add_in(&mut b, &saved(&t.item), "n").unwrap();
        b.set_favorite_folder(r"C:\a", true);
        (t.shown, t.picked) = (Arc::new(b.clone()), true);
        assert_eq!(said(&t), ["Pin to the top", "Change alias", "Set a shortcut", "Stop ranking its folder higher", "Stop ranking lower", "Reset its ranking"]);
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

    /// The bar shows an item, and Settings removes it or gives it another name.
    #[test]
    fn a_saved_item_that_was_removed_is_refused_and_one_that_was_renamed_is_the_same() {
        use crate::spotlight::bias::tests::Fixture;
        use crate::spotlight::names::NameError;
        let list = || Ok(now_with(&[("mail", "x")]));
        let shown = now_with(&[("m", "x"), ("gone", "y")]);
        let (renamed, removed) = (shown.items[0].item_ref(), shown.items[1].item_ref());
        assert_eq!(still_there(&renamed, list), Ok(()));
        assert!(still_there(&removed, list).unwrap_err().contains("was deleted"));
        // Unreadable isn't "there", nor "gone".
        assert_eq!(still_there(&renamed, || Err("unreadable".into())), Err("unreadable".into()));
        // Others don't ask.
        assert_eq!(still_there(&saved(&file(r"C:\a", false)), || panic!("asked")), Ok(()));

        // As the bar does it, in the edit itself.
        let dir = Fixture::new("renamed");
        let item = |of: &ItemRef| Item::new(SOURCE, of.id.clone(), of.title.clone(), String::new(), 0, Arc::new(()));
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
