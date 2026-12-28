//! What a search source is, and what its items can do, is only known to itself
//! (REWRITE-PLAN.md, section 6). So a new one needs its own file and its line in
//! `spotlight/sources/mod.rs`, and nothing else in Drawer.
//!
//! Scans every file under `src/`, except their tests, line by line. It reads
//! source text: a name that comes from elsewhere under another one isn't seen.

use std::path::Path;

/// What the sources are called, as written: their names, and the constants.
const NAMES: &[&str] = &["\"everything\"", "\"apps\"", "\"texts\"", "\"patterns\"", "\"actions\"", "\"pinned\"", "SAVED", "FILES", "ACTIONS", "PATTERNS", "SOURCE", "NAME"];

/// The sources, and those that own what one of them finds: the saved items, and
/// the commands, which are in the user's files by these names.
const OWNERS: &[&str] = &["spotlight/sources/", "features/saved.rs", "features/saved/", "core/registry.rs"];

/// Who still uses one source itself. This may only shrink.
#[rustfmt::skip]
const USERS: &[(&str, &str)] = &[
    // Convert lists files of its own, from Everything.
    ("spotlight/convert.rs", "everything"),
    // The app list is read as the search window's process starts.
    ("spotlight/shell.rs", "apps"),
];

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
        if line.starts_with("mod tests {") || line.starts_with("pub(crate) mod tests {") || line.starts_with("pub mod tests {") {
            break;
        }
        let line = line.split("//").next().unwrap();
        if asks_which(line) {
            wrong.push(format!("{file}:{}: asks which source it is", n + 1));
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

#[test]
fn only_a_source_knows_its_items() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    read(&root, &root, &mut files);
    assert!(files.len() > 100, "found only {}", files.len());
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
    ] {
        assert_eq!(wrong("spotlight/bar.rs", bad), 1, "{bad}");
        assert_eq!(wrong("spotlight/sources/apps.rs", bad), 0, "{bad}");
    }
    for fine in ["i.source == target.item.source", "// if item.source == SAVED", "const UNSAVED: bool = a == b;", "ItemRef { source: FILES.into() }", "None => ItemRef { source: FILES.into() },", "mod tests {\n  item.source == SAVED"] {
        assert_eq!(wrong("spotlight/bar.rs", fine), 0, "{fine}");
    }
    assert_eq!((wrong("search/item.rs", "#[allow(dead_code)]"), wrong("spotlight/mod.rs", "#[allow(dead_code)]")), (1, 0));
    assert_eq!((used("super::sources::apps::prewarm();"), used("use super::sources::everything;"), used("sources::all(s)"), used("sources::registered()")), (Some("apps"), Some("everything"), None, None));
}
