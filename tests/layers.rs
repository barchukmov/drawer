//! Dependencies point down only (REWRITE-PLAN.md, section 3).
//!
//! Finds every `crate::` path under `src/`, tests included, and fails on one that
//! points at a higher layer, and on a module that isn't in `LAYERS`.
//!
//! It reads source text: a path that starts with `super::`, or with a name that a
//! `use` brought in, isn't followed.

use std::collections::BTreeSet;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Layer {
    Platform,
    Base,
    Core,
    Search,
    Collections,
    Features,
    Tray,
    Ui,
}
use Layer::*;

impl Layer {
    fn height(self) -> u8 {
        match self {
            Platform => 0,
            Base => 1,
            Core => 2,
            Search | Collections => 3,
            Features => 4,
            Tray | Ui => 5,
        }
    }

    /// Its own layer or below, except that `search` and `collections` never see
    /// each other. `features` is above both, so `features/saved` may see both.
    fn may_import(self, to: Layer) -> bool {
        self == to || to.height() < self.height() || (self.height() == to.height() && self.height() == Tray.height())
    }
}

/// The modules of each layer (as after `crate::`; `main` is the crate root). `x::**`
/// is `x` and everything below it; an exact entry wins over it. A module that
/// matches nothing fails the test, so a new file has to be placed on purpose.
const LAYERS: &[(Layer, &str)] = &[
    // What's below `base` logs too, and so what a log leaves out goes with that.
    (Platform, "platform::** base::redact http log clip keys elevate startup player"),
    (Platform, "clipboard::capture clipboard::picture dictation::mic"),
    (Base, "base::** settings bindings tasks programs"),
    (Core, "core::** actions"),
    // A new source needs no line here.
    (Search, "search::** spotlight::sources::** spotlight::bias spotlight::documents spotlight::fuzzy"),
    (Search, "spotlight::history spotlight::links spotlight::names spotlight::recent"),
    (Collections, "collections::** saved_texts saved_texts::legacy saved_texts::migration::** saved_texts::store"),
    (Collections, "clipboard::store clipboard::hash dictation::store dictation::wav"),
    (Features, "features::** calibrate cleanup convert converting media ocr patterns pdf snip tools update youtube zoom"),
    (Features, "clipboard clipboard::copyq clipboard::imports dictation dictation::engine dictation::session"),
    // The lists of text steps and of sources: they name the features' own.
    (Features, "core::steps spotlight::sources spotlight::sources::patterns"),
    // `command_tests` tests the commands with the files that name them.
    (Tray, "tray::** main jobs command_tests"),
    (Ui, "ui::** settings_ui::** drag icons toast spotlight spotlight::bar spotlight::chrome spotlight::control"),
    (Ui, "spotlight::edits spotlight::convert spotlight::keys spotlight::offers spotlight::preview spotlight::shell"),
    (Ui, "spotlight::views::** spotlight::watch"),
];

fn placed() -> impl Iterator<Item = (&'static str, Layer)> {
    LAYERS.iter().flat_map(|(layer, modules)| modules.split(' ').map(|m| (m, *layer)))
}

#[test]
fn imports_only_point_down() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    read_sources(&root, &root, &mut files);
    let problems = check(&files);
    assert!(problems.is_empty(), "\n\n{}\n", problems.join("\n"));
}

/// The check itself: a clean tree alone wouldn't show that it still sees anything.
#[test]
fn it_sees_an_upward_import_and_an_unplaced_module() {
    let files = [
        ("base/a.rs", "// crate::ui::u\nuse crate::{\n    base::b, // fine\n    ui::{self, u::{X, Y}},\n};"),
        ("base/b.rs", ""),
        ("search/s.rs", "fn f() { crate::collections::c::g(); crate::base::a::g() }"),
        ("collections/c.rs", ""),
        ("features/f.rs", "use crate::{search::s, collections::c};"),
        ("ui/mod.rs", ""),
        ("ui/u.rs", "use crate::tray::t;"),
        ("surprise.rs", ""),
    ];
    let mut found = check(&files.map(|(f, text)| (f.to_string(), text.to_string())));
    found.sort();
    let starts = ["src/base/a.rs:2: base::a (Base) imports ui (Ui)", "src/base/a.rs:2: base::a (Base) imports ui::u (Ui)", "src/search/s.rs:1: search::s (Search) imports collections::c (Collections)", "src/surprise.rs: "];
    assert_eq!(found.len(), starts.len(), "{found:#?}");
    assert!(found.iter().zip(starts).all(|(f, s)| f.starts_with(s)), "{found:#?}");
}

/// (path below `src/` with `/` separators, contents)
fn read_sources(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            read_sources(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            out.push((name, std::fs::read_to_string(&path).unwrap()));
        }
    }
}

fn layer_of(module: &str) -> Option<Layer> {
    if let Some((_, layer)) = placed().find(|(m, _)| *m == module) {
        return Some(layer);
    }
    let above = |(m, layer): (&str, Layer)| {
        let dir = m.strip_suffix("::**")?;
        let below = module.strip_prefix(dir)?;
        (below.is_empty() || below.starts_with("::")).then_some((dir.len(), layer))
    };
    placed().filter_map(above).max_by_key(|(len, _)| *len).map(|(_, layer)| layer)
}

fn module_of(file: &str) -> String {
    let name = file.trim_end_matches(".rs");
    name.strip_suffix("/mod").unwrap_or(name).replace('/', "::")
}

/// Everything wrong with these sources; empty when they pass.
fn check(files: &[(String, String)]) -> Vec<String> {
    let modules: BTreeSet<String> = files.iter().map(|(f, _)| module_of(f)).collect();
    let mut problems = BTreeSet::new();
    for (file, text) in files {
        let from = module_of(file);
        let Some(layer) = layer_of(&from) else {
            problems.insert(format!("src/{file}: `{from}` has no layer. Add it to LAYERS in tests/layers.rs."));
            continue;
        };
        let code: String = text.lines().map(|l| l.split("//").next().unwrap().to_owned() + "\n").collect();
        for (at, found) in code.match_indices("crate::") {
            // Not `$crate::`, nor the end of a longer name.
            if code[..at].ends_with(|c: char| c == '$' || is_name(c)) {
                continue;
            }
            let mut paths = Vec::new();
            tree(&code[at + found.len()..], "", &mut paths);
            for path in paths {
                // The deepest module on the path; the rest is an item in it.
                let mut to = path.as_str();
                while !modules.contains(to) {
                    to = to.rsplit_once("::").map_or("main", |(module, _)| module);
                    if to == "main" {
                        break;
                    }
                }
                if let Some(above) = layer_of(to).filter(|to| !layer.may_import(*to)) {
                    let line = code[..at].lines().count().max(1);
                    problems.insert(format!("src/{file}:{line}: {from} ({layer:?}) imports {to} ({above:?}). Move what they share down, or pass it in from above."));
                }
            }
        }
    }
    problems.into_iter().collect()
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The paths of a `use` tree, or the one path of an expression; gives what's
/// after it.
fn tree<'a>(text: &'a str, before: &str, out: &mut Vec<String>) -> &'a str {
    let text = text.trim_start();
    if let Some(mut rest) = text.strip_prefix('{') {
        loop {
            rest = rest.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
            if rest.is_empty() || rest.starts_with('}') {
                return rest.get(1..).unwrap_or("");
            }
            rest = tree(rest, before, out);
            // Past an `as name`.
            rest = &rest[rest.find([',', '}']).unwrap_or(rest.len())..];
        }
    }
    let end = text.find(|c| !is_name(c)).unwrap_or(text.len());
    let (name, rest) = text.split_at(end);
    let path = if before.is_empty() { name.to_string() } else { format!("{before}::{name}") };
    match rest.strip_prefix("::") {
        Some(rest) => tree(rest, &path, out),
        None => {
            out.push(path);
            // Of a `*`, and of anything else that isn't a name.
            if end == 0 { rest.get(1..).unwrap_or("") } else { rest }
        }
    }
}
