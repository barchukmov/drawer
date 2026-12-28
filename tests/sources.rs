//! What a search source is, and what its items can do, is only known to itself
//! (REWRITE-PLAN.md, section 6). So a new one needs its own file and its line in
//! `spotlight/sources/mod.rs`, and nothing else in Drawer.
//!
//! And there's one way to search: a window has a `Session`, `ui::searching` runs it,
//! and only that asks the engine ([`STEPS`]).
//!
//! Scans every file under `src/`, except their tests, line by line. It reads
//! source text: a name that comes from elsewhere under another one isn't seen.

use std::path::Path;

/// What the sources are called, as written: their names, and the constants.
const NAMES: &[&str] = &["\"everything\"", "\"apps\"", "\"texts\"", "\"patterns\"", "\"actions\"", "\"pinned\"", "SAVED", "FILES", "ACTIONS", "PATTERNS", "SOURCE", "NAME"];

/// The sources, and those that own what one of them finds: the saved items, and
/// the commands, which are in the user's files by these names.
const OWNERS: &[&str] = &["spotlight/sources/", "features/saved.rs", "features/saved/", "core/registry.rs"];

/// Who still uses one source itself: nobody, and it stays so.
const USERS: &[(&str, &str)] = &[];

/// A step of a search as it's written, and all who take it. Another one here would
/// be a second way to search, or a window with a loop of its own.
const STEPS: &[(&str, &[&str])] = &[
    // The three windows with a search box over what's found.
    ("Session::new(", &["settings_ui/picker.rs", "spotlight/bar.rs", "spotlight/convert.rs"]),
    ("impl Searcher for", &["settings_ui/picker.rs", "spotlight/bar.rs", "spotlight/convert.rs"]),
    // What runs it for them.
    ("asked.run(", &["ui/searching.rs"]),
    (".arrived(", &["ui/searching.rs"]),
    ("sources::now", &["ui/searching.rs"]),
    // The search itself: asking, merging and ordering.
    ("Search::new(", &["search/session.rs"]),
    ("merge(&self.question", &["search/session.rs"]),
    ("engine::", &["search/session.rs"]),
    (".rank(", &["search/engine.rs", "search/session.rs"]),
    ("src.search(", &["search/engine.rs"]),
    ("src.browse(", &["search/engine.rs"]),
    ("src.first(", &["search/engine.rs"]),
    ("src.provisional(", &["search/engine.rs"]),
    // Without a search: a shortcut's item, and what the ranks are of.
    ("sources::all(", &["settings_ui/ranking.rs", "spotlight/mod.rs"]),
];

/// Not of a search, though written as one of its steps.
const NOT_A_SEARCH: &[(&str, &str)] = &[("engine::", "dictation"), ("engine::", "programs.rs"), ("engine::", "cleanup.rs"), ("engine::", "main.rs"), ("engine::", "tray/window.rs")];

/// Files for tests alone.
const FOR_TESTS: &[&str] = &["search/fake.rs", "spotlight/sources/open_only.rs"];

/// Where a file's tests begin.
fn begins_tests(line: &str) -> bool {
    ["mod tests {", "pub(crate) mod tests {", "pub mod tests {"].iter().any(|m| line.starts_with(m))
}

/// The files that take this step, outside of tests.
fn who_takes<'a>(step: &str, files: &'a [(String, String)]) -> Vec<&'a str> {
    let takes = |text: &str| text.lines().take_while(|l| !begins_tests(l)).any(|l| {
        let l = l.split("//").next().unwrap();
        l.match_indices(step).any(|(i, _)| !step.starts_with(is_name) || !l[..i].ends_with(is_name))
    });
    let of_a_search = |file: &str| !FOR_TESTS.contains(&file) && !file.ends_with("tests.rs") && !NOT_A_SEARCH.iter().any(|(s, f)| *s == step && file.starts_with(f));
    let mut who: Vec<&str> = files.iter().filter(|(file, text)| of_a_search(file) && takes(text)).map(|(file, _)| file.as_str()).collect();
    who.sort();
    who
}

/// What a line says an item is from, when it says so by a name: the name of a
/// source, or a constant with that.
fn says_from(line: &str) -> Option<&str> {
    let (_, rest) = line.split_once("ItemRef { source: ")?;
    let said = rest.split_once(".into()")?.0.trim();
    let is_constant = said.chars().all(|c| c.is_ascii_uppercase() || c == '_' || c == ':');
    (said.starts_with('"') || is_constant).then_some(said)
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `word` is in the line, and not as a part of a longer one.
fn has(line: &str, word: &str) -> bool {
    line.match_indices(word).any(|(i, _)| !line[..i].ends_with(is_name) && !line[i + word.len()..].starts_with(is_name))
}

/// Decides something by which source it is.
fn asks_which(line: &str) -> bool {
    let named = |part: &str| NAMES.iter().any(|n| has(part, n));
    let compares = ["==", "!=", "matches!(", ".contains(", ".eq("].iter().any(|c| line.contains(c));
    // An arm of a `match`: what it's for, and not what it gives.
    let arm = line.split_once("=>").is_some_and(|(what, _)| named(what));
    arm || (compares && has(line, "source") && named(line))
}

/// The one source a line uses: `sources::apps::prewarm()`, `use super::sources::apps`.
fn used(line: &str) -> Option<&str> {
    let (before, rest) = line.split_once("sources::")?;
    let name = &rest[..rest.find(|c| !is_name(c)).unwrap_or(rest.len())];
    (!before.ends_with(is_name) && Path::new("src/spotlight/sources").join(format!("{name}.rs")).is_file()).then_some(name)
}

/// What's wrong with a file, and which sources it uses itself.
fn check(file: &str, text: &str) -> (Vec<String>, Vec<String>) {
    let (mut wrong, mut uses) = (Vec::new(), Vec::new());
    if OWNERS.iter().any(|o| file.starts_with(o)) {
        return (wrong, uses);
    }
    for (n, line) in text.lines().enumerate() {
        if begins_tests(line) {
            break;
        }
        let line = line.split("//").next().unwrap();
        if asks_which(line) {
            wrong.push(format!("{file}:{}: asks which source it is", n + 1));
        }
        if says_from(line).is_some_and(|name| !NAMES.contains(&name)) {
            wrong.push(format!("{file}:{}: an item of a source there isn't", n + 1));
        }
        if line.contains(".data::<") {
            wrong.push(format!("{file}:{}: reads what a source keeps with its item", n + 1));
        }
        if file.starts_with("search/") && line.contains("allow(dead_code)") {
            wrong.push(format!("{file}:{}: search has something nobody uses", n + 1));
        }
        uses.extend(used(line).map(String::from));
    }
    (wrong, uses)
}

fn read(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let path = e.path();
        if path.is_dir() {
            read(&path, root, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push((path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read_to_string(&path).unwrap()));
        }
    }
}

fn all_files() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    read(&root, &root, &mut files);
    assert!(files.len() > 100, "found only {}", files.len());
    files
}

#[test]
fn there_is_one_way_to_search() {
    let files = all_files();
    for (step, who) in STEPS {
        assert_eq!(who_takes(step, &files), *who, "{step}");
    }
    for (step, file) in NOT_A_SEARCH {
        assert!(files.iter().any(|(f, text)| f.starts_with(file) && text.contains(step)), "{file} has no {step} any more: take it out of NOT_A_SEARCH");
    }
    // Where it was before `search/`.
    for old in ["spotlight/engine.rs", "spotlight/rank.rs", "spotlight/registry.rs", "spotlight/source.rs", "spotlight/view.rs"] {
        assert!(!files.iter().any(|(f, _)| f == old), "{old}");
    }
}

#[test]
fn only_a_source_knows_its_items() {
    let files = all_files();
    let (mut wrong, mut left) = (Vec::new(), USERS.to_vec());
    for (file, text) in &files {
        // Whole files of tests.
        if file.ends_with("tests.rs") {
            continue;
        }
        let (bad, uses) = check(file, text);
        wrong.extend(bad);
        for source in uses {
            if USERS.contains(&(file, &source)) {
                left.retain(|u| *u != (file, &source));
            } else {
                wrong.push(format!("{file}: uses the source {source} itself"));
            }
        }
    }
    wrong.extend(left.iter().map(|(file, source)| format!("{file} doesn't use {source} any more: take it out of USERS")));
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn it_sees_who_searches() {
    let files = [("a.rs", "let s = engine::Search::new(x);"), ("b.rs", "// Search::new(x)\nReSearch::new(x)\nmod tests {\n Search::new(x)"), ("search/fake.rs", "Search::new(x)"), ("c.rs", "ranker.rank(q, &mut all)")].map(|(f, t)| (f.to_string(), t.to_string()));
    assert_eq!((who_takes("Search::new(", &files), who_takes(".rank(", &files)), (vec!["a.rs"], vec!["c.rs"]));
}

#[test]
fn it_sees_what_it_should() {
    let wrong = |file: &str, text: &str| check(file, text).0.len();
    for bad in [
        "if item.source == SAVED {",
        "None if *item.source == *crate::base::refs::SAVED => files(),",
        "    SAVED => 1,",
        "    \"apps\" => 1,",
        "matches!(&*item.source, \"apps\" | \"everything\")",
        "if saved.source == everything::NAME {",
        "let hit = item.data::<FileHit>();",
        "ItemRef { source: \"files\".into(), id }",
        "ItemRef { source: SEARCH.into(), id }",
    ] {
        assert_eq!(wrong("spotlight/bar.rs", bad), 1, "{bad}");
        assert_eq!(wrong("spotlight/sources/apps.rs", bad), 0, "{bad}");
    }
    for fine in ["i.source == target.item.source", "// if item.source == SAVED", "const UNSAVED: bool = a == b;", "ItemRef { source: FILES.into() }", "ItemRef { source: \"everything\".into(), id }", "ItemRef { source: source.into(), id }", "None => ItemRef { source: FILES.into() },", "mod tests {\n  item.source == SAVED"] {
        assert_eq!(wrong("spotlight/bar.rs", fine), 0, "{fine}");
    }
    assert_eq!((wrong("search/item.rs", "#[allow(dead_code)]"), wrong("spotlight/mod.rs", "#[allow(dead_code)]")), (1, 0));
    assert_eq!((used("super::sources::apps::prewarm();"), used("use super::sources::everything;"), used("sources::all(s)"), used("sources::registered()")), (Some("apps"), Some("everything"), None, None));
}
