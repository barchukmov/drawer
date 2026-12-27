//! Dependencies point down only (REWRITE-PLAN.md, section 3).
//!
//! Scans every file under `src/` for paths into the crate, both `use` trees and
//! paths written in expressions, and fails on one that points at a higher layer.
//! Test code is scanned too. To classify a module, edit `LAYERS`. `ALLOWED` is
//! today's violations and may only shrink.
//!
//! Module names brought in by `use` (under any name) are followed by lexical
//! scope, and so is `extern crate self as name`.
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

/// Today's upward imports, as (importing module, imported module, sites).
///
/// An entry allows a pair of modules, not particular lines: while `settings` may
/// import `actions`, moving or swapping one such import for another passes. The
/// third field limits that. It counts the sites, meaning every path written out
/// (each name in a `use` group, each path in an expression) that makes the pair.
///
/// - More sites than the count fails. Move the new one down a layer, or raise the
///   count knowing that you are adding to the debt.
/// - Fewer passes; lower the count when you notice.
/// - None fails: delete the entry.
#[rustfmt::skip]
const ALLOWED: &[(&str, &str, usize)] = &[
    ("actions", "clipboard", 1),
    ("actions", "dictation", 2),
    ("actions", "icons", 1),
    ("actions", "jobs", 10),
    ("actions", "main", 3),
    ("actions", "spotlight", 1),
    ("actions", "spotlight::bias", 2),
    ("actions", "spotlight::control", 1),
    ("bindings", "spotlight::bias", 1),
    ("bindings", "spotlight::sources::everything", 1),
    ("calibrate", "keys", 4),
    ("calibrate", "main", 4),
    ("clip", "log", 3),
    ("clip", "main", 3),
    ("clipboard", "jobs", 1),
    ("clipboard", "main", 4),
    ("clipboard", "spotlight", 2),
    ("clipboard", "spotlight::control", 2),
    ("clipboard", "ui", 4),
    ("clipboard::capture", "clipboard", 2),
    ("clipboard::capture", "clipboard::store", 1),
    ("clipboard::capture", "log", 5),
    ("clipboard::capture", "settings", 1),
    ("converting", "spotlight::views", 1),
    ("converting", "ui", 1),
    ("dictation", "spotlight", 1),
    ("dictation", "spotlight::control", 2),
    ("dictation::mic", "dictation::wav", 1),
    ("dictation::mic", "log", 3),
    ("dictation::session", "jobs", 2),
    ("dictation::session", "keys", 2),
    ("dictation::session", "main", 9),
    ("dictation::session", "ui", 12),
    ("dictation::store", "dictation::wav", 5),
    ("elevate", "log", 1),
    ("elevate", "programs", 1),
    ("elevate", "update", 1),
    ("patterns", "icons", 1),
    ("programs", "cleanup", 1),
    ("programs", "dictation::engine", 2),
    ("programs", "tools", 1),
    ("saved_texts", "spotlight::bias", 2),
    ("settings", "actions", 11),
    ("settings", "bindings", 33),
    ("settings", "saved_texts", 7),
    ("settings", "spotlight::bias", 3),
    ("settings", "spotlight::keys", 29),
    ("snip", "main", 3),
    ("snip", "toast", 1),
    ("spotlight::engine", "patterns", 1),
    ("spotlight::engine", "saved_texts", 1),
    ("spotlight::rank", "saved_texts", 2),
    ("spotlight::sources", "spotlight::sources::patterns", 1),
    ("spotlight::sources", "spotlight::sources::pinned", 1),
    ("spotlight::sources", "spotlight::sources::texts", 1),
    ("spotlight::sources::everything", "tools", 2),
    ("spotlight::sources::texts", "clipboard::window", 1),
    ("spotlight::sources::texts", "icons", 1),
    ("tasks", "cleanup", 6),
    ("tasks", "main", 1),
    ("tasks", "toast", 4),
    ("tasks", "ui", 7),
    ("tools", "main", 1),
    ("tools", "spotlight", 1),
    ("update", "ui", 2),
    ("youtube", "ui", 1),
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
fn check(files: &[(String, String)], allowed: &[(&str, &str, usize)]) -> Vec<String> {
    let mut problems = Vec::new();
    // Each violating pair, with the places that make it.
    let mut violated: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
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
        violated.entry((from.as_str(), to.as_str())).or_default().push(format!("src/{file}:{line} `{path}`"));
        if allowed.iter().any(|(f, t, _)| (*f, *t) == (from.as_str(), to.as_str())) {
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
    for (from, to, count) in allowed {
        match violated.get(&(*from, *to)) {
            None => problems.push(format!(
                "tests/layers.rs: (\"{from}\", \"{to}\") is in ALLOWED but no longer happens. Delete the entry."
            )),
            Some(sites) if sites.len() > *count => problems.push(format!(
                "tests/layers.rs: (\"{from}\", \"{to}\") is allowed {count} import sites but now has {}. Fix the new one, or knowingly raise the count in ALLOWED. The sites: {}",
                sites.len(),
                sites.join(", "),
            )),
            Some(_) => {}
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
    /// Where it is written, below the file's module: the name of each inline
    /// module and `{n}` for each other pair of braces.
    scope: Vec<String>,
    path: Vec<String>,
    /// The name a `use` binds, `*` for a glob; `None` for an expression.
    binds: Option<String>,
    line: usize,
}

/// `mod name;` under `#[path = ".."]`.
struct Moved {
    inline: Vec<String>,
    name: String,
    path: String,
}

/// What `parse` finds in one file.
#[derive(Default)]
struct Parsed {
    found: Vec<Found>,
    moved: Vec<Moved>,
    /// `extern crate self as name`.
    crate_names: Vec<String>,
}

/// Returns (file, module) for every file, and every path from one module to another.
fn scan(files: &[(String, String)]) -> (Vec<(String, String)>, Vec<Import>) {
    let parsed: Vec<_> = files.iter().map(|(file, src)| (file, parse(&tokens(src)))).collect();

    // A file is named by where it sits, unless a `#[path]` declaration renames it.
    let mut names: BTreeMap<&str, Vec<String>> = files.iter().map(|(f, _)| (f.as_str(), module_of(f))).collect();
    for (file, Parsed { moved, .. }) in &parsed {
        for m in moved {
            let target = target_file(file, &m.inline, &m.path);
            let Some((key, _)) = files.iter().find(|(f, _)| *f == target) else { continue };
            let mut name = names[file.as_str()].clone();
            name.extend(m.inline.iter().cloned());
            name.push(m.name.clone());
            names.insert(key, name);
        }
    }
    let in_crate = |file: &str, local: &[String]| [names[file].as_slice(), local].concat();
    let mut table = Names {
        modules: names.values().map(|m| m.join("::")).collect(),
        uses: BTreeMap::new(),
        crate_names: parsed.iter().flat_map(|(_, p)| p.crate_names.iter().cloned()).collect(),
    };
    // Every `use` first, so that the order they are written in does not matter.
    for (file, p) in &parsed {
        for f in &p.found {
            let Some(binds) = &f.binds else { continue };
            let uses = table.uses.entry(in_crate(file, &f.scope)).or_default();
            uses.entry(binds.clone()).or_default().push(f.path.clone());
        }
    }

    let mut imports = Vec::new();
    for (file, p) in &parsed {
        let module = &names[file.as_str()];
        for f in &p.found {
            // For each target, the deepest module on the path; the rest is an item in it.
            let targets: BTreeSet<String> = table
                .resolve(&in_crate(file, &f.scope), &f.path, f.binds.is_some(), &mut BTreeSet::new())
                .iter()
                .map(|full| {
                    let to = (0..=full.len()).rev().map(|n| full[..n].join("::")).find(|m| m.is_empty() || table.modules.contains(m));
                    display(&to.unwrap_or_default())
                })
                .collect();
            let from = display(&module.join("::"));
            // `use ::name` was stored with `::` as a segment of its own.
            let path = f.path.join("::").replacen("::::", "::", 1);
            for to in targets.into_iter().filter(|to| *to != from) {
                imports.push(Import { file: file.to_string(), line: f.line, path: path.clone(), from: from.clone(), to });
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

/// The module a scope is in: the scope without its blocks.
fn module_part(scope: &[String]) -> Vec<String> {
    scope.iter().filter(|s| !s.starts_with('{')).cloned().collect()
}

/// The names that paths are resolved against. A scope is a module's path, then
/// whatever `Found::scope` adds inside its file.
struct Names {
    /// The modules that have a file.
    modules: BTreeSet<String>,
    /// Scope to what its `use`s bring in: name (`*` for a glob) to paths.
    uses: BTreeMap<Vec<String>, BTreeMap<String, Vec<Vec<String>>>>,
    /// Other names for the crate root.
    crate_names: BTreeSet<String>,
}

/// The (scope, name) lookups under way, to stop `use a::a` and longer circles.
type Seen = BTreeSet<(Vec<String>, String)>;

impl Names {
    fn has_module(&self, path: &[String]) -> bool {
        path.is_empty() || self.modules.contains(&path.join("::")) || self.uses.contains_key(path)
    }

    /// The full paths from the crate root that `path`, written in `scope`, may
    /// stand for; none if it leads outside the crate. `is_use` says that it is in
    /// a `use`, where even the last segment may name a module.
    fn resolve(&self, scope: &[String], path: &[String], is_use: bool, seen: &mut Seen) -> Vec<Vec<String>> {
        let Some(first) = path.first() else { return Vec::new() };
        let here = module_part(scope);
        let after = |base: &[String], skip: usize| [base, &path[skip..]].concat();
        let full = match first.as_str() {
            "crate" => vec![after(&[], 1)],
            "self" => vec![after(&here, 1)],
            "super" => {
                let supers = path.iter().take_while(|s| *s == "super").count();
                vec![after(&here[..here.len().saturating_sub(supers)], supers)]
            }
            "::" if path.get(1).is_some_and(|n| self.crate_names.contains(n)) => vec![after(&[], 2)],
            "::" => Vec::new(),
            name => self.lookup(scope, name, seen).iter().map(|to| after(to, 1)).collect(),
        };
        full.iter().flat_map(|path| self.follow(&here, path, is_use, seen)).collect()
    }

    /// What a bare first segment stands for: the innermost block that brings the
    /// name in wins, up to the module around it. Outer modules are not visible.
    fn lookup(&self, scope: &[String], name: &str, seen: &mut Seen) -> Vec<Vec<String>> {
        let mut scope = scope.to_vec();
        loop {
            let block = scope.last().is_some_and(|s| s.starts_with('{'));
            if !block {
                let child = [module_part(&scope), vec![name.to_string()]].concat();
                if self.has_module(&child) {
                    return vec![child];
                }
            }
            if let Some(found) = self.imported(&scope, name, seen) {
                return found;
            }
            if !block {
                return if self.crate_names.contains(name) { vec![Vec::new()] } else { Vec::new() };
            }
            scope.pop();
        }
    }

    /// The modules that the `use`s of exactly this scope bring in as `name`;
    /// empty if the name is something outside the crate, which still shadows.
    /// `None` if they do not bring it in, or only as an item of the crate.
    fn imported(&self, scope: &[String], name: &str, seen: &mut Seen) -> Option<Vec<Vec<String>>> {
        let uses = self.uses.get(scope)?;
        let key = (scope.to_vec(), name.to_string());
        if !seen.insert(key.clone()) {
            return None;
        }
        let (mut modules, mut outside) = (Vec::new(), false);
        for path in uses.get(name).into_iter().flatten() {
            let to = self.resolve(scope, path, true, seen);
            outside |= to.is_empty();
            modules.extend(to.into_iter().filter(|m| self.has_module(m)));
        }
        if modules.is_empty() && !outside {
            for glob in uses.get("*").into_iter().flatten() {
                for from in self.resolve(scope, glob, true, seen) {
                    let child = [from.as_slice(), &[name.to_string()]].concat();
                    if self.has_module(&child) {
                        modules.push(child);
                    } else if module_part(scope).starts_with(&from) {
                        modules.extend(self.imported(&from, name, seen).into_iter().flatten());
                    }
                }
            }
        }
        seen.remove(&key);
        (outside || !modules.is_empty()).then_some(modules)
    }

    /// Replaces the `use`d module names that a path goes through, as in
    /// `super::alias::x`. Only those of `writer`, the module the path is in, and
    /// of the modules around it: a private `use` is not visible from elsewhere.
    fn follow(&self, writer: &[String], path: &[String], is_use: bool, seen: &mut Seen) -> Vec<Vec<String>> {
        let mut at = vec![Vec::new()];
        for (n, name) in path.iter().enumerate() {
            // Outside a `use`, the last segment is an item, whatever its name.
            let may_be_module = is_use || n + 1 < path.len();
            at = at
                .into_iter()
                .flat_map(|base: Vec<String>| {
                    let child = [base.as_slice(), std::slice::from_ref(name)].concat();
                    if may_be_module && writer.starts_with(&base) && !self.has_module(&child) {
                        if let Some(to) = self.imported(&base, name, seen).filter(|to| !to.is_empty()) {
                            return to;
                        }
                    }
                    vec![child]
                })
                .collect();
        }
        at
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

/// Words that may stand before the `::` of a `::name` path.
const BEFORE_A_PATH: &[&str] = &["as", "break", "dyn", "else", "for", "if", "impl", "in", "match", "mut", "pub", "return", "where", "while"];

fn parse(t: &[(Token, usize)]) -> Parsed {
    use Token::{Punct, Sep};
    let mut out = Parsed::default();
    // The braces around us, as in `Found::scope`.
    let mut scope: Vec<String> = Vec::new();
    let mut path_attr: Option<String> = None;
    let mut i = 0;
    while i < t.len() {
        match &t[i].0 {
            Punct('#') if is(t, i + 1, Punct('[')) && word(t, i + 2) == Some("path") && is(t, i + 3, Punct('=')) => {
                if let Some((Token::Str(s), _)) = t.get(i + 4) {
                    path_attr = Some(s.clone());
                }
                i += 5;
                continue;
            }
            Punct('{') => {
                scope.push(format!("{{{i}}}"));
                path_attr = None;
            }
            Punct('}') => drop(scope.pop()),
            Punct(';') => path_attr = None,
            Token::Ident(w) if w == "mod" && word(t, i + 1).is_some() => {
                let name = word(t, i + 1).unwrap().to_string();
                if is(t, i + 2, Punct('{')) {
                    scope.push(name);
                    path_attr = None;
                    i += 3;
                } else {
                    if let Some(path) = path_attr.take() {
                        out.moved.push(Moved { inline: module_part(&scope), name, path });
                    }
                    i += 2;
                }
                continue;
            }
            Token::Ident(w) if w == "extern" && word(t, i + 1) == Some("crate") && word(t, i + 2) == Some("self") && word(t, i + 3) == Some("as") => {
                out.crate_names.extend(word(t, i + 4).map(String::from));
            }
            // Not the `use<..>` of a return type.
            Token::Ident(w) if w == "use" && !is(t, i + 1, Punct('<')) => {
                i += 1;
                let mut paths = Vec::new();
                use_tree(t, &mut i, &[], &mut paths);
                for (path, binds, line) in paths {
                    out.found.push(Found { scope: scope.clone(), path, binds, line });
                }
                continue;
            }
            Token::Ident(first) if is(t, i + 1, Sep) => {
                // Skip the middle of a path and `.method::<T>`, but not `..path`.
                let before = |n: usize| i.checked_sub(n).map(|j| &t[j].0);
                // `::name` starts a path too; `a::name` and `Vec<T>::name` do not.
                let leading = before(1) == Some(&Sep)
                    && match before(2) {
                        Some(Token::Ident(w)) => BEFORE_A_PATH.contains(&w.as_str()),
                        Some(Punct('>')) => matches!(before(3), Some(Punct('-' | '='))),
                        other => other != Some(&Sep),
                    };
                let inside = !leading
                    && (before(1) == Some(&Sep) || (before(1) == Some(&Punct('.')) && before(2) != Some(&Punct('.'))));
                if !inside {
                    let line = t[i].1;
                    let mut path = if leading { vec!["::".into(), first.clone()] } else { vec![first.clone()] };
                    while is(t, i + 1, Sep) && word(t, i + 2).is_some() {
                        path.push(word(t, i + 2).unwrap().to_string());
                        i += 2;
                    }
                    out.found.push(Found { scope: scope.clone(), path, binds: None, line });
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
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
            Punct('*') => out.push((path, Some("*".into()), line)),
            _ => {}
        }
        return;
    }
}

// The scanner itself, on made-up sources in the target layout's directories.

fn problems(files: &[(&str, &str)], allowed: &[(&str, &str, usize)]) -> Vec<String> {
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
    assert!(problems(&files, &[("base::a", "features::saved", 1)]).is_empty());
}

#[test]
fn a_stale_allowance_and_an_unplaced_module_fail() {
    let found = problems(&[("base/a.rs", EMPTY), ("surprise.rs", EMPTY)], &[("base::a", "ui", 1)]);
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

#[test]
fn a_name_for_the_crate_is_the_crate() {
    let user = "use drawer::ui::Thing;\nfn f() { drawer::ui::u::g(); ::drawer::ui::u::g() }\nfn h() -> ::drawer::ui::u::T {}\nuse ::drawer as d;\nfn i() { d::ui::u::g() }";
    let found = edges(&[("base/a.rs", user), ("ui/mod.rs", EMPTY), ("ui/u.rs", EMPTY), ("main.rs", "extern crate self as drawer;")]);
    assert_eq!(
        found,
        [
            "base::a>ui 1",
            "base::a>ui::u 2",
            "base::a>ui::u 2",
            "base::a>ui::u 3",
            "base::a>main 4",
            "base::a>ui::u 5",
        ]
    );
    // Declared anywhere; without it the name is another crate's.
    let elsewhere = ("features/b.rs", "#[macro_use]\nextern crate self as drawer;");
    assert_eq!(edges(&[("base/a.rs", "use drawer::ui::u;"), ("ui/u.rs", EMPTY), elsewhere]), ["base::a>ui::u 1"]);
    assert!(edges(&[("base/a.rs", user), ("ui/u.rs", EMPTY)]).is_empty());
}

#[test]
fn a_name_means_what_its_own_scope_says() {
    let siblings = "mod one {\n    use crate::ui::u as dep;\n    fn f() { dep::g() }\n}\nmod two {\n    use crate::base::b as dep;\n    fn f() { dep::g() }\n}\nfn outside() { dep::g() }";
    assert_eq!(
        edges(&[("features/a.rs", siblings), ("ui/u.rs", EMPTY), ("base/b.rs", EMPTY)]),
        ["features::a>ui::u 2", "features::a>ui::u 3", "features::a>base::b 6", "features::a>base::b 7"]
    );
    // A block shadows its module until it ends, also with another crate's name.
    let blocks = "use crate::base::b as dep;\nfn f() {\n    use crate::ui::u as dep;\n    if x { dep::g() }\n}\nfn g() { dep::g() }\nfn h() {\n    use other::dep;\n    dep::g()\n}";
    assert_eq!(
        edges(&[("features/a.rs", blocks), ("ui/u.rs", EMPTY), ("base/b.rs", EMPTY)]),
        ["features::a>base::b 1", "features::a>ui::u 3", "features::a>ui::u 4", "features::a>base::b 6"]
    );
}

#[test]
fn names_may_be_used_before_they_are_declared() {
    let src = "fn f() { c::g() }\nuse b as c;\nuse a::u as b;\nuse crate::ui as a;";
    assert_eq!(
        edges(&[("features/a.rs", src), ("ui/mod.rs", EMPTY), ("ui/u.rs", EMPTY)]),
        ["features::a>ui::u 1", "features::a>ui::u 2", "features::a>ui::u 3", "features::a>ui 4"]
    );
}

#[test]
fn a_child_module_reaches_its_parents_names_only_through_super() {
    let src = "use crate::ui::u as dep;\nmod glob {\n    use super::*;\n    fn f() { dep::g() }\n}\nmod named {\n    use super::dep as other;\n    fn f() { other::g() }\n}\nmod neither {\n    fn f() { dep::g() }\n}";
    assert_eq!(
        edges(&[("features/a.rs", src), ("ui/u.rs", EMPTY)]),
        ["features::a>ui::u 1", "features::a>ui::u 4", "features::a>ui::u 7", "features::a>ui::u 8"]
    );
}

#[test]
fn a_function_is_not_taken_for_a_module_imported_under_its_name() {
    let files = [
        ("features/a/mod.rs", "mod b;\nfn f() { b::dep() }"),
        ("features/a/b.rs", "use crate::ui::u as dep;\npub fn dep() {}\nmod tests {\n    fn f() { super::dep() }\n}"),
        ("ui/u.rs", EMPTY),
    ];
    assert_eq!(edges(&files), ["features::a>features::a::b 2", "features::a::b>ui::u 1"]);
}

#[test]
fn an_allowance_counts_its_sites() {
    let files = [("base/a.rs", "use crate::ui::u::{one, two};"), ("ui/u.rs", EMPTY)];
    assert!(problems(&files, &[("base::a", "ui::u", 2)]).is_empty());
    assert!(problems(&files, &[("base::a", "ui::u", 3)]).is_empty());
    let found = problems(&files, &[("base::a", "ui::u", 1)]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("is allowed 1 import sites but now has 2"), "{found:?}");
    assert!(found[0].contains("src/base/a.rs:1 `crate::ui::u::two`"), "{found:?}");
}
