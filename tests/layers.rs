//! Dependencies point down only (REWRITE-PLAN.md, section 3).
//!
//! Scans every file under `src/` for paths into the crate, both `use` trees and
//! paths written in expressions, and fails on one that points at a higher layer.
//! Test code is scanned too. To classify a module, edit `LAYERS`. `ALLOWED` is
//! today's violations and may only shrink.
//!
//! It reads source text, so it does not see what a macro expands to, or the
//! module behind an item that another module re-exports.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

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

    fn name(self) -> String {
        format!("{self:?}").to_lowercase()
    }
}

/// Module (as after `crate::`; `main` is the crate root) to layer. `x::**` is `x`
/// and everything below it; an exact entry wins over it. A module that matches
/// nothing fails the test, so a new file has to be placed on purpose.
#[rustfmt::skip]
const LAYERS: &[(&str, Layer)] = &[
    // The directories of the target layout.
    ("platform::**", Platform),
    ("base::**", Base),
    ("core::**", Core),
    ("search::**", Search),
    ("collections::**", Collections),
    ("features::**", Features),
    ("tray::**", Tray),
    ("ui::**", Ui),

    // Today's modules, by where they are headed.
    ("http", Platform),
    ("clip", Platform),
    ("elevate", Platform),
    ("startup", Platform),
    ("player", Platform),
    ("clipboard::capture", Platform),
    ("clipboard::picture", Platform),
    ("dictation::mic", Platform),

    ("log", Base),
    ("settings", Base),
    ("tasks", Base),
    ("programs", Base),

    ("actions", Core),
    ("bindings", Core),

    ("spotlight::bias", Search),
    ("spotlight::documents", Search),
    ("spotlight::engine", Search),
    ("spotlight::fuzzy", Search),
    ("spotlight::history", Search),
    ("spotlight::item", Search),
    ("spotlight::rank", Search),
    ("spotlight::recent", Search),
    ("spotlight::source", Search),
    ("spotlight::sources", Search),
    ("spotlight::sources::actions", Search),
    ("spotlight::sources::apps", Search),
    ("spotlight::sources::everything", Search),

    ("saved_texts", Collections),
    ("clipboard::store", Collections),
    ("dictation::store", Collections),

    ("calibrate", Features),
    ("cleanup", Features),
    ("convert", Features),
    ("converting", Features),
    ("layout", Features),
    ("media", Features),
    ("ocr", Features),
    ("patterns", Features),
    ("pdf", Features),
    ("snip", Features),
    ("tools", Features),
    ("update", Features),
    ("youtube", Features),
    ("zoom", Features),
    ("clipboard", Features),
    ("clipboard::copyq", Features),
    ("dictation", Features),
    ("dictation::engine", Features),
    ("dictation::session", Features),
    ("dictation::wav", Features),
    ("spotlight::links", Features),
    ("spotlight::sources::patterns", Features),
    ("spotlight::sources::pinned", Features),
    ("spotlight::sources::texts", Features),

    ("main", Tray),
    ("jobs", Tray),
    ("keys", Tray),

    ("drag", Ui),
    ("icons", Ui),
    ("toast", Ui),
    ("settings_ui::**", Ui),
    ("clipboard::window", Ui),
    ("dictation::window", Ui),
    ("spotlight", Ui),
    ("spotlight::bar", Ui),
    ("spotlight::chrome", Ui),
    ("spotlight::control", Ui),
    ("spotlight::convert", Ui),
    ("spotlight::keys", Ui),
    ("spotlight::preview", Ui),
    ("spotlight::shell", Ui),
    ("spotlight::view", Ui),
    ("spotlight::views::**", Ui),
    ("spotlight::watch", Ui),
];

/// Today's upward imports, as (importing module, imported module). Only delete
/// from this list: the test also fails on an entry that no longer happens.
#[rustfmt::skip]
const ALLOWED: &[(&str, &str)] = &[
    ("actions", "clipboard"),
    ("actions", "dictation"),
    ("actions", "icons"),
    ("actions", "jobs"),
    ("actions", "main"),
    ("actions", "spotlight"),
    ("actions", "spotlight::bias"),
    ("actions", "spotlight::control"),
    ("bindings", "spotlight::bias"),
    ("bindings", "spotlight::sources::everything"),
    ("calibrate", "keys"),
    ("calibrate", "main"),
    ("clip", "log"),
    ("clip", "main"),
    ("clipboard", "jobs"),
    ("clipboard", "main"),
    ("clipboard", "spotlight"),
    ("clipboard", "spotlight::control"),
    ("clipboard", "ui"),
    ("clipboard::capture", "clipboard"),
    ("clipboard::capture", "clipboard::store"),
    ("clipboard::capture", "log"),
    ("clipboard::capture", "settings"),
    ("converting", "spotlight::views"),
    ("converting", "ui"),
    ("dictation", "spotlight"),
    ("dictation", "spotlight::control"),
    ("dictation::mic", "dictation::wav"),
    ("dictation::mic", "log"),
    ("dictation::session", "jobs"),
    ("dictation::session", "keys"),
    ("dictation::session", "main"),
    ("dictation::session", "ui"),
    ("dictation::store", "dictation::wav"),
    ("elevate", "log"),
    ("elevate", "programs"),
    ("elevate", "update"),
    ("patterns", "icons"),
    ("programs", "cleanup"),
    ("programs", "dictation::engine"),
    ("programs", "tools"),
    ("saved_texts", "spotlight::bias"),
    ("settings", "actions"),
    ("settings", "bindings"),
    ("settings", "saved_texts"),
    ("settings", "spotlight::bias"),
    ("settings", "spotlight::keys"),
    ("snip", "main"),
    ("snip", "toast"),
    ("spotlight::engine", "patterns"),
    ("spotlight::engine", "saved_texts"),
    ("spotlight::rank", "saved_texts"),
    ("spotlight::sources", "spotlight::sources::patterns"),
    ("spotlight::sources", "spotlight::sources::pinned"),
    ("spotlight::sources", "spotlight::sources::texts"),
    ("spotlight::sources::everything", "tools"),
    ("spotlight::sources::texts", "clipboard::window"),
    ("spotlight::sources::texts", "icons"),
    ("tasks", "cleanup"),
    ("tasks", "main"),
    ("tasks", "toast"),
    ("tasks", "ui"),
    ("tools", "main"),
    ("tools", "spotlight"),
    ("update", "ui"),
    ("youtube", "ui"),
];

#[test]
fn imports_only_point_down() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    read_sources(&root, &root, &mut files);
    files.sort();
    let problems = check(&files, ALLOWED);
    assert!(problems.is_empty(), "\n\n{}\n", problems.join("\n"));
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
    if let Some((_, layer)) = LAYERS.iter().find(|(m, _)| *m == module) {
        return Some(*layer);
    }
    LAYERS
        .iter()
        .filter_map(|(m, layer)| {
            let dir = m.strip_suffix("::**")?;
            let below = module.strip_prefix(dir)?;
            (below.is_empty() || below.starts_with("::")).then_some((dir.len(), *layer))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, layer)| layer)
}

/// Everything wrong with these sources; empty when they pass.
fn check(files: &[(String, String)], allowed: &[(&str, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut violated = BTreeSet::new();
    let (modules, imports) = scan(files);
    for (file, module) in &modules {
        if layer_of(module).is_none() {
            problems.push(format!(
                "src/{file}: module `{module}` has no layer. Add it to LAYERS in tests/layers.rs."
            ));
        }
    }
    for Import { file, line, path, from, to } in &imports {
        let (Some(a), Some(b)) = (layer_of(from), layer_of(to)) else { continue };
        if a.may_import(b) {
            continue;
        }
        violated.insert((from.as_str(), to.as_str()));
        if allowed.contains(&(from.as_str(), to.as_str())) {
            continue;
        }
        let (rule, fix) = if a.height() == b.height() {
            (
                "search and collections may not import each other",
                "Put the code that needs both in features (features/saved for saved items), or move what they share down to core or below.",
            )
        } else {
            (
                "a module may only import its own layer or below",
                "Move the shared piece down to the importer's layer or below, or have the higher layer pass it in.",
            )
        };
        problems.push(format!(
            "src/{file}:{line}: `{path}`: `{from}` ({}) imports `{to}` ({}), but {rule}. {fix} Do not add it to ALLOWED.",
            a.name(),
            b.name(),
        ));
    }
    for (from, to) in allowed {
        if !violated.contains(&(*from, *to)) {
            problems.push(format!(
                "tests/layers.rs: (\"{from}\", \"{to}\") is in ALLOWED but no longer happens. Delete the entry."
            ));
        }
    }
    problems
}

struct Import {
    file: String,
    line: usize,
    /// As written, with `use` groups expanded.
    path: String,
    from: String,
    to: String,
}

/// A path as found in one file, before it is resolved.
struct Found {
    /// The module it is written in, inline modules included.
    scope: Vec<String>,
    path: Vec<String>,
    /// The name a `use` binds; `None` for a glob or an expression.
    binds: Option<String>,
    line: usize,
}

/// `mod name;` under `#[path = ".."]`.
struct Moved {
    inline: Vec<String>,
    name: String,
    path: String,
}

/// Returns (file, module) for every file, and every path from one module to another.
fn scan(files: &[(String, String)]) -> (Vec<(String, String)>, Vec<Import>) {
    let parsed: Vec<_> = files.iter().map(|(file, src)| (file, parse(&tokens(src)))).collect();

    // A file is named by where it sits, unless a `#[path]` declaration renames it.
    let mut names: BTreeMap<&str, Vec<String>> = files.iter().map(|(f, _)| (f.as_str(), module_of(f))).collect();
    for (file, (_, moved)) in &parsed {
        for m in moved {
            let target = target_file(file, &m.inline, &m.path);
            let Some((key, _)) = files.iter().find(|(f, _)| *f == target) else { continue };
            let mut name = names[file.as_str()].clone();
            name.extend(m.inline.iter().cloned());
            name.push(m.name.clone());
            names.insert(key, name);
        }
    }
    let known: BTreeSet<String> = names.values().map(|m| m.join("::")).collect();

    let mut imports = Vec::new();
    for (file, (found, _)) in &parsed {
        let module = &names[file.as_str()];
        let scope = |inline: &[String]| [module.as_slice(), inline].concat();
        // Names that stand for a module, so that `alias::deeper` is followed too.
        let mut aliases: BTreeMap<String, Vec<Vec<String>>> = BTreeMap::new();
        for f in found {
            let Some(binds) = &f.binds else { continue };
            for full in resolve(&scope(&f.scope), &f.path, &known, &aliases) {
                if known.contains(&full.join("::")) {
                    aliases.entry(binds.clone()).or_default().push(full);
                }
            }
        }
        for f in found {
            for full in resolve(&scope(&f.scope), &f.path, &known, &aliases) {
                // The deepest module on the path; what is left is an item in it.
                let to = (0..=full.len()).rev().map(|n| full[..n].join("::")).find(|m| m.is_empty() || known.contains(m));
                let (from, to) = (display(&module.join("::")), display(&to.unwrap_or_default()));
                if from != to {
                    imports.push(Import { file: file.to_string(), line: f.line, path: f.path.join("::"), from, to });
                }
            }
        }
    }
    let modules = names.iter().map(|(f, m)| (f.to_string(), display(&m.join("::")))).collect();
    (modules, imports)
}

fn display(module: &str) -> String {
    if module.is_empty() { "main".into() } else { module.into() }
}

fn module_of(file: &str) -> Vec<String> {
    let mut parts: Vec<String> = file.trim_end_matches(".rs").split('/').map(String::from).collect();
    let root = parts.len() == 1 && (parts[0] == "main" || parts[0] == "lib");
    if root || parts.last().is_some_and(|p| p == "mod") {
        parts.pop();
    }
    parts
}

/// Where `#[path = "path"]` points, relative to `src/`, by the compiler's rules.
fn target_file(file: &str, inline: &[String], path: &str) -> String {
    let (dir, name) = file.rsplit_once('/').unwrap_or(("", file));
    let mut at = PathBuf::from(dir);
    if !inline.is_empty() {
        if !matches!(name, "mod.rs" | "main.rs" | "lib.rs") {
            at.push(name.trim_end_matches(".rs"));
        }
        at.extend(inline);
    }
    let mut parts: Vec<String> = Vec::new();
    for part in at.join(path).to_string_lossy().replace('\\', "/").split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            p => parts.push(p.into()),
        }
    }
    parts.join("/")
}

/// The full paths from the crate root that `path` may stand for; none if it
/// leads outside the crate.
fn resolve(
    scope: &[String],
    path: &[String],
    known: &BTreeSet<String>,
    aliases: &BTreeMap<String, Vec<Vec<String>>>,
) -> Vec<Vec<String>> {
    let Some(first) = path.first() else { return Vec::new() };
    let after = |base: &[String], skip: usize| [base, &path[skip..]].concat();
    match first.as_str() {
        "crate" => vec![after(&[], 1)],
        "self" => vec![after(scope, 1)],
        "super" => {
            let supers = path.iter().take_while(|s| *s == "super").count();
            vec![after(&scope[..scope.len().saturating_sub(supers)], supers)]
        }
        name => {
            let child = [scope, &path[..1]].concat().join("::");
            if known.contains(&child) {
                vec![after(scope, 0)]
            } else {
                aliases.get(name).into_iter().flatten().map(|to| after(to, 1)).collect()
            }
        }
    }
}

#[derive(PartialEq, Debug)]
enum Token {
    Ident(String),
    Str(String),
    /// `::`
    Sep,
    Punct(char),
}

/// The tokens and their line numbers. Comments are dropped, and string and
/// character literals cannot be mistaken for code.
fn tokens(src: &str) -> Vec<(Token, usize)> {
    let c: Vec<char> = src.chars().collect();
    let at = |i: usize| c.get(i).copied().unwrap_or('\0');
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut out = Vec::new();
    let (mut i, mut line) = (0, 1);
    while i < c.len() {
        let start = i;
        let began = line;
        match c[i] {
            '/' if at(i + 1) == '/' => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if at(i + 1) == '*' => {
                let mut depth = 0;
                while i < c.len() {
                    if c[i] == '/' && at(i + 1) == '*' {
                        depth += 1;
                        i += 2;
                    } else if c[i] == '*' && at(i + 1) == '/' {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            '"' => {
                i += 1;
                while i < c.len() && c[i] != '"' {
                    i += if c[i] == '\\' { 2 } else { 1 };
                }
                out.push((Token::Str(c[start + 1..i.min(c.len())].iter().collect()), began));
                i += 1;
            }
            // A character literal; otherwise the quote of a lifetime.
            '\'' if at(i + 1) == '\\' => {
                i += 3;
                while i < c.len() && c[i] != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '\'' => i += if at(i + 2) == '\'' { 3 } else { 1 },
            ':' if at(i + 1) == ':' => {
                out.push((Token::Sep, line));
                i += 2;
            }
            ch if ident(ch) => {
                while ident(at(i)) {
                    i += 1;
                }
                let word: String = c[start..i].iter().collect();
                let hashes = (i..c.len()).take_while(|&j| c[j] == '#').count();
                if matches!(word.as_str(), "r" | "br" | "cr") && at(i + hashes) == '"' {
                    // A raw string ends at a quote followed by as many hashes.
                    let body = i + hashes + 1;
                    let mut end = body;
                    while end < c.len() && !(c[end] == '"' && (1..=hashes).all(|k| at(end + k) == '#')) {
                        end += 1;
                    }
                    out.push((Token::Str(c[body..end].iter().collect()), began));
                    i = end + 1 + hashes;
                } else if word == "r" && hashes == 1 {
                    i += 1; // `r#name`: the name is read next.
                } else {
                    out.push((Token::Ident(word), line));
                }
            }
            ch => {
                if !ch.is_whitespace() {
                    out.push((Token::Punct(ch), line));
                }
                i += 1;
            }
        }
        line += c[start..i.min(c.len())].iter().filter(|&&ch| ch == '\n').count();
    }
    out
}

fn word(t: &[(Token, usize)], i: usize) -> Option<&str> {
    match t.get(i) {
        Some((Token::Ident(s), _)) => Some(s),
        _ => None,
    }
}

fn is(t: &[(Token, usize)], i: usize, token: Token) -> bool {
    t.get(i).is_some_and(|(x, _)| *x == token)
}

fn parse(t: &[(Token, usize)]) -> (Vec<Found>, Vec<Moved>) {
    use Token::{Punct, Sep};
    let (mut found, mut moved) = (Vec::new(), Vec::new());
    // The inline modules around us, each with the brace depth of its body.
    let mut inline: Vec<(String, usize)> = Vec::new();
    let mut depth = 0;
    let mut path_attr: Option<String> = None;
    let mut i = 0;
    while i < t.len() {
        let scope = |inline: &[(String, usize)]| inline.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
        match &t[i].0 {
            Punct('#') if is(t, i + 1, Punct('[')) && word(t, i + 2) == Some("path") && is(t, i + 3, Punct('=')) => {
                if let Some((Token::Str(s), _)) = t.get(i + 4) {
                    path_attr = Some(s.clone());
                }
                i += 5;
                continue;
            }
            Punct('{') => {
                depth += 1;
                path_attr = None;
            }
            Punct('}') => {
                if inline.last().is_some_and(|(_, d)| *d == depth) {
                    inline.pop();
                }
                depth = depth.saturating_sub(1);
            }
            Punct(';') => path_attr = None,
            Token::Ident(w) if w == "mod" && word(t, i + 1).is_some() => {
                let name = word(t, i + 1).unwrap().to_string();
                if is(t, i + 2, Punct('{')) {
                    inline.push((name, depth + 1));
                } else if let Some(path) = path_attr.take() {
                    moved.push(Moved { inline: scope(&inline), name, path });
                }
                i += 2;
                continue;
            }
            // Not the `use<..>` of a return type.
            Token::Ident(w) if w == "use" && !is(t, i + 1, Punct('<')) => {
                i += 1;
                let mut paths = Vec::new();
                use_tree(t, &mut i, &[], &mut paths);
                for (path, binds, line) in paths {
                    found.push(Found { scope: scope(&inline), path, binds, line });
                }
                continue;
            }
            Token::Ident(first) if is(t, i + 1, Sep) => {
                // Skip the middle of a path and `.method::<T>`, but not `..path`.
                let before = |n: usize| i.checked_sub(n).map(|j| &t[j].0);
                let inside = before(1) == Some(&Sep) || (before(1) == Some(&Punct('.')) && before(2) != Some(&Punct('.')));
                if !inside {
                    let line = t[i].1;
                    let mut path = vec![first.clone()];
                    while is(t, i + 1, Sep) && word(t, i + 2).is_some() {
                        path.push(word(t, i + 2).unwrap().to_string());
                        i += 2;
                    }
                    found.push(Found { scope: scope(&inline), path, binds: None, line });
                }
            }
            _ => {}
        }
        i += 1;
    }
    (found, moved)
}

/// One branch of a `use` tree, as (full path, name it binds, line).
fn use_tree(t: &[(Token, usize)], i: &mut usize, prefix: &[String], out: &mut Vec<(Vec<String>, Option<String>, usize)>) {
    use Token::{Punct, Sep};
    let mut path = prefix.to_vec();
    if path.is_empty() && is(t, *i, Sep) {
        path.push("::".into()); // `use ::name` is another crate.
        *i += 1;
    }
    while let Some((token, line)) = t.get(*i) {
        let line = *line;
        *i += 1;
        match token {
            Token::Ident(s) => {
                path.push(s.clone());
                if is(t, *i, Sep) {
                    *i += 1;
                    continue;
                }
                // `a::{self}` is `a`.
                if path.len() > 1 && s == "self" {
                    path.pop();
                }
                let mut binds = path.last().cloned();
                if word(t, *i) == Some("as") {
                    binds = word(t, *i + 1).map(String::from);
                    *i += 2;
                }
                out.push((path, binds, line));
            }
            Punct('{') => {
                while *i < t.len() && !is(t, *i, Punct('}')) {
                    let before = *i;
                    use_tree(t, i, &path, out);
                    if is(t, *i, Punct(',')) || *i == before {
                        *i += 1;
                    }
                }
                *i += 1;
            }
            Punct('*') => out.push((path, None, line)),
            _ => {}
        }
        return;
    }
}

// The scanner itself, on made-up sources in the target layout's directories.

fn problems(files: &[(&str, &str)], allowed: &[(&str, &str)]) -> Vec<String> {
    let files: Vec<_> = files.iter().map(|(f, s)| (f.to_string(), s.to_string())).collect();
    check(&files, allowed)
}

/// "from>to line" for every import between modules.
fn edges(files: &[(&str, &str)]) -> Vec<String> {
    let files: Vec<_> = files.iter().map(|(f, s)| (f.to_string(), s.to_string())).collect();
    scan(&files).1.iter().map(|i| format!("{}>{} {}", i.from, i.to, i.line)).collect()
}

const EMPTY: &str = "";

#[test]
fn grouped_and_nested_imports() {
    let found = edges(&[
        ("features/a.rs", "use crate::{background, base::{self, storage::{read, edit as change}}, platform::*};"),
        ("base/mod.rs", EMPTY),
        ("base/storage.rs", EMPTY),
        ("platform/mod.rs", EMPTY),
        ("main.rs", EMPTY),
    ]);
    assert_eq!(
        found,
        [
            "features::a>main 1",
            "features::a>base 1",
            "features::a>base::storage 1",
            "features::a>base::storage 1",
            "features::a>platform 1",
        ]
    );
}

#[test]
fn multi_line_and_public_uses() {
    let found = edges(&[
        ("features/a.rs", "pub use crate::base::x;\npub(crate) use crate::{\n    base::y,\n    platform::{\n        z,\n    },\n};"),
        ("base/x.rs", EMPTY),
        ("base/y.rs", EMPTY),
        ("platform/z.rs", EMPTY),
    ]);
    assert_eq!(found, ["features::a>base::x 1", "features::a>base::y 3", "features::a>platform::z 5"]);
}

#[test]
fn self_and_super_are_relative_to_the_file() {
    let found = edges(&[
        ("features/a/b.rs", "use super::c;\nuse super::{d::X, Y};\nuse self::e::Z;\nmod tests {\n    use super::*;\n    use super::super::c;\n    fn f() { super::super::d::g() }\n}"),
        ("features/a/mod.rs", EMPTY),
        ("features/a/c.rs", EMPTY),
        ("features/a/d.rs", EMPTY),
        ("features/a/b/e.rs", EMPTY),
    ]);
    assert_eq!(
        found,
        [
            "features::a::b>features::a::c 1",
            "features::a::b>features::a::d 2",
            "features::a::b>features::a 2",
            "features::a::b>features::a::b::e 3",
            "features::a::b>features::a::c 6",
            "features::a::b>features::a::d 7",
        ]
    );
}

#[test]
fn paths_in_expressions_and_through_names() {
    let found = edges(&[
        (
            "features/a.rs",
            "use crate::base;\nuse crate::base::x as y;\nfn f() { crate::platform::z(); base::x::g(); y::g(); let _ = 0..crate::base::x::N; }\nfn h() { v.iter().collect::<Vec<_>>(); ::base::x(); std::mem::take(v) }",
        ),
        ("base/mod.rs", EMPTY),
        ("base/x.rs", EMPTY),
        ("platform/z.rs", EMPTY),
    ]);
    assert_eq!(
        found,
        [
            "features::a>base 1",
            "features::a>base::x 2",
            "features::a>platform::z 3",
            "features::a>base::x 3",
            "features::a>base::x 3",
            "features::a>base::x 3",
        ]
    );
}

#[test]
fn a_child_named_without_crate_is_seen() {
    let found = edges(&[("clipboard/mod.rs", "pub mod window;\nfn f() { window::open() }"), ("clipboard/window.rs", EMPTY)]);
    assert_eq!(found, ["clipboard>clipboard::window 2"]);
}

#[test]
fn comments_and_strings_are_not_imports() {
    let src = concat!(
        "// use crate::ui::a;\n",
        "/* use crate::ui::b; /* nested */ use crate::ui::c; */\n",
        "/// `crate::ui::d`\n",
        "const A: &str = \"use crate::ui::e; \\\" crate::ui::f\";\n",
        "const B: &str = r#\"\n\"use crate::ui::g;\n\"#;\n",
        "const C: (char, char, &[u8]) = ('\"', '\\'', b\"use crate::ui::h;\");\n",
        "fn f<'a>(x: &'a str) -> &'a str { x }\n",
        "use crate::ui::real;\n",
    );
    assert_eq!(edges(&[("platform/a.rs", src), ("ui/real.rs", EMPTY)]), ["platform::a>ui::real 10"]);
}

#[test]
fn search_may_not_import_collections() {
    let found = problems(&[("search/a.rs", "\nuse crate::collections::b::Entry;"), ("collections/b.rs", EMPTY)], &[]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with(
        "src/search/a.rs:2: `crate::collections::b::Entry`: `search::a` (search) imports `collections::b` (collections)"
    ));
    assert!(found[0].contains("may not import each other"));
}

#[test]
fn collections_may_not_import_search() {
    let found = problems(&[("collections/a.rs", "fn f() { crate::search::b::g() }"), ("search/b.rs", EMPTY)], &[]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("`collections::a` (collections) imports `search::b` (search)"));
}

#[test]
fn upward_fails_and_the_rest_passes() {
    let files = [
        ("base/a.rs", "use crate::features::saved;"),
        ("features/saved.rs", "use crate::{search::s, collections::c, base::a, features::other};"),
        ("features/other.rs", EMPTY),
        ("search/s.rs", EMPTY),
        ("collections/c.rs", EMPTY),
        ("tray/t.rs", "use crate::ui::u;"),
        ("ui/u.rs", "use crate::tray::t;"),
    ];
    let found = problems(&files, &[]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("src/base/a.rs:1:"), "{found:?}");
    assert!(problems(&files, &[("base::a", "features::saved")]).is_empty());
}

#[test]
fn a_stale_allowance_and_an_unplaced_module_fail() {
    let found = problems(&[("base/a.rs", EMPTY), ("surprise.rs", EMPTY)], &[("base::a", "ui")]);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].contains("`surprise` has no layer"));
    assert!(found[1].contains("Delete the entry"));
}

#[test]
fn a_path_attribute_renames_the_file() {
    let found = edges(&[
        ("base/mod.rs", "#[path = \"../elsewhere/real.rs\"]\npub mod storage;"),
        ("elsewhere/real.rs", "use crate::ui::u;"),
        ("ui/u.rs", "use crate::base::storage::read;"),
    ]);
    assert_eq!(found, ["base::storage>ui::u 1", "ui::u>base::storage 1"]);
}
