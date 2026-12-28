//! The interruption matrix: whatever stops the move, and wherever, starting
//! again comes to the same files.

use super::backup::FOLDER;
use super::*;
use crate::base::gate::tests::REQUIRED;
use crate::base::storage::cut::{self, How};
use crate::clipboard::store as clips;
use crate::saved_texts::store::tests::{folder, formatted, image, long, paths, Temp};
use crate::saved_texts::store::Store;
use crate::saved_texts::legacy::old::{line as line_of, SavedText};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt as _;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::LazyLock;

/// In the order they're put in place.
const FOUR: [&str; 4] = [INDEX, BIAS, HISTORY, INI];

fn mover(root: &Path) -> Mover {
    Mover { root: root.into(), patience: Duration::from_millis(100) }
}

fn run(root: &Path) -> Outcome {
    mover(root).run(true, || true)
}

/// Runs it as if it were a process of its own, which `cut` may end. None if so.
fn start(root: &Path) -> Option<Outcome> {
    catch_unwind(AssertUnwindSafe(|| run(root))).ok()
}

fn restore(root: &Path) -> Option<Result<Replaced, Why>> {
    catch_unwind(AssertUnwindSafe(|| mover(root).restore())).ok()
}

/// Files by their path from a folder.
type Tree = BTreeMap<String, Vec<u8>>;

/// Everything in the folder but locks and what a killed save left half written.
fn tree(root: &Path) -> Tree {
    fn into(dir: &Path, before: &str, all: &mut Tree) {
        for f in fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let name = format!("{before}{}", f.file_name().into_string().unwrap());
            if f.path().is_dir() {
                into(&f.path(), &format!("{name}/"), all);
            } else if !name.ends_with(".lock") && !name.ends_with(".tmp") && !name.contains(".tmp.") {
                all.insert(name, fs::read(f.path()).unwrap());
            }
        }
    }
    let mut all = Tree::new();
    into(root, "", &mut all);
    all
}

/// Without the journal and the backups: what the user has.
fn live(root: &Path) -> Tree {
    let mut all = tree(root);
    all.retain(|name, _| !name.starts_with(FOLDER) && name != gate::JOURNAL);
    all
}

/// A folder of its own: tests run side by side.
fn copy(from: &Tree, name: &str) -> Temp {
    cut::dont_sync(); // but the one in another process does
    static MADE: AtomicUsize = AtomicUsize::new(0);
    let t = folder(&format!("{name}-{}", MADE.fetch_add(1, Relaxed)));
    for (f, bytes) in from {
        let to = t.0.join(f);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::write(to, bytes).unwrap();
    }
    t
}

fn of(files: &[(&str, &str)]) -> Tree {
    files.iter().map(|(f, text)| (f.to_string(), text.as_bytes().to_vec())).collect()
}

fn text(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).unwrap()
}

/// Whatever there is so far, all of [`everything`] can be shown and copied, and
/// what points at an item finds it, whether that file is a new one or not.
fn shows_all(root: &Path, at: &str) {
    let now = mover(root).now().unwrap();
    let names: Vec<_> = now.items.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["notes", "Notes", "notes", "שלום", "sign", "long", "image", "files"], "{at}");
    assert!(now.items.iter().all(SavedItem::is_set), "{at}");
    // The shortcut, the pin, and a rank.
    for (file, before, name) in [(INI, "shortcut=3,78\ttexts\t", "notes"), (BIAS, "pin\ttexts\t", "image"), (HISTORY, "1\tno\t", "long")] {
        let text = text(root, file);
        let id = text.split_once(before).unwrap().1.split(['\t', '\n']).next().unwrap();
        assert_eq!(now.of_ref(id).map(|t| t.name.as_str()), Some(name), "{at}");
    }
    assert!(now.of_ref("text:gone").is_none(), "{at}");
}

/// The backups there are, whole or not.
fn backups(root: &Path) -> Vec<String> {
    let mut all: Vec<_> = fs::read_dir(root.join(FOLDER)).into_iter().flatten().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
    all.sort();
    all
}

/// The user's files, with the ids by the items' order: they're others each time
/// it begins.
fn by_order(root: &Path) -> Tree {
    let mut all = live(root);
    let items = store::read(&root.join(SAVED)).unwrap().unwrap();
    for file in FOUR {
        let Some(bytes) = all.get_mut(file) else { continue };
        let mut text = String::from_utf8(bytes.clone()).unwrap();
        for (i, t) in items.iter().enumerate() {
            text = text.replace(t.id.as_str(), &format!("#{i}#"));
        }
        *bytes = text.into_bytes();
    }
    all
}

/// Every kind of item and reference, and the same words where they mean nothing.
fn everything() -> Tree {
    static ONCE: LazyLock<Tree> = LazyLock::new(make_everything);
    ONCE.clone()
}

fn make_everything() -> Tree {
    let t = copy(&Tree::new(), "move-fixture");
    let saved = t.0.join(SAVED);
    let kept = |name: &str, new| {
        let (text, copy) = store::made(clips::write_to(new, saved.clone()).unwrap());
        SavedText { name: name.into(), text, copy }
    };
    let plain = SavedText::plain;
    let items = [
        plain("notes", "text:notes and key=a=b"),
        plain("Notes", "another by its case"),
        plain("notes", "a third"),
        plain("שלום", "one\ntwo\t\"three\"  "),
        kept("sign", formatted("Best,\r\nBar")),
        kept("long", long("ש")),
        kept("image", image()),
        kept("files", paths()),
    ];
    let lines: String = items.iter().map(|t| line_of(t) + "\r\n").collect();
    let ini = format!(
        "\u{feff}; drawer settings, text:notes\r\nclipboard_keep=500\r\nvision_key=hush\r\n{lines}from_the_future=text:notes\r\n\
         shortcut=3,78\ttexts\ttext:notes\ttext:notes\r\nshortcut=3,79\ttexts\ttext:gone\tgone\r\nshortcut=3,80\tapps\tnotepad\ttext:notes\r\n\
         shortcut_off=game.exe\ttext:NOTES\r\nshortcut_off=text:notes\ttext:image"
    );
    let bias = "pin\ttexts\ttext:image\ttext:notes\nbury\ttexts\ttext:files\ttext:notes\nnick\ttext:notes\ttexts\ttext:sign\ttext:notes\ttext:notes\n\
                nick\tjot\ttexts\ttext:שלום\nfavorite-folder\ttext:notes\nburied-folder\t\\node_modules\\\npin\ttexts\ttext:gone\n";
    // More than ordinary use keeps, and that stays so.
    let many: String = (0..2500).map(|n| format!("1\tq{n}\tC:\\{n}.txt\n")).collect();
    let history = format!("5\t\ttext:notes\n2\t\ttext:NOTES\n3\ttext:notes\ttext:notes\n1\tno\ttext:long\n4\t\ttext:gone\n9\t\tnotepad\n{many}");
    for (file, text) in [(INI, ini), (BIAS, bias.into()), (HISTORY, history)] {
        fs::write(t.0.join(file), text).unwrap();
    }
    fs::write(saved.join("mine.txt"), "text:notes").unwrap();
    fs::create_dir(saved.join("more")).unwrap();
    fs::write(saved.join("more").join("empty"), "").unwrap();
    fs::write(t.0.join("drawer-searches.txt"), "text:notes\n").unwrap();
    tree(&t.0)
}

/// What an uninterrupted move of that comes to.
fn moved() -> Tree {
    static ONCE: LazyLock<Tree> = LazyLock::new(|| {
        let t = copy(&everything(), "move-whole");
        let Outcome::Moved(m) = run(&t.0) else { panic!() };
        assert_eq!((m.items, m.missing), (8, 3));
        by_order(&t.0)
    });
    ONCE.clone()
}

fn kind(o: Outcome) -> &'static str {
    match o {
        Outcome::Blocked { why, .. } => why.kind,
        o => panic!("{o:?}"),
    }
}

fn button(o: &Outcome) -> Option<Button> {
    o.notice().unwrap().0.button
}

/// Whether the four files can be edited, in a build that moves the items.
fn writable(root: &Path) -> bool {
    REQUIRED.set(true);
    let all = FOUR.map(|file| match storage::edit(&root.join(file), |_| Err("reached".into())) {
        Err(StorageError::Refused(why)) => why == "reached",
        other => panic!("{other:?}"),
    });
    REQUIRED.set(false);
    assert!(all.iter().all(|w| *w == all[0]));
    all[0]
}

#[test]
fn everything_moves_and_what_points_at_it_follows() {
    let before = everything();
    let t = copy(&before, "move-all");
    let root = &t.0;
    assert!(!writable(root));
    let Outcome::Moved(m) = run(root) else { panic!() };
    let items = store::read(&root.join(SAVED)).unwrap().unwrap();
    let id = |n: usize| items[n].id.to_ref();
    assert_eq!(items.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["notes", "Notes", "notes", "שלום", "sign", "long", "image", "files"]);
    assert_eq!((items[3].text.0.as_str(), items[4].text.0.as_str()), ("one\ntwo\t\"three\"  ", "Best,\nBar"));
    let (notes, image) = (id(0), id(6));
    assert_eq!(text(root, INI), format!(
        "\u{feff}; drawer settings, text:notes\r\nclipboard_keep=500\r\nvision_key=hush\r\nfrom_the_future=text:notes\r\n\
         shortcut=3,78\ttexts\t{notes}\ttext:notes\r\nshortcut=3,79\ttexts\ttext:gone\tgone\r\nshortcut=3,80\tapps\tnotepad\ttext:notes\r\n\
         shortcut_off=game.exe\t{notes}\r\nshortcut_off=text:notes\t{image}"
    ));
    assert_eq!(text(root, BIAS), format!(
        "pin\ttexts\t{image}\ttext:notes\nbury\ttexts\t{}\ttext:notes\nnick\ttext:notes\ttexts\t{}\ttext:notes\ttext:notes\n\
         nick\tjot\ttexts\t{}\nfavorite-folder\ttext:notes\nburied-folder\t\\node_modules\\\npin\ttexts\ttext:gone\n",
        id(7), id(4), id(3)
    ));
    let ranks = text(root, HISTORY);
    assert!(ranks.starts_with(&format!("7\t\t{notes}\n3\ttext:notes\t{notes}\n1\tno\t{}\n4\t\ttext:gone\n9\t\tnotepad\n1\tq0\t", id(5))));
    assert_eq!(ranks.lines().count(), 2505);
    // Nothing else changed, and the backup is all there was.
    let after = live(root);
    assert!(before.iter().filter(|(f, _)| !FOUR.contains(&f.as_str())).all(|(f, b)| after[f] == *b) && after.len() == before.len() + 1);
    assert_eq!(backups(root).len(), 1);
    let mut kept = tree(&m.backup);
    assert!(kept.remove("manifest.json").is_some());
    let mut ours = before.clone();
    ours.remove("drawer-searches.txt");
    assert!(kept == ours);
    assert!(!text(root, gate::JOURNAL).contains("notes")); // no name is left there

    // It isn't done twice, whatever the user changes since.
    assert!(writable(root));
    let mut s = Store::open(root.join(SAVED), store::Saved).unwrap();
    s.save(store::Name::Typed("new".into()), store::What::Text("x".into())).outcome.whole().unwrap();
    s.rename(&items[0].id, "other").outcome.whole().unwrap();
    s.remove(items[6].id.as_str()).outcome.whole().unwrap();
    fs::write(root.join(INI), "clipboard_keep=9\n; saved_text=not one\tx\n").unwrap();
    let now = tree(root);
    for enabled in [true, false] {
        assert!(matches!(mover(root).run(enabled, || panic!("nobody has to end for this")), Outcome::Done));
    }
    assert!(tree(root) == now);
}

/// Calls `one` for each step it can be cut off at, in both ways, until it says
/// there was no such step. Some at a time, each on a thread of its own, as
/// that's what `cut` goes by.
fn every_step(one: impl Fn(How, usize) -> bool + Sync) {
    const AT_ONCE: usize = 4;
    let one = &one;
    std::thread::scope(|s| {
        for how in [How::Kill, How::Error] {
            for from in 0..AT_ONCE {
                s.spawn(move || (from..).step_by(AT_ONCE).take_while(|step| one(how, *step)).count());
            }
        }
    });
}

/// Cuts it off at every step there is, in two ways, and once more while it goes
/// on. Whatever was reached, the next start comes to the same files.
#[test]
fn cut_off_anywhere_it_comes_to_the_same() {
    let before = everything();
    let whole = moved();
    let four = |all: &Tree| FOUR.map(|f| all.get(f).cloned());
    let old = four(&before);
    let ids = |root: &Path| store::read(&root.join(SAVED)).unwrap().map(|all| all.into_iter().map(|t| t.id).collect::<Vec<_>>());
    let begun = AtomicUsize::new(0);
    every_step(|how, step| {
        let t = copy(&before, "move-cut");
        let root = &t.0;
        cut::after(step, how);
        let first = start(root);
        if cut::not_reached() {
            assert!(matches!(first, Some(Outcome::Moved(_))));
            assert!(step > 60, "{step}");
            return false;
        }
        let at = format!("{how:?} at {step}");
        assert!(matches!(first, None | Some(Outcome::Blocked { .. })), "{at}: {first:?}");
        let journal = mover(root).journal().unwrap();
        let done = journal.as_ref().is_some_and(|j| j.state == State::Done);
        assert_eq!(writable(root), done, "{at}");
        // They go in order, and each is whole.
        let now = four(&live(root));
        let new = now.iter().zip(&old).take_while(|(now, old)| now != old).count();
        assert!(now[new..] == old[new..] && (new == 0 || journal.is_some()), "{at}");
        let first_backup = journal.as_ref().map(|j| {
            begun.fetch_add(1, Relaxed);
            let name = j.backup.clone().unwrap();
            assert!(Backup::open(root, &name).unwrap().set().unwrap().ini == old[3], "{at}");
            (tree(&root.join(FOLDER).join(&name)), name)
        });
        let seen = ids(root);
        // Who only reads gets all of it, whatever there is so far.
        let view = mover(root).view().unwrap();
        assert_eq!(view.is_some(), journal.is_some() && !done, "{at}");
        shows_all(root, &at);

        cut::after(step * 7 % 50, how);
        start(root);
        cut::not_reached();
        let last = run(root);
        assert!(matches!(last, Outcome::Moved(_) | Outcome::Done), "{at}: {last:?}");
        assert!(by_order(root) == whole, "{at}");
        assert!(seen.is_none() || seen == ids(root), "{at}");
        if let Some(v) = view {
            let now = live(root);
            assert!(v.files.ini.as_ref() == now.get(INI) && v.files.bias.as_ref() == now.get(BIAS) && v.files.history.as_ref() == now.get(HISTORY), "{at}");
            assert_eq!(Some(v.items.iter().map(|t| t.id.clone()).collect()), ids(root), "{at}");
        }
        if let Some((was, name)) = first_backup {
            assert!(tree(&root.join(FOLDER).join(&name)) == was, "{at}");
            assert_eq!(mover(root).journal().unwrap().unwrap().backup, Some(name), "{at}");
        }
        assert!(writable(root));
        let now = tree(root);
        assert!(matches!(run(root), Outcome::Done) && tree(root) == now, "{at}");
        true
    });
    assert!(begun.into_inner() > 30);
}

const CHILD: &str = "DRAWER_MOVE_CHILD";

/// What the next test runs in others; nothing by itself.
#[test]
fn moves_in_another_process() {
    let Ok(said) = std::env::var(CHILD) else { return };
    let (step, root) = said.split_once(' ').unwrap();
    cut::after(step.parse().unwrap(), How::Exit);
    run(Path::new(root));
}

/// The same with processes that do end there: Windows lets go of their locks.
#[test]
fn a_process_that_ends_leaves_nothing_in_the_way() {
    use std::os::windows::process::CommandExt as _;
    let before = everything();
    let whole = moved();
    let test = concat!(module_path!(), "::moves_in_another_process").split_once("::").unwrap().1;
    for step in (3..).step_by(9) {
        let t = copy(&before, "move-ended");
        let ended = std::process::Command::new(std::env::current_exe().unwrap())
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .args(["--exact", test])
            .env(CHILD, format!("{step} {}", t.0.display()))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(matches!(run(&t.0), Outcome::Moved(_) | Outcome::Done), "{step}");
        assert!(by_order(&t.0) == whole, "{step}");
        if ended.success() {
            assert!(step > 60);
            break;
        }
        assert_eq!(ended.code(), Some(9));
    }
}

#[test]
fn what_is_damaged_stops_it_before_anything_changes() {
    let before = everything();
    let line = |n: usize| format!("ine {n} ");
    let png = before.keys().find(|f| f.ends_with(".png") && !f.contains(".view") && !f.contains(".icon")).unwrap().clone();
    let html = before.keys().find(|f| f.ends_with(".html")).unwrap().clone();
    let and = |file: &str, more: &[u8]| Some([&before[file][..], more].concat());
    let cases: Vec<(&str, Option<Vec<u8>>, &str, String)> = vec![
        (INI, Some(vec![]), "saved items damaged", "drawer.ini".into()),
        (INI, Some(vec![0; 500]), "saved items damaged", "drawer.ini".into()),
        (INI, and(INI, b"\r\nx=\xff"), "settings not text", "drawer.ini".into()),
        (INI, and(INI, b"\r\nsaved_item={\"name\":\"hush"), "saved items damaged", line(18)),
        (INI, and(INI, b"\r\nshortcut=3,\ttexts\ttext:hush"), "file damaged", line(18)),
        (INI, and(INI, b"\r\nshortcut=3,81\ttexts\tsaved:1-1"), "unknown item", line(18)),
        (BIAS, and(BIAS, b"pin\ttexts\n"), "file damaged", line(8)),
        (BIAS, Some(vec![]), "file damaged", line(1)),
        (HISTORY, and(HISTORY, b"many\t\ttext:hush\n"), "file damaged", line(2507)),
        (HISTORY, and(HISTORY, b"1\t\t\xff\n"), "file damaged", line(2507)),
        (&png, None, "saved items damaged", "is gone".into()),
        (&png, Some(before[&png][..40].to_vec()), "saved items damaged", "is damaged".into()),
        (INDEX, Some(vec![]), "two lists", "items.jsonl".into()),
    ];
    for (file, bytes, what, said) in cases {
        let mut before = before.clone();
        match bytes {
            Some(bytes) => before.insert(file.into(), bytes),
            None => before.remove(file),
        };
        let t = copy(&before, "move-damaged");
        for _ in 0..2 {
            let o = run(&t.0);
            let (notice, shown) = o.notice().unwrap();
            assert!(notice.text.contains(&said) && !notice.text.contains("hush") && shown == notices::Kind::Error, "{file}: {}", notice.text);
            assert!(matches!(notice.button, Some(Button::ShowFile(_))), "{file}");
            assert_eq!(kind(o), what, "{file}");
            assert!(tree(&t.0) == before && !writable(&t.0), "{file}");
        }
    }
    // There, but not to be read: never taken for one that isn't.
    for file in [INI, BIAS, HISTORY, &png, &html] {
        let t = copy(&before, "move-unread");
        let held = File::options().read(true).share_mode(0).open(t.0.join(file)).unwrap();
        assert!(["file not read", "saved items damaged"].contains(&kind(run(&t.0))), "{file}");
        drop(held);
        assert!(tree(&t.0) == before, "{file}");
        assert!(matches!(run(&t.0), Outcome::Moved(_)));
    }
}

/// The move can't begin, and what can be read is there all the same.
#[test]
fn a_damaged_item_does_not_hide_the_others() {
    let ini = "saved_text=a\tone\nsaved_item={\"name\":\"hush\nsaved_text=b\ttwo\nshortcut=3,78\ttexts\ttext:b\tb\n";
    let t = copy(&of(&[(INI, ini)]), "move-shown");
    let look = || {
        let now = mover(&t.0).now().unwrap();
        assert_eq!(now.items.iter().map(|t| (t.name.as_str(), t.text.0.as_str())).collect::<Vec<_>>(), [("a", "one"), ("b", "two")]);
        now.of_ref("text:b").unwrap().id.clone()
    };
    let before = look();
    assert_eq!(kind(run(&t.0)), "saved items damaged");
    // The tray looks it up by what the search window saw.
    assert_eq!(look(), before);
    // After the move there's only the list, and none isn't an empty one.
    let t = copy(&everything(), "move-shown-done");
    assert!(matches!(run(&t.0), Outcome::Moved(_)));
    fs::remove_file(t.0.join(INDEX)).unwrap();
    assert!(mover(&t.0).now().is_err());
}

#[test]
fn files_that_are_not_there_stay_so() {
    let ini = "clipboard_keep=5\nsaved_text=a\tb\nshortcut=3,78\ttexts\ttext:a\ta\n";
    for some in [&[(INI, ini)][..], &[(INI, ini), (HISTORY, "")], &[(BIAS, "pin\ttexts\ttext:a\n"), (INI, ini)]] {
        let before = of(some);
        let t = copy(&before, "move-few");
        assert!(matches!(run(&t.0), Outcome::Moved(m) if m.items == 1));
        let expected: BTreeSet<&str> = before.keys().map(String::as_str).chain([INDEX]).collect();
        assert!(live(&t.0).keys().map(String::as_str).eq(expected));
        mover(&t.0).restore().unwrap();
        assert!(live(&t.0) == before);
    }
    // Nothing to move: there's a list from now on, and no file changed.
    for some in [&[][..], &[(INI, "clipboard_keep=5\n")], &[(BIAS, "pin\ttexts\ttext:gone\n")], &[("langswap.ini", "copy_ms=5\n")]] {
        let before = of(some);
        let t = copy(&before, "move-none");
        for step in 0..4 {
            cut::after(step, How::Kill);
            assert!(start(&t.0).is_none() && !cut::not_reached());
        }
        assert!(matches!(run(&t.0), Outcome::Done) && writable(&t.0));
        let mut after = live(&t.0);
        assert_eq!(after.remove(INDEX), Some(vec![]));
        assert!(after == before && backups(&t.0).is_empty());
        assert!(Store::open(t.0.join(SAVED), store::Saved).unwrap().entries().is_empty());
        assert_eq!(mover(&t.0).restore().unwrap_err().kind, "no backup");
    }
    let t = copy(&of(&[("langswap.ini", ini)]), "move-older");
    assert_eq!(kind(run(&t.0)), "items in the old settings");
    // The journal went missing after all of it was moved.
    let t = copy(&everything(), "move-lost");
    assert!(matches!(run(&t.0), Outcome::Moved(_)));
    fs::remove_file(t.0.join(gate::JOURNAL)).unwrap();
    let now = live(&t.0);
    assert!(!writable(&t.0) && matches!(run(&t.0), Outcome::Done) && live(&t.0) == now && writable(&t.0));
}

/// `everything` moved until its first `n` files are in place, and stopped there.
fn part_moved(n: usize) -> Temp {
    static ONCE: LazyLock<Vec<Tree>> = LazyLock::new(|| {
        let mut parts = Vec::new();
        for step in 0.. {
            let t = copy(&everything(), "move-part");
            cut::after(step, How::Kill);
            assert!(start(&t.0).is_none());
            if mover(&t.0).journal().unwrap().is_some_and(|j| j.published.len() == parts.len()) {
                parts.push(tree(&t.0));
                if parts.len() == 5 {
                    break;
                }
            }
        }
        parts
    });
    copy(&ONCE[n], "move-part-of")
}

#[test]
fn nobody_else_can_be_writing() {
    let before = everything();
    let whole = moved();
    let t = copy(&before, "move-alone");
    let root = &t.0;
    let unchanged = || assert!(live(root) == before && mover(root).journal().unwrap().is_none());
    assert_eq!(kind(mover(root).run(true, || false)), "another Drawer runs");
    unchanged();
    // Each file's lock, as every build knows it.
    for lock in ["drawer.ini.lock", "drawer-bias.lock", "drawer-history.lock", "clipboard/saved/items.lock"] {
        let theirs = File::options().write(true).create(true).truncate(false).open(root.join(lock)).unwrap();
        theirs.lock().unwrap();
        assert_eq!(kind(run(root)), "file in use", "{lock}");
        unchanged();
    }
    // Two at once: one does it, and the other hasn't touched a thing.
    let ours = gate::alone(root).unwrap().unwrap();
    assert!(matches!(mover(root).run(true, || panic!()), Outcome::Elsewhere) && mover(root).restore().is_err());
    unchanged();
    drop(ours);
    let all: Vec<_> = std::thread::scope(|s| (0..4).map(|_| s.spawn(|| run(root))).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect());
    assert_eq!(all.iter().filter(|o| matches!(o, Outcome::Moved(_))).count(), 1, "{all:?}");
    assert!(all.iter().all(|o| matches!(o, Outcome::Moved(_) | Outcome::Elsewhere | Outcome::Done)), "{all:?}");
    assert!(by_order(root) == whole);
}

/// An edit that waited for it is made of what's there after.
#[test]
fn who_waited_gets_the_new_files() {
    let t = copy(&everything(), "move-waits");
    let root = &t.0;
    std::thread::scope(|s| {
        let mut waiting = None;
        let outcome = mover(root).run(true, || {
            // One that was still being made, as the move began.
            storage::edit(&root.join(HISTORY), |old| Ok(format!("{}1\t\ttext:sign\n", old.unwrap()))).unwrap();
            waiting = Some(s.spawn(|| {
                let end = std::time::Instant::now() + Duration::from_secs(60);
                while !root.join(gate::JOURNAL).exists() {
                    assert!(std::time::Instant::now() < end, "it never began");
                    std::thread::yield_now();
                }
                storage::edit(&root.join(INI), |old| {
                    assert!(!old.unwrap().contains("saved_text"));
                    Ok(format!("{}\r\ncopy_ms=7", old.unwrap()))
                })
            }));
            true
        });
        assert!(matches!(outcome, Outcome::Moved(_)));
        waiting.unwrap().join().unwrap().unwrap();
    });
    assert!(text(root, INI).ends_with("copy_ms=7"));
    let sign = store::read(&root.join(SAVED)).unwrap().unwrap()[4].id.to_ref();
    assert!(text(root, HISTORY).ends_with(&format!("1\t\t{sign}\n")));
}

#[test]
fn until_it_is_done_nobody_writes_but_all_can_read() {
    for n in 0..=4 {
        let t = part_moved(n);
        let now = tree(&t.0);
        // Also not a build that wouldn't begin it.
        for file in FOUR.map(|f| t.0.join(f)) {
            assert!(matches!(storage::edit(&file, |_| panic!()), Err(StorageError::Refused(_))));
            assert!(matches!(storage::reset(&file, |_| panic!()), Err(StorageError::Refused(_))));
            assert!(storage::enter(&file).is_err());
        }
        let why = Store::open(t.0.join(SAVED), store::Saved).err().unwrap();
        assert!(store::about(&why).contains("hasn't finished moving"));
        assert_eq!(kind(mover(&t.0).run(false, || true)), "begun by another build");
        assert!(tree(&t.0) == now);
        // The histories have nothing to do with it.
        for other in ["clipboard/history.jsonl", "drawer-searches.txt", "drawer-usage.ini"] {
            storage::edit(&t.0.join(other), |_| Ok("x\n".into())).unwrap();
        }
        assert_eq!(mover(&t.0).view().unwrap().unwrap().items.len(), 8);
        shows_all(&t.0, &format!("{n} moved"));
    }
}

#[test]
fn a_file_that_cannot_be_replaced_waits_for_the_next_start() {
    let whole = moved();
    for (n, file) in [(1, BIAS), (2, HISTORY), (3, INI)] {
        let t = part_moved(n);
        let held = File::options().read(true).share_mode(1).open(t.0.join(file)).unwrap(); // others may read it
        let o = run(&t.0);
        assert_eq!(button(&o), Some(Button::RestoreSaved));
        assert_eq!(kind(o), "file not saved", "{file}");
        assert!(!writable(&t.0));
        drop(held);
        assert!(matches!(run(&t.0), Outcome::Moved(_)) && by_order(&t.0) == whole, "{file}");
    }
}

/// Neither what was copied nor what it should be: it's someone's work.
#[test]
fn what_someone_else_wrote_is_not_written_over() {
    let before = everything();
    let whole = moved();
    let view = before.keys().find(|f| f.ends_with(".view.png")).unwrap();
    for n in 0..=4 {
        for (i, file) in FOUR.into_iter().chain([&**view]).enumerate() {
            let t = part_moved(n);
            fs::write(t.0.join(file), "theirs").unwrap();
            let now = live(&t.0);
            assert_eq!(kind(run(&t.0)), "files changed meanwhile", "{file} after {n}");
            assert!(!writable(&t.0) && text(&t.0, file) == "theirs");
            // drawer.ini is the last of all, and so waits for each of them.
            let after = live(&t.0);
            assert!(FOUR.iter().skip(i.min(3)).all(|f| after.get(*f) == now.get(*f)), "{file} after {n}");
            // The backup goes back, and theirs is kept.
            mover(&t.0).restore().unwrap();
            assert!(live(&t.0) == before);
            let aside = backups(&t.0).into_iter().find(|b| b.contains("before restoring")).unwrap();
            assert_eq!(text(&t.0.join(FOLDER).join(aside), file), "theirs");
        }
    }
    // A file that's only gone comes back, and half of one isn't taken for
    // someone's work.
    for step in 0.. {
        let t = part_moved(1);
        fs::remove_file(t.0.join(view)).unwrap();
        cut::after(step, How::Kill);
        start(&t.0);
        let reached = !cut::not_reached();
        assert!(matches!(run(&t.0), Outcome::Moved(_) | Outcome::Done) && by_order(&t.0) == whole, "{step}");
        if !reached {
            break;
        }
    }
}

/// What the user does by hand to go back to an older build.
fn put_back_by_hand(root: &Path, backup: &str) {
    for (file, bytes) in tree(&root.join(FOLDER).join(backup)) {
        if file != "manifest.json" {
            fs::write(root.join(file), bytes).unwrap();
        }
    }
}

fn add_line(root: &Path, line: &str) {
    let ini = text(root, INI);
    fs::write(root.join(INI), format!("{ini}\r\n{line}")).unwrap();
}

/// Moved, then changed in the list, then back to an older build by hand, which
/// saved another item.
fn gone_back() -> Tree {
    static ONCE: LazyLock<Tree> = LazyLock::new(|| {
        let t = copy(&everything(), "move-gone-back");
        assert!(matches!(run(&t.0), Outcome::Moved(_)));
        let mut s = Store::open(t.0.join(SAVED), store::Saved).unwrap();
        let ids: Vec<_> = s.entries().iter().map(|t| t.id.clone()).collect();
        s.set_text(&ids[0], "edited since").outcome.whole().unwrap();
        s.rename(&ids[4], "signature").outcome.whole().unwrap();
        s.remove(ids[6].as_str()).outcome.whole().unwrap();
        s.save(store::Name::Typed("since".into()), store::What::Copied(formatted("since"))).outcome.whole().unwrap();
        // A field of a newer build's.
        let list = text(&t.0, INDEX).replacen("{\"", "{\"later\":[1, 2],\"", 1);
        fs::write(t.0.join(INDEX), list).unwrap();
        put_back_by_hand(&t.0, &backups(&t.0)[0]);
        add_line(&t.0, "saved_text=older\tby the older build");
        tree(&t.0)
    });
    ONCE.clone()
}

/// Those of the list and of drawer.ini, and one that's the same only once.
fn shows_all_of_both(root: &Path) {
    let now = mover(root).now().unwrap();
    let list = store::read(&root.join(SAVED)).unwrap().unwrap();
    assert!(now.items[..list.len()] == list[..]);
    assert_eq!(now.items[list.len()..].iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["notes", "sign", "image", "older"]);
    assert_eq!(now.of_ref("text:files").unwrap().id, list.iter().find(|t| t.name == "files").unwrap().id);
}

#[test]
fn what_an_older_build_saved_goes_to_the_list_too() {
    let before = gone_back();
    let t = copy(&before, "move-again");
    let root = &t.0;
    // To a build that keeps them in drawer.ini, nothing's amiss.
    assert!(matches!(mover(root).run(false, || panic!()), Outcome::Done) && tree(root) == before);
    let (old, list) = (store::read(&root.join(SAVED)).unwrap().unwrap(), text(root, INDEX));
    let o = run(root);
    assert!(o.notice().unwrap().0.text.contains("were added"));
    let Outcome::Moved(m) = o else { panic!() };
    assert_eq!((m.items, m.missing), (9, 3));
    // The list is what it was, and then those that aren't the same as one there.
    assert!(text(root, INDEX).starts_with(&list));
    let now = store::read(&root.join(SAVED)).unwrap().unwrap();
    assert!(now[..old.len()] == old[..]);
    assert_eq!(now[old.len()..].iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["notes", "sign", "image", "older"]);
    assert_eq!(now.iter().map(|t| t.id.as_str()).collect::<BTreeSet<_>>().len(), now.len());
    // What pointed at an item points at the one it was.
    let (notes, image, files) = (now[old.len()].id.to_ref(), now[old.len() + 2].id.to_ref(), now.iter().find(|t| t.name == "files").unwrap().id.to_ref());
    assert!(text(root, INI).contains(&format!("shortcut=3,78\ttexts\t{notes}\t")) && !text(root, INI).contains("saved_"));
    assert!(text(root, BIAS).starts_with(&format!("pin\ttexts\t{image}\ttext:notes\nbury\ttexts\t{files}\t")));
    assert!(text(root, HISTORY).starts_with(&format!("7\t\t{notes}\n")));
    assert!(writable(root) && backups(root).len() == 2);
    let done = tree(root);
    assert!(matches!(run(root), Outcome::Done) && tree(root) == done);

    // This one goes back too: to the list and the older build's items.
    let Replaced(kept) = mover(root).restore().unwrap();
    assert!(live(root) == live(&copy(&before, "move-again-was").0) && !writable(root));
    shows_all_of_both(root);
    assert_eq!(fs::read(kept.join(INDEX)).unwrap(), done[INDEX]);
    assert!(matches!(mover(root).run(false, || panic!()), Outcome::Off));
    assert!(matches!(run(root), Outcome::Moved(m) if m.items == 9) && text(root, INDEX).starts_with(&list));

    // With nothing changed since, there's nothing to add.
    let t = copy(&everything(), "move-again-same");
    assert!(matches!(run(&t.0), Outcome::Moved(_)));
    let first = live(&t.0);
    put_back_by_hand(&t.0, &backups(&t.0)[0]);
    assert!(matches!(run(&t.0), Outcome::Moved(_)) && live(&t.0) == first);
}

#[test]
fn moving_again_can_be_cut_off_anywhere() {
    let before = gone_back();
    let whole = {
        let t = copy(&before, "move-again-whole");
        assert!(matches!(run(&t.0), Outcome::Moved(_)));
        by_order(&t.0)
    };
    let list = &before[INDEX];
    every_step(|how, step| {
        let t = copy(&before, "move-again-cut");
        let root = &t.0;
        let at = format!("{how:?} at {step}");
        cut::after(step, how);
        let first = start(root);
        if cut::not_reached() {
            assert!(matches!(first, Some(Outcome::Moved(_))) && step > 60, "{step}");
            return false;
        }
        // The new items are in the list before drawer.ini is without them.
        assert!(live(root)[INDEX].starts_with(list), "{at}");
        let journal = mover(root).journal().unwrap().unwrap();
        assert!(live(root)[INI] == before[INI] || journal.state != State::Restored, "{at}");
        // By the journal alone, nobody can write, unless it isn't known yet.
        assert_eq!(writable(root), journal.state == State::Done, "{at}");
        assert_eq!(mover(root).view().unwrap().is_some_and(|v| v.items.len() == 12), journal.state == State::Moving, "{at}");
        if step % 5 == 0 && journal.state == State::Moving {
            // Back from the middle of it, which may be cut off as well.
            cut::after(step % 40, how);
            restore(root);
            cut::not_reached();
            match mover(root).journal().unwrap().unwrap().state {
                State::Restored => {}
                State::Restoring => assert!(matches!(run(root), Outcome::Restored(_)), "{at}"),
                _ => drop(mover(root).restore().unwrap()),
            }
            assert!(FOUR.iter().all(|f| live(root)[*f] == before[*f]), "{at}");
        }
        cut::after(step * 7 % 50, how);
        start(root);
        cut::not_reached();
        assert!(matches!(run(root), Outcome::Moved(_) | Outcome::Done), "{at}");
        assert!(by_order(root) == whole && writable(root), "{at}");
        true
    });
}

#[test]
fn older_items_that_cannot_be_moved_stop_all_writing() {
    let t = copy(&everything(), "move-again-damaged");
    let root = &t.0;
    assert!(matches!(run(root), Outcome::Moved(_)));
    let good = text(root, INI);
    let list = text(root, INDEX);
    add_line(root, "saved_item={\"name\":\"hush");
    let now = live(root);
    for _ in 0..2 {
        let o = run(root);
        assert_eq!(button(&o), Some(Button::ShowFile(root.join(INI))));
        assert!(o.notice().unwrap().0.text.contains("can't be changed"));
        assert_eq!(kind(o), "saved items damaged");
        assert!(live(root) == now && !writable(root));
    }
    // Once it's mended by hand, there's one more; or none, if it's taken out.
    fs::write(root.join(INI), format!("{good}\r\nsaved_item={{\"name\":\"hush\"}}")).unwrap();
    assert!(matches!(run(root), Outcome::Moved(m) if m.items == 1) && writable(root));
    assert!(text(root, INI) == format!("{good}\r\n") && text(root, INDEX).lines().count() == list.lines().count() + 1);
    let (now, backup) = (live(root), mover(root).journal().unwrap().unwrap().backup);
    add_line(root, "saved_item=");
    add_line(root, "saved_item={");
    assert_eq!(kind(run(root)), "saved items damaged");
    fs::write(root.join(INI), &now[INI]).unwrap();
    assert!(matches!(run(root), Outcome::Done) && live(root) == now && writable(root));
    assert_eq!(mover(root).journal().unwrap().unwrap().backup, backup);

    // Without a look at drawer.ini there's no telling, but it was done.
    let held = File::options().read(true).share_mode(0).open(root.join(INI)).unwrap();
    let o = run(root);
    assert!(!o.notice().unwrap().0.text.contains("can't be changed") && matches!(o, Outcome::Blocked { open: true, .. }));
    drop(held);
    assert!(matches!(run(root), Outcome::Done) && live(root) == now);
}

/// Only drawer.ini went back, so the rest already has ids: of items that are
/// there, and of one that's gone. And one in the list lost its file.
#[test]
fn moving_again_goes_by_the_ids_there_are() {
    let t = copy(&everything(), "move-again-mixed");
    let root = &t.0;
    assert!(matches!(run(root), Outcome::Moved(_)));
    let mut s = Store::open(root.join(SAVED), store::Saved).unwrap();
    let ids: Vec<_> = s.entries().iter().map(|t| t.id.clone()).collect();
    s.remove(ids[5].as_str()).outcome.whole().unwrap();
    drop(s);
    let png = everything().into_keys().find(|f| f.ends_with(".png") && !f.contains(".view") && !f.contains(".icon")).unwrap();
    fs::remove_file(root.join(png)).unwrap();
    let (bias, ranks) = (text(root, BIAS), text(root, HISTORY));
    add_line(root, "saved_text=notes\tnotes and key=a=b");
    let Outcome::Moved(m) = run(root) else { panic!() };
    // Those that were missing before, and the rank of the one that's gone.
    assert_eq!((m.items, m.missing), (1, 4));
    assert!(text(root, BIAS) == bias && text(root, HISTORY) == ranks);
    assert_eq!(store::read(&root.join(SAVED)).unwrap().unwrap().len(), 8);
}

/// It's what keeps the move from beginning, so it can be mended before that.
#[test]
fn damaged_ranks_can_be_reset_before_the_move() {
    let mut before = everything();
    before.insert(HISTORY.into(), b"many\t\ttext:notes\n".to_vec());
    let t = copy(&before, "move-reset");
    assert_eq!(kind(run(&t.0)), "file damaged");
    REQUIRED.set(true);
    let aside = storage::reset(&t.0.join(HISTORY), |_| true);
    let edit = storage::edit(&t.0.join(HISTORY), |_| panic!());
    REQUIRED.set(false);
    assert_eq!(fs::read(aside.unwrap().unwrap()).unwrap(), before[HISTORY]);
    assert!(matches!(edit, Err(StorageError::Refused(_))));
    assert!(matches!(run(&t.0), Outcome::Moved(_)));
}

#[test]
fn a_restored_backup_says_where_the_rest_is() {
    for at_end in [true, false] {
        let t = part_moved(3);
        let Replaced(kept) = if at_end {
            mover(&t.0).restore().unwrap()
        } else {
            // Cut off once it's begun, so the next start does it.
            for step in 0.. {
                cut::after(step, How::Kill);
                assert!(restore(&t.0).is_none());
                if mover(&t.0).journal().unwrap().unwrap().state == State::Restoring {
                    break;
                }
            }
            let Outcome::Restored(replaced) = run(&t.0) else { panic!() };
            replaced
        };
        let notice = Replaced(kept.clone()).notice();
        let name = kept.file_name().unwrap().to_str().unwrap();
        assert!(name.contains("before restoring") && notice.text.contains(&format!("drawer-backup\\{name}.")), "{}", notice.text);
        assert_eq!(notice.button, Some(Button::ShowFile(kept.clone())));
        assert!(kept.join("manifest.json").exists());
    }
}

#[test]
fn a_damaged_backup_or_journal_stops_everything() {
    let before = everything();
    for n in [0, 2, 4] {
        for file in ["manifest.json", INI, HISTORY] {
            let t = part_moved(n);
            let kept = t.0.join(FOLDER).join(&backups(&t.0)[0]).join(file);
            let bytes = fs::read(&kept).unwrap();
            for bad in [None, Some(&bytes[..bytes.len() - 1])] {
                match bad {
                    None => fs::remove_file(&kept).unwrap(),
                    Some(bad) => fs::write(&kept, bad).unwrap(),
                }
                let now = tree(&t.0);
                let o = run(&t.0);
                assert_eq!(button(&o), None);
                assert_eq!(kind(o), "backup missing or damaged");
                assert!(mover(&t.0).restore().is_err() && tree(&t.0) == now && !writable(&t.0));
            }
            fs::write(&kept, bytes).unwrap();
            assert!(matches!(run(&t.0), Outcome::Moved(_)));
        }
        let t = part_moved(n);
        let journal = t.0.join(gate::JOURNAL);
        let good = fs::read(&journal).unwrap();
        let held = File::options().read(true).share_mode(0).open(&journal).unwrap();
        assert_eq!(kind(run(&t.0)), "file not read");
        assert!(!writable(&t.0));
        drop(held);
        fs::write(&journal, String::from_utf8(good.clone()).unwrap().replace("\"version\": 1", "\"version\": 2")).unwrap();
        let o = run(&t.0);
        assert_eq!(button(&o), None);
        assert_eq!(kind(o), "journal of a newer build");
        assert!(mover(&t.0).restore().is_err() && !writable(&t.0));
        let bad: [&[u8]; 5] = [&good[..good.len() / 2], b"", b"{}", b"{\"version\":1,\"state\":\"moving\"}", &[0; 90]];
        for bad in bad {
            fs::write(&journal, bad).unwrap();
            let now = tree(&t.0);
            let o = run(&t.0);
            assert_eq!(button(&o), Some(Button::RestoreSaved));
            assert_eq!(kind(o), "journal damaged");
            assert!(tree(&t.0) == now && !writable(&t.0));
        }
        mover(&t.0).restore().unwrap();
        assert!(live(&t.0) == before);
    }
}

/// The way back, on a copy: this can stop anywhere, too, and be begun again.
#[test]
fn the_backup_goes_back() {
    let before = everything();
    let whole = moved();
    // From the end of the move with changes since, and from the middle of it.
    let done = copy(&before, "move-back-from");
    assert!(matches!(run(&done.0), Outcome::Moved(_)));
    let mut s = Store::open(done.0.join(SAVED), store::Saved).unwrap();
    let image = s.entries()[6].id.clone();
    s.remove(image.as_str()).outcome.whole().unwrap();
    s.rename(&s.entries()[0].id.clone(), "another name").outcome.whole().unwrap();
    s.save(store::Name::Typed("since".into()), store::What::Copied(formatted("later"))).outcome.whole().unwrap();
    fs::write(done.0.join(HISTORY), "1\t\tsince\n").unwrap();
    for (at_end, from) in [(true, done), (false, part_moved(2))] {
        let (later, first) = (live(&from.0), backups(&from.0)[0].clone());
        let (from, original) = (tree(&from.0), tree(&from.0.join(FOLDER).join(&first)));
        every_step(|how, step| {
            let t = copy(&from, "move-back");
            let root = &t.0;
            cut::after(step, how);
            let result = restore(root);
            let reached = !cut::not_reached();
            let at = format!("{at_end}, {how:?} at {step}");
            assert_eq!(matches!(result, Some(Ok(_))), !reached, "{at}");
            // A start goes on with it, also of a build that moves nothing,
            // and so does asking for it again.
            match mover(root).journal().unwrap().unwrap().state {
                State::Restored => {}
                State::Restoring if step % 3 < 2 => assert!(matches!(mover(root).run(step % 3 == 0, || true), Outcome::Restored(_)), "{at}"),
                _ => drop(mover(root).restore().unwrap()),
            }
            let mut now = live(root);
            assert!(!now.contains_key(INDEX));
            now.retain(|f, _| before.contains_key(f) || !later.contains_key(f)); // files of newer items stay
            assert!(now == before, "{at}");
            // An old build can write them again, and one that moves them not.
            assert!(!writable(root) && storage::edit(&root.join(INI), |_| Err("reached".into())).unwrap_err().to_string() == "reached");
            assert!(matches!(mover(root).run(false, || panic!()), Outcome::Off));
            assert!(tree(&root.join(FOLDER).join(&first)) == original, "{at}");
            // What the user had meanwhile.
            let kept = backups(root).iter().filter(|b| b.contains("before restoring")).filter_map(|b| Backup::open(root, b).ok()).last().unwrap();
            assert!(kept.attachments().chain(FOUR).all(|f| kept.get(f).unwrap().as_ref() == later.get(f)), "{at}");
            assert_eq!(kept.attachments().count(), later.keys().filter(|f| f.starts_with(SAVED) && *f != INDEX).count());
            if !reached {
                assert!(step > 30, "{step}");
                // And it can all be done again.
                assert!(matches!(run(root), Outcome::Moved(_)));
                let mut again = by_order(root);
                again.retain(|f, _| whole.contains_key(f));
                assert!(again == whole && backups(root).len() == 3);
            }
            reached
        });
    }
    let t = copy(&before, "move-back-none");
    assert_eq!(mover(&t.0).restore().unwrap_err().kind, "nothing to restore");
}

#[test]
fn a_backup_never_takes_anothers_place() {
    let t = copy(&everything(), "move-backups");
    let names: Vec<_> = (0..3).map(|_| backup::make(&t.0, Kind::Before).unwrap()).collect();
    assert_eq!(backups(&t.0).len(), 3);
    let sets: Vec<_> = names.iter().map(|n| Backup::open(&t.0, n).unwrap().set().unwrap()).collect();
    assert!(sets[0] == sets[1] && sets[1] == sets[2]);
    backup::make(&t.0, Kind::Replaced).unwrap();
    assert!(names.contains(&backup::latest(&t.0).unwrap()));
    for outside in ["", "..", "../x", "C:\\", "/x"] {
        assert!(Backup::open(&t.0, outside).is_err(), "{outside}");
    }
}

#[test]
fn with_the_switch_off_nothing_happens() {
    let before = everything();
    let t = copy(&before, "move-off");
    assert!(matches!(mover(&t.0).run(false, || panic!()), Outcome::Off));
    assert!(tree(&t.0) == before && !gate::busy(&t.0) && fs::read_dir(&t.0).unwrap().all(|f| !f.unwrap().file_name().to_string_lossy().contains("migration")));
}

#[test]
fn the_gate_has_the_same_words() {
    let word = |s: State| serde_json::to_value(s).unwrap();
    assert_eq!((word(State::Done), word(State::Restored)), (gate::DONE.into(), gate::RESTORED.into()));
    let list = <store::Saved as crate::collections::Policy>::LIST;
    assert_eq!(INDEX, format!("{SAVED}/{list}"));
}

/// The log gets what happened, and nothing of what it happened to.
#[test]
fn the_log_names_nothing() {
    let t = part_moved(2);
    fs::write(t.0.join(INI), "hush").unwrap();
    let blocked = run(&t.0);
    let nowhere = mover(&t.0.join(INI).join("hush")).lock().err().unwrap(); // in a file
    let logged = format!("{blocked:?}, {nowhere:?}");
    assert_eq!(logged, "not moved (files changed meanwhile), with a backup, folder not made");
}
