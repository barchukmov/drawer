//! The user's say in the order: pinned items, nicknames, favorite folders,
//! and folders or items pushed to the back.
//!
//! - **Pinned** items come first, in the user's order, for as long as the
//!   query still matches them: pin After Effects and `a`, `af`, `after e`
//!   all bring it up top.
//! - A **nickname** (`b3.1` for the launcher in `Blender 3.1`) puts its
//!   item first when typed in full, and high while being typed (from the
//!   start, or anywhere: "2.79" finds "Blender 2.79"). A nicknamed item
//!   also stays above every unnamed one that matches its own title.
//! - Results inside a **favorite folder** rise; results inside a **buried
//!   folder** (node_modules, temp...) or **buried items** sink.
//!
//! Kept in `drawer-bias.tsv` next to the exe, shared by the bar and the
//! settings window (separate processes). Each process caches it and reads it
//! again when the file changes. Without a file, a few noisy folders are
//! buried by default. A file that can't be read, or is damaged, is not that:
//! it is never written over.

use crate::base::storage::{self, StorageError};
use crate::bindings::move_to;
use crate::core::refs::ItemRef;
use std::fs;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Result inside a favorite folder.
pub const FAVORITE_FOLDER: f32 = 25.;
/// Result inside a buried folder.
pub const BURIED_FOLDER: f32 = -60.;
/// A buried item.
pub const BURIED_ITEM: f32 = -80.;
/// A pinned item the query matches; minus its place in the list.
pub const PINNED: f32 = 10_000.;
/// The query is an item's nickname, in full.
pub const NICK_EXACT: f32 = 20_000.;
/// The query starts an item's nickname.
pub const NICK_PREFIX: f32 = 8_000.;
/// The query is found inside an item's nickname, or fuzzily: below a prefix.
pub const NICK_INSIDE: f32 = 5_000.;
/// An item with a nickname whose own title the query matches. Well above any
/// unnamed item's score (title 100 + boosts), under pins and nickname hits;
/// the title match still orders the nicknamed among themselves.
pub const NICK_TITLE: f32 = 4_000.;

/// Folders buried until the user changes the list. Plain names match a
/// folder of that name anywhere; paths (and %VARS%) match that folder.
pub const DEFAULT_BURIED: &[&str] = &["node_modules", ".git", "target", "$recycle.bin", "%TEMP%", "AppData", r"Windows\WinSxS", r".cargo\registry"];

/// The file's first line.
const HEADING: &str = "# drawer search bias: pin / nick / bury / favorite-folder / buried-folder, tab-separated";

#[derive(Clone, Debug, PartialEq)]
pub struct Nick {
    /// As typed, lowercased.
    pub nick: String,
    pub item: ItemRef,
    /// Its picture, as a shell parsing name whose Windows icon is drawn: a
    /// path (.exe, .lnk, .ico, or an image for its picture) or
    /// `shell:AppsFolder\...`. None = the item's own icon.
    pub icon: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Bias {
    /// Hard favorites, best first.
    pub pinned: Vec<ItemRef>,
    pub nicks: Vec<Nick>,
    pub buried_items: Vec<ItemRef>,
    pub favorite_folders: Vec<String>,
    pub buried_folders: Vec<String>,
}

impl Bias {
    fn defaults() -> Bias {
        Bias { buried_folders: DEFAULT_BURIED.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    pub fn pin_index(&self, id: &str) -> Option<usize> {
        self.pinned.iter().position(|s| s.id == id)
    }

    pub fn is_buried(&self, id: &str) -> bool {
        self.buried_items.iter().any(|s| s.id == id)
    }

    pub fn nicks_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.nicks.iter().filter(move |n| n.item.id == id).map(|n| n.nick.as_str())
    }

    /// The folder's own bias for a path: favorite up, buried down, 0 if
    /// neither (or not a path). The deepest matching folder wins: a
    /// favorite inside AppData rises, node_modules inside a favorite sinks.
    pub fn folder_boost(&self, id: &str) -> f32 {
        if !is_path(id) {
            return 0.;
        }
        let p = format!("{}\\", id.trim_end_matches('\\').to_lowercase());
        let best = |list: &[String]| list.iter().filter_map(|f| folder_match(f, &p)).max();
        match (best(&self.favorite_folders), best(&self.buried_folders)) {
            (Some(f), Some(b)) if f >= b => FAVORITE_FOLDER,
            (Some(_), None) => FAVORITE_FOLDER,
            (_, Some(_)) => BURIED_FOLDER,
            (None, None) => 0.,
        }
    }

    /// The item's nickname this query finds it by: the one it spells in full,
    /// else the best it starts, else the best it is found inside. With the
    /// byte ranges of the nickname, as typed, to highlight.
    pub fn nick_for(&self, query: &str, item_id: &str) -> Option<(String, Vec<Range<usize>>)> {
        self.best_nick(&norm(query), item_id).map(|(n, _, ranges)| (n.nick.clone(), ranges))
    }

    /// The icon to show for the item: the matched nickname's if it has one,
    /// else the first any of its nicknames has.
    pub fn icon_for(&self, query: &str, item_id: &str) -> Option<&str> {
        let matched = self.best_nick(&norm(query), item_id).and_then(|(n, ..)| n.icon.as_deref());
        matched.or_else(|| self.icon_of(item_id))
    }

    /// The nickname of the item `q` (normalized) finds best, how well, and
    /// where it matched.
    fn best_nick(&self, q: &str, item_id: &str) -> Option<(&Nick, f32, Vec<Range<usize>>)> {
        if q.is_empty() {
            return None;
        }
        self.nicks
            .iter()
            .filter(|n| n.item.id == item_id)
            .filter_map(|n| nick_match(q, &n.nick).map(|(tier, fuzzy_score, ranges)| (n, tier, fuzzy_score, ranges)))
            // best tier, then the better fuzzy fit, then the shorter name
            .max_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)).then(b.0.nick.len().cmp(&a.0.nick.len())))
            .map(|(n, tier, _, ranges)| (n, tier, ranges))
    }

    /// Everything the bias adds to an item's score for this query.
    pub fn score(&self, query: &str, item_id: &str, title: &str) -> f32 {
        let q = norm(query);
        let mut s = self.folder_boost(item_id);
        let buried = self.is_buried(item_id);
        if buried {
            s += BURIED_ITEM;
        }
        if q.is_empty() {
            return s;
        }
        let mut nick = self.best_nick(&q, item_id).map_or(0., |(_, tier, _)| tier);
        let title_match = super::fuzzy::fuzzy(&q, title).is_some();
        // A buried item stays down unless the nickname itself was typed.
        if nick == 0. && !buried && title_match && self.nicks_of(item_id).next().is_some() {
            nick = NICK_TITLE;
        }
        s += nick;
        if let Some(i) = self.pin_index(item_id) {
            if nick > 0. || title_match {
                s += PINNED - i as f32 * 10.;
            }
        }
        s
    }

    /// The saved items this query should bring up at once, before any
    /// source answers: nicknamed items it finds (by nickname or title) and
    /// pins it matches.
    pub fn wanted(&self, query: &str) -> Vec<ItemRef> {
        let q = norm(query);
        if q.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<ItemRef> = Vec::new();
        let mut add = |s: &ItemRef| {
            if !out.iter().any(|o| o.id == s.id) {
                out.push(s.clone());
            }
        };
        for n in &self.nicks {
            if nick_match(&q, &n.nick).is_some() {
                add(&n.item);
            }
        }
        for n in &self.nicks {
            if !self.is_buried(&n.item.id) && super::fuzzy::fuzzy(&q, &n.item.title).is_some() {
                add(&n.item);
            }
        }
        for p in &self.pinned {
            if super::fuzzy::fuzzy(&q, &p.title).is_some() {
                add(p);
            }
        }
        out
    }

    // -------------------------------------------------------- changes ----

    // Each says what the user wants, not "the other way around": what they saw
    // may not be what the file says. If it's so already, nothing changes.

    /// Pins it, below the other pins, or unpins it.
    pub fn set_pinned(&mut self, item: ItemRef, on: bool) {
        if !on {
            self.pinned.retain(|s| s.id != item.id);
        } else if self.pin_index(&item.id).is_none() {
            self.buried_items.retain(|s| s.id != item.id);
            self.pinned.push(item);
        }
    }

    /// Moves a pin to this place, wherever it is by now.
    pub fn move_pin(&mut self, id: &str, to: usize) {
        if let Some(from) = self.pin_index(id) {
            move_to(&mut self.pinned, from, to);
        }
    }

    /// The same for a nickname.
    pub fn move_nick(&mut self, nick: &str, to: usize) {
        if let Some(from) = self.nicks.iter().position(|n| n.nick == nick) {
            move_to(&mut self.nicks, from, to);
        }
    }

    pub fn set_buried(&mut self, item: ItemRef, on: bool) {
        if !on {
            self.buried_items.retain(|s| s.id != item.id);
        } else if !self.is_buried(&item.id) {
            self.pinned.retain(|s| s.id != item.id);
            self.buried_items.push(item);
        }
    }

    /// With what `now` has of an item in its place, where it has something: it may
    /// be called something else since. To show and to match, not to save.
    pub fn titled(&self, now: impl Fn(&ItemRef) -> Option<ItemRef>) -> Bias {
        let mut b = self.clone();
        for s in b.pinned.iter_mut().chain(&mut b.buried_items).chain(b.nicks.iter_mut().map(|n| &mut n.item)) {
            if let Some(now) = now(s) {
                *s = now;
            }
        }
        b
    }

    /// Sets a nickname's icon (see [`Nick::icon`]), or removes it.
    pub fn set_nick_icon(&mut self, nick: &str, icon: Option<String>) {
        let key = norm(nick);
        if let Some(n) = self.nicks.iter_mut().find(|n| n.nick.to_lowercase() == key) {
            n.icon = icon;
        }
    }

    /// The icon of the item's first nickname that has one.
    pub fn icon_of(&self, id: &str) -> Option<&str> {
        self.nicks.iter().filter(|n| n.item.id == id).find_map(|n| n.icon.as_deref())
    }

    pub fn set_favorite_folder(&mut self, folder: &str, on: bool) {
        let f = folder.trim().trim_end_matches('\\');
        if !on {
            self.favorite_folders.retain(|x| !x.eq_ignore_ascii_case(f));
        } else if !f.is_empty() && !self.is_favorite_folder(f) {
            self.favorite_folders.push(f.to_string());
        }
    }

    pub fn is_favorite_folder(&self, folder: &str) -> bool {
        let f = folder.trim().trim_end_matches('\\');
        self.favorite_folders.iter().any(|x| x.eq_ignore_ascii_case(f))
    }

    pub fn add_buried_folder(&mut self, folder: &str) {
        let f = folder.trim().trim_end_matches('\\').to_string();
        if !f.is_empty() && !self.buried_folders.iter().any(|x| x.eq_ignore_ascii_case(&f)) {
            self.buried_folders.push(f);
        }
    }

    /// Nothing in it is the user's own.
    pub fn is_unset(&self) -> bool {
        *self == Bias::default() || *self == Bias::defaults()
    }

    // ----------------------------------------------------------- file ----

    #[cfg(test)]
    fn parse(text: &str) -> Bias {
        Bias::parse_lines(text).0
    }

    /// Saved and read again.
    #[cfg(test)]
    pub fn again(&self) -> Bias {
        Bias::parse(&self.to_text())
    }

    /// What can be read of the list, and the number of the first line that
    /// isn't one of ours: it is damaged, and wouldn't survive a save.
    ///
    /// A last line without its line end is taken as whole, as an editor may
    /// leave it so. The risk: every version ends the file with one, so it may
    /// also be cut there, and then a shortened title or path, or the loss of
    /// the lines after it, goes unnoticed. Accepted, as saves replace the file
    /// in one step and a cut one can only come from an older version.
    fn parse_lines(text: &str) -> (Bias, Option<usize>) {
        let mut b = Bias::default();
        let mut damaged = None;
        for (i, line) in text.strip_prefix('\u{feff}').unwrap_or(text).lines().enumerate() {
            let f: Vec<&str> = line.split('\t').collect();
            let saved = |at: usize| -> Option<ItemRef> {
                Some(ItemRef { source: f.get(at)?.to_string(), id: f.get(at + 1)?.to_string(), title: f.get(at + 2).unwrap_or(&"").to_string() })
            };
            let whole = match f[0] {
                "pin" => {
                    b.pinned.extend(saved(1));
                    (3..=4).contains(&f.len())
                }
                "bury" => {
                    b.buried_items.extend(saved(1));
                    (3..=4).contains(&f.len())
                }
                "nick" => {
                    if let (Some(n), Some(item)) = (f.get(1), saved(2)) {
                        let icon = f.get(5).filter(|s| !s.is_empty()).map(|s| s.to_string());
                        b.nicks.push(Nick { nick: n.to_string(), item, icon });
                    }
                    (4..=6).contains(&f.len())
                }
                "favorite-folder" => {
                    b.favorite_folders.extend(f.get(1).map(|s| s.to_string()));
                    f.len() == 2
                }
                "buried-folder" => {
                    b.buried_folders.extend(f.get(1).map(|s| s.to_string()));
                    f.len() == 2
                }
                // The start of our heading: a file cut short there.
                _ if i == 0 && line.starts_with('#') => line == HEADING || !HEADING.starts_with(line),
                _ => line.trim().is_empty() || line.starts_with('#'),
            };
            // A write that lost power can leave zeros.
            if !whole || line.contains('\0') {
                damaged.get_or_insert(i + 1);
            }
        }
        (b, damaged)
    }

    fn to_text(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n', '\r', '\0'], " ");
        let saved = |s: &ItemRef| format!("{}\t{}\t{}", clean(&s.source), clean(&s.id), clean(&s.title));
        let mut out = format!("{HEADING}\n");
        for s in &self.pinned {
            out += &format!("pin\t{}\n", saved(s));
        }
        for n in &self.nicks {
            out += &format!("nick\t{}\t{}", clean(&n.nick), saved(&n.item));
            if let Some(icon) = &n.icon {
                out += &format!("\t{}", clean(icon));
            }
            out.push('\n');
        }
        for s in &self.buried_items {
            out += &format!("bury\t{}\n", saved(s));
        }
        for f in &self.favorite_folders {
            out += &format!("favorite-folder\t{}\n", clean(f));
        }
        for f in &self.buried_folders {
            out += &format!("buried-folder\t{}\n", clean(f));
        }
        out
    }
}

/// Single spaces, case kept.
fn tidy(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How a normalized query finds a nickname: its tier (the score constants),
/// the fuzzy score for telling inside matches apart, and the byte ranges of
/// the nickname as typed. Folding is char by char, as in `fuzzy`, so ranges
/// stay valid where lowercasing a whole string would change byte lengths.
fn nick_match(q: &str, nick: &str) -> Option<(f32, f32, Vec<Range<usize>>)> {
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let q: Vec<char> = q.chars().map(fold).collect();
    let mut chars = nick.char_indices();
    let mut seen = 0;
    let mut end = 0;
    let mut same = true;
    for &c in &q {
        match chars.next() {
            Some((i, n)) if fold(n) == c => {
                seen += 1;
                end = i + n.len_utf8();
            }
            _ => {
                same = false;
                break;
            }
        }
    }
    if same && seen > 0 {
        let whole = chars.next().is_none();
        return Some((if whole { NICK_EXACT } else { NICK_PREFIX }, 100., vec![0..end]));
    }
    let m = super::fuzzy::fuzzy(&q.iter().collect::<String>(), nick)?;
    Some((NICK_INSIDE, m.score, m.ranges))
}

/// Single spaces, lower case: for comparing.
fn norm(s: &str) -> String {
    tidy(s).to_lowercase()
}

fn is_path(id: &str) -> bool {
    let b = id.as_bytes();
    id.starts_with("\\\\") || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// Expands %VARS% in a folder entry.
fn expand(entry: &str) -> String {
    let mut out = String::new();
    let mut rest = entry;
    while let Some(i) = rest.find('%') {
        out += &rest[..i];
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) => {
                let name = &after[..j];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out += &v,
                    _ => out += &format!("%{name}%"),
                }
                rest = &after[j + 1..];
            }
            None => {
                out += &rest[i..];
                rest = "";
            }
        }
    }
    out + rest
}

/// How deep in `p` the match ends, if folder entry `f` holds the
/// lowercased path `p` (which ends in `\`).
fn folder_match(f: &str, p: &str) -> Option<usize> {
    let f = expand(f.trim()).to_lowercase();
    let f = f.trim_end_matches('\\');
    if f.is_empty() {
        return None;
    }
    if is_path(f) {
        let f = format!("{f}\\");
        return p.starts_with(&f).then_some(f.len());
    }
    let seg = format!("\\{}\\", f.trim_start_matches('\\'));
    p.rfind(&seg).map(|i| i + seg.len())
}

fn file() -> PathBuf {
    std::env::current_exe().map(|p| p.with_file_name("drawer-bias.tsv")).unwrap_or_else(|_| "drawer-bias.tsv".into())
}

/// A storage failure, for the user. A file that isn't text is as damaged as
/// one with a bad line.
fn failed(e: StorageError) -> String {
    match &e {
        StorageError::Read { error, .. } if error.kind() == ErrorKind::InvalidData => damaged("drawer-bias.tsv next to drawer.exe is damaged"),
        _ => e.about("the pins and nicknames"),
    }
}

/// Even an empty list has its heading, so an empty file was cut short.
fn emptied() -> String {
    damaged("drawer-bias.tsv next to drawer.exe is empty")
}

/// Short enough for the bar's bottom line.
fn damaged(what: &str) -> String {
    format!("{what}. Repair it, or delete the file to reset your pins.")
}

fn damaged_line(line: usize) -> String {
    damaged(&format!("In drawer-bias.tsv next to drawer.exe, line {line} is damaged"))
}

/// The whole list in the file's text (None if there's no file), or an error.
fn whole(text: Option<&str>) -> Result<Bias, String> {
    let Some(text) = text else { return Ok(Bias::defaults()) };
    if text.trim().is_empty() {
        return Err(emptied());
    }
    match Bias::parse_lines(text) {
        (b, None) => Ok(b),
        (_, Some(line)) => Err(damaged_line(line)),
    }
}

/// The whole list, or an error.
fn load_at(path: &Path) -> Result<Bias, String> {
    whole(storage::read(path).map_err(failed)?.as_deref())
}

/// The list as it can be shown, and whether that's all of it. Of a damaged
/// file it's what can be read; if it can't be read, the last one stays.
fn show_at(path: &Path, last: Option<Arc<Bias>>) -> (Arc<Bias>, Result<(), String>) {
    let kept = |e| (last.unwrap_or_else(|| Arc::new(Bias::defaults())), Err(e));
    match storage::read(path).map_err(failed) {
        Ok(None) => (Arc::new(Bias::defaults()), Ok(())),
        Ok(Some(text)) if text.trim().is_empty() => kept(emptied()),
        Ok(Some(text)) => {
            let (b, bad) = Bias::parse_lines(&text);
            (Arc::new(b), bad.map_or(Ok(()), |line| Err(damaged_line(line))))
        }
        Err(e) => kept(e),
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

struct Cache {
    bias: Arc<Bias>,
    stamp: Option<SystemTime>,
    checked: Instant,
    /// Why this may not be all the file says: it couldn't be read, or is
    /// damaged.
    problem: Option<String>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
/// How often `current` looks at the file's time.
const RECHECK: Duration = Duration::from_millis(500);

/// The bias, from memory; re-read when the file changed (checked at most
/// every half second). For showing and ranking: what an edit depends on comes
/// from `load`.
pub fn current() -> Arc<Bias> {
    refresh(&mut CACHE.lock().unwrap_or_else(|p| p.into_inner()), &file(), RECHECK).bias.clone()
}

/// The same as the file is now, and what's wrong with that, if it isn't all of
/// it. Edits are refused then.
pub fn look() -> (Arc<Bias>, Option<String>) {
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let c = refresh(&mut cache, &file(), Duration::ZERO);
    (c.bias.clone(), c.problem.clone())
}

/// Looks at the file unless that was less than `recent` ago. After a failed read,
/// it's read again at every look, changed or not.
fn refresh<'a>(cache: &'a mut Option<Cache>, path: &Path, recent: Duration) -> &'a Cache {
    let now = match cache.take() {
        Some(c) if c.checked.elapsed() < recent => c,
        Some(c) if c.problem.is_none() && modified(path) == c.stamp => Cache { checked: Instant::now(), ..c },
        old => {
            let stamp = modified(path);
            let (last, known) = old.map_or((None, None), |c| (Some(c.bias), c.problem));
            let (bias, read) = show_at(path, last);
            let problem = read.err();
            if problem.is_some() && known.is_none() {
                crate::log!("could not load search preferences");
            }
            Cache { bias, stamp, checked: Instant::now(), problem }
        }
    };
    cache.insert(now)
}

/// The bias as the file has it now, or why it can't be read.
pub fn load() -> Result<Bias, String> {
    load_at(&file())
}

/// Changes the bias on a fresh read of the file and saves it. If either
/// fails, the file stays as it is.
pub fn update(f: impl FnOnce(&mut Bias)) -> Result<(), String> {
    try_update(|b| {
        f(b);
        Ok(())
    })
}

/// [`update`] for a change that may be refused: the file then stays as it is.
pub fn try_update<E: From<String>>(f: impl FnOnce(&mut Bias) -> Result<(), E>) -> Result<(), E> {
    let mut g = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let b = try_edit_at(&file(), f)?;
    // No time: the file is no longer locked, so its time may already be that
    // of another process's edit. The next look reads it again.
    *g = Some(Cache { bias: Arc::new(b), stamp: None, checked: Instant::now(), problem: None });
    Ok(())
}

/// The bar and settings take turns for the whole read, edit and replace (see
/// [`storage::edit`]).
fn try_edit_at<E: From<String>>(path: &Path, f: impl FnOnce(&mut Bias) -> Result<(), E>) -> Result<Bias, E> {
    let mut done = None;
    let mut refused = None;
    let saved = storage::edit(path, |old| {
        let mut b = whole(old)?;
        if let Err(e) = f(&mut b) {
            refused = Some(e);
            return Err(String::new()); // `refused` says why
        }
        let text = b.to_text();
        done = Some(b);
        Ok(text)
    });
    if let Some(e) = refused {
        return Err(e);
    }
    saved.map_err(failed)?;
    Ok(done.expect("a saved edit made the list"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::windows::process::CommandExt as _;
    use super::*;

    fn saved(id: &str, title: &str) -> ItemRef {
        ItemRef { source: "t".into(), id: id.into(), title: title.into() }
    }

    /// Typed in the box for a new nickname of the item.
    fn nick(b: &mut Bias, name: &str, item: ItemRef) {
        crate::spotlight::names::NameBox::new(item, None).save(name, |edit| edit(b)).unwrap();
    }

    #[test]
    fn folders() {
        let mut b = Bias::defaults();
        assert_eq!(b.folder_boost(r"C:\code\app\node_modules\x\index.js"), BURIED_FOLDER);
        assert_eq!(b.folder_boost(r"C:\code\app\src\main.rs"), 0.);
        assert_eq!(b.folder_boost(r"C:\code\TARGET\debug\a.exe"), BURIED_FOLDER);
        assert_eq!(b.folder_boost(r"C:\Windows\WinSxS\foo.dll"), BURIED_FOLDER);
        assert_eq!(b.folder_boost("shell:AppsFolder\\x"), 0.);
        b.set_favorite_folder(r"C:\code\app\", true);
        assert_eq!(b.folder_boost(r"C:\code\app\src\main.rs"), FAVORITE_FOLDER);
        assert_eq!(b.folder_boost(r"C:\code\app"), FAVORITE_FOLDER); // the folder itself
        assert_eq!(b.folder_boost(r"C:\code\apple\x"), 0.); // not a prefix of a name
        // the deeper rule wins
        assert_eq!(b.folder_boost(r"C:\code\app\node_modules\x"), BURIED_FOLDER);
        b.set_favorite_folder(r"C:\Users\me\AppData\Roaming\Blender", true);
        assert_eq!(b.folder_boost(r"C:\Users\me\AppData\Roaming\Blender\x.py"), FAVORITE_FOLDER);
        b.add_buried_folder(r"C:\code\app\old");
        assert_eq!(b.folder_boost(r"C:\code\app\old\x"), BURIED_FOLDER);
    }

    #[test]
    fn env_vars() {
        std::env::set_var("DRAWER_BIAS_TEST", r"D:\scratch");
        assert_eq!(expand(r"%DRAWER_BIAS_TEST%\x"), r"D:\scratch\x");
        assert_eq!(expand("%NOPE_NOT_SET_ZZ%"), "%NOPE_NOT_SET_ZZ%");
        assert_eq!(expand("50%"), "50%");
        let b = Bias { buried_folders: vec!["%DRAWER_BIAS_TEST%".into()], ..Default::default() };
        assert_eq!(b.folder_boost(r"D:\scratch\a.txt"), BURIED_FOLDER);
    }

    #[test]
    fn pins_hold_while_query_matches() {
        let mut b = Bias::default();
        b.set_pinned(saved("ae", "Adobe After Effects 2025"), true);
        b.set_pinned(saved("ai", "Adobe Illustrator"), true);
        assert!(b.score("a", "ae", "Adobe After Effects 2025") > PINNED - 1.);
        assert!(b.score("after e", "ae", "Adobe After Effects 2025") > PINNED - 1.);
        assert!(b.score("a", "ae", "Adobe After Effects 2025") > b.score("a", "ai", "Adobe Illustrator"));
        assert!(b.score("blender", "ae", "Adobe After Effects 2025") < 1.);
        b.move_pin("ai", 0);
        assert!(b.score("a", "ai", "Adobe Illustrator") > b.score("a", "ae", "Adobe After Effects 2025"));
        assert_eq!(b.wanted("ad").len(), 2);
        assert!(b.wanted("zz").is_empty());
    }

    /// The list may have changed since the user saw it, so it goes by what was
    /// moved, not by where that was.
    #[test]
    fn what_is_moved_is_what_the_user_took() {
        let mut b = Bias::default();
        let order = |b: &Bias| (b.pinned.iter().map(|p| p.id.clone()).collect::<Vec<_>>().join(" "), b.nicks.iter().map(|n| n.nick.clone()).collect::<Vec<_>>().join(" "));
        for id in ["a", "b", "c"] {
            b.set_pinned(saved(id, id), true);
            nick(&mut b, id, saved(id, id));
        }
        b.move_pin("c", 0);
        b.move_nick("c", 0);
        assert_eq!(order(&b), ("c a b".into(), "c a b".into()));
        b.move_pin("c", 9);
        b.move_nick("a", 1);
        assert_eq!(order(&b), ("a b c".into(), "c a b".into()));
        let before = b.clone();
        b.move_pin("gone", 0);
        b.move_nick("gone", 0);
        assert_eq!(b, before);
    }

    #[test]
    fn nicknames() {
        let mut b = Bias::default();
        let launcher = saved(r"C:\Apps\Blender 3.1\blender-launcher.exe", "blender-launcher.exe");
        nick(&mut b, "B3.1", launcher.clone());
        let id = launcher.id.as_str();
        assert_eq!(b.score("b3.1", id, "blender-launcher.exe"), NICK_EXACT);
        assert_eq!(b.score("b3", id, "blender-launcher.exe"), NICK_PREFIX);
        assert_eq!(b.score("zq", id, "blender-launcher.exe"), 0.);
        // the row shows the nickname it was found by
        assert_eq!(b.nick_for("b3", id), Some(("B3.1".to_string(), vec![0..2]))); // kept as typed
        assert_eq!(b.nick_for("blender", id), None);
        let mut two = Bias::default();
        nick(&mut two, "b3.1", launcher.clone());
        nick(&mut two, "b3", launcher.clone());
        assert_eq!(two.nick_for("b3", id), Some(("b3".to_string(), vec![0..2]))); // the one it spells
        assert_eq!(b.wanted("b3")[0].id, id);
    }

    /// What the ranker adds for an item: the title's fuzzy score (0..100),
    /// plus the app priority and boost an app gets at most, plus the bias.
    fn total(b: &Bias, q: &str, id: &str, title: &str, app: bool) -> f32 {
        let t = super::super::fuzzy::fuzzy(q, title).map_or(0., |m| m.score);
        t + if app { 35. + 15. } else { 0. } + b.score(q, id, title)
    }

    #[test]
    fn order_of_the_tiers() {
        let mut b = Bias::default();
        nick(&mut b, "bl", saved("exact", "Blender"));
        nick(&mut b, "blx", saved("prefix", "Zed")); // starts with "bl"
        nick(&mut b, "my tool", saved("titled", "Blender 2.79"));
        nick(&mut b, "other", saved("titled2", "Blender Foundation"));
        b.set_pinned(saved("pin", "Blender Pin"), true);
        let t = |id: &str, title: &str| total(&b, "bl", id, title, false);
        let (exact, pin, prefix) = (t("exact", "Blender"), t("pin", "Blender Pin"), t("prefix", "Zed"));
        let (titled, titled2, plain) = (t("titled", "Blender 2.79"), t("titled2", "Blender Foundation"), total(&b, "bl", "plain", "Blender", true));
        assert!(exact > pin && pin > prefix, "{exact} {pin} {prefix}");
        assert!(prefix > titled && prefix > titled2);
        // nicknamed by title beats an unnamed app that matches better
        assert!(titled > plain && titled2 > plain, "{titled} {plain}");
        // title match tells the nicknamed apart
        assert!(titled.max(titled2) > titled.min(titled2));
        // a buried item with a nickname only rises when the nickname is typed
        nick(&mut b, "hidden", saved("buried", "Blender Old"));
        b.buried_items.push(saved("buried", "Blender Old"));
        assert!(total(&b, "bl", "buried", "Blender Old", false) < plain);
        assert!(total(&b, "hid", "buried", "Blender Old", false) > plain);
        // a nickname beats a buried folder
        nick(&mut b, "nm", saved(r"C:\app\node_modules\x", "x"));
        assert!(b.score("nm", r"C:\app\node_modules\x", "x") > NICK_EXACT - 100.);
        // those items come up at once, too
        let ids: Vec<_> = b.wanted("bl").into_iter().map(|s| s.id).collect();
        assert!(ids.contains(&"titled".to_string()) && ids.contains(&"exact".to_string()) && ids.contains(&"pin".to_string()));
        assert!(!ids.contains(&"buried".to_string()));
    }

    #[test]
    fn nickname_found_inside() {
        let mut b = Bias::default();
        nick(&mut b, "Debug Blender", saved("d", "blender.exe"));
        nick(&mut b, "Blender 2.79", saved("o", "b279.exe"));
        assert_eq!(b.score("debug bl", "d", "zzz"), NICK_PREFIX);
        assert_eq!(b.score("blender", "d", "zzz"), NICK_INSIDE);
        assert_eq!(b.nick_for("2.79", "o"), Some(("Blender 2.79".to_string(), vec![8..12])));
        assert_eq!(b.nick_for("debug bl", "d").unwrap().1, vec![0..8]);
        assert_eq!(b.nick_for("dbg bl", "d").unwrap().1, vec![0..1, 2..3, 4..5, 6..8]); // fuzzy
        assert!(NICK_INSIDE < NICK_PREFIX);
        assert_eq!(b.wanted("2.79")[0].id, "o");
        assert_eq!(b.nick_for("zzz", "o"), None);
    }

    #[test]
    fn highlight_ranges_with_non_ascii() {
        let mut b = Bias::default();
        // "İ" lowercases to two chars and "ß" stays one: byte offsets of the typed name must hold
        nick(&mut b, "İstanbul Çay", saved("a", "tea"));
        nick(&mut b, "Straße 2", saved("b", "street"));
        let (nick, r) = b.nick_for("ist", "a").unwrap();
        assert_eq!(&nick[r[0].clone()], "İst");
        let (nick, r) = b.nick_for("çay", "a").unwrap();
        assert_eq!(&nick[r[0].clone()], "Çay");
        let (nick, r) = b.nick_for("straß", "b").unwrap();
        assert_eq!(&nick[r[0].clone()], "Straß");
        let (nick, r) = b.nick_for("2", "b").unwrap();
        assert!(r.iter().all(|r| nick.is_char_boundary(r.start) && nick.is_char_boundary(r.end)));
        assert_eq!(&nick[r[0].clone()], "2");
    }

    #[test]
    fn icons() {
        let mut b = Bias::default();
        let it = saved("x", "x");
        nick(&mut b, "one", it.clone());
        nick(&mut b, "two", it);
        assert_eq!(b.icon_for("tw", "x"), None);
        b.set_nick_icon("two", Some(r"shell:AppsFolder\Star".into()));
        b.set_nick_icon("one", Some(r"C:\pics\a b.png".into()));
        // the matched nickname's icon, else the first with one
        assert_eq!(b.icon_for("tw", "x"), Some(r"shell:AppsFolder\Star"));
        assert_eq!(b.icon_for("on", "x"), Some(r"C:\pics\a b.png"));
        assert_eq!(b.icon_for("", "x"), Some(r"C:\pics\a b.png"));
        // the file keeps it, and reads old lines without the column
        let mut c = Bias::default();
        nick(&mut c, "one", saved("x", "x"));
        c.set_nick_icon("one", Some(r"shell:AppsFolder\Star".into()));
        assert_eq!(Bias::parse(&c.to_text()), c);
        let old = Bias::parse("nick\tone\tsrc\tx\tX\nnick\ttwo\tsrc\ty\tY\t\n");
        assert_eq!(old.nicks.len(), 2);
        assert!(old.nicks.iter().all(|n| n.icon.is_none()));
    }

    #[test]
    fn pin_and_bury_exclude_each_other() {
        let mut b = Bias::default();
        b.set_pinned(saved("x", "x"), true);
        b.set_buried(saved("x", "x"), true);
        assert!(b.pinned.is_empty() && b.is_buried("x"));
        b.set_pinned(saved("x", "x"), true);
        assert!(!b.is_buried("x") && b.pin_index("x") == Some(0));
    }

    #[test]
    fn an_item_is_matched_by_what_it_is_called_now() {
        let mut b = Bias::default();
        b.set_pinned(saved("x", "Notes"), true);
        nick(&mut b, "one", saved("x", "Notes"));
        b.set_nick_icon("one", Some("i".into()));
        nick(&mut b, "two", saved("y", "Y"));
        b.set_buried(saved("down", "Notes"), true);
        let now = b.titled(|s| (s.title == "Notes").then(|| saved(&s.id, "Ideas")));
        assert_eq!((&now.pinned[..], &now.buried_items[..]), (&[saved("x", "Ideas")][..], &[saved("down", "Ideas")][..]));
        assert_eq!(now.nicks[0], Nick { nick: "one".into(), item: saved("x", "Ideas"), icon: Some("i".into()) });
        assert_eq!(now.nicks[1], b.nicks[1]);
        assert_eq!((now.wanted("ideas").len(), now.wanted("notes").len(), b.wanted("ideas").len()), (1, 0, 0));
    }

    /// What the user saw is undone or done, whatever the file says by now.
    #[test]
    fn what_is_so_already_stays() {
        let mut b = Bias::default();
        for id in ["a", "b"] {
            b.set_pinned(saved(id, id), true);
            b.set_buried(saved(&format!("down-{id}"), id), true);
            b.set_favorite_folder(&format!(r"C:\{id}\"), true);
        }
        let before = b.clone();
        b.set_pinned(saved("a", "a"), true); // it keeps its place, too
        b.set_buried(saved("down-a", "a"), true);
        b.set_favorite_folder(r"c:\A", true);
        b.set_pinned(saved("x", "x"), false);
        b.set_buried(saved("x", "x"), false);
        b.set_favorite_folder(r"C:\x", false);
        b.set_favorite_folder(" ", true);
        assert_eq!(b, before);
        b.set_pinned(saved("a", "a"), false);
        b.set_buried(saved("down-a", "a"), false);
        b.set_favorite_folder(r"c:\A\", false);
        assert_eq!((b.pinned, b.buried_items, b.favorite_folders), (vec![saved("b", "b")], vec![saved("down-b", "b")], vec![r"C:\b".to_string()]));
    }

    #[test]
    fn nothing_typed_can_damage_the_file() {
        let mut b = Bias::default();
        b.set_pinned(saved("a\0b", "one\0two\tthree\r\nfour"), true);
        b.nicks.push(Nick { nick: "n\0".into(), item: saved("c", "\0"), icon: None }); // refused by now
        b.set_nick_icon("n\0", Some("i\0".into()));
        b.set_favorite_folder("f\0", true);
        b.add_buried_folder("g\0");
        let (again, bad) = Bias::parse_lines(&b.to_text());
        assert_eq!((bad, again.pinned, again.nicks.len()), (None, vec![saved("a b", "one two three  four")], 1));
    }

    #[test]
    fn round_trip() {
        let mut b = Bias::defaults();
        b.set_pinned(saved(r"shell:AppsFolder\Adobe.AE", "After Effects"), true);
        nick(&mut b, "b3.1", saved(r"C:\b\l.exe", "l.exe"));
        b.set_buried(saved(r"C:\junk.txt", "junk.txt"), true);
        b.set_favorite_folder(r"C:\Users\me\Projects", true);
        assert_eq!(Bias::parse(&b.to_text()), b);
        // an emptied list stays empty (no defaults coming back)
        let empty = Bias::default();
        assert_eq!(Bias::parse(&empty.to_text()), empty);
    }

    // ------------------------------------------------------- the file ----

    /// A list in a directory of its own, removed at the end.
    pub(crate) struct Fixture(PathBuf);

    impl Fixture {
        pub(crate) fn new(name: &str) -> Fixture {
            let dir = std::env::temp_dir().join(format!("drawer-bias-{name}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Fixture(dir)
        }

        fn path(&self) -> PathBuf {
            self.0.join("drawer-bias.tsv")
        }

        /// What [`try_update`] does, to this list.
        pub(crate) fn try_update<E: From<String>>(&self, f: impl FnOnce(&mut Bias) -> Result<(), E>) -> Result<(), E> {
            try_edit_at(&self.path(), f).map(drop)
        }

        pub(crate) fn load(&self) -> Bias {
            load_at(&self.path()).unwrap()
        }

        pub(crate) fn bytes(&self) -> Vec<u8> {
            fs::read(self.path()).unwrap()
        }

        /// With a pin, a nickname and a pushed-down item. Returns the bytes.
        fn filled(&self) -> Vec<u8> {
            edit_at(&self.path(), |b| {
                b.set_pinned(saved("ae", "After Effects"), true);
                nick(b, "b3.1", saved("bl", "Blender"));
                b.set_buried(saved("junk", "junk.txt"), true);
            })
            .unwrap();
            fs::read(self.path()).unwrap()
        }

        /// The file, and nothing left beside it but the lock.
        fn assert_kept(&self, before: &[u8]) {
            assert_eq!(fs::read(self.path()).unwrap(), before);
            assert!(!self.path().with_extension("tmp").is_file());
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Opens a file as another program would, letting others only do `share`
    /// (1 read, 2 write, 4 delete).
    fn hold(path: &Path, share: u32) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        fs::File::options().read(true).share_mode(share).open(path).unwrap()
    }

    /// An edit that can't be refused.
    fn edit_at(path: &Path, f: impl FnOnce(&mut Bias)) -> Result<Bias, String> {
        try_edit_at(path, |b| {
            f(b);
            Ok(())
        })
    }

    #[test]
    fn a_refused_edit_writes_nothing() {
        use crate::spotlight::names::{add_in, NameError};
        let dir = Fixture::new("refused");
        let before = dir.filled();
        let written = || fs::metadata(dir.path()).unwrap().modified().unwrap();
        let time = written();
        let e = try_edit_at(&dir.path(), |b| {
            b.pinned.clear();
            add_in(b, &saved("x", "X"), "B3.1")
        });
        assert_eq!(e, Err(NameError::Taken { by: saved("bl", "Blender") }));
        dir.assert_kept(&before);
        assert_eq!(written(), time);
    }

    #[test]
    fn a_missing_file_gets_the_defaults() {
        let dir = Fixture::new("missing");
        assert_eq!(load_at(&dir.path()), Ok(Bias::defaults()));
        edit_at(&dir.path(), |b| b.set_pinned(saved("x", "X"), true)).unwrap();
        let mut want = Bias::defaults();
        want.set_pinned(saved("x", "X"), true);
        assert_eq!(load_at(&dir.path()), Ok(want));
        assert!(!dir.path().with_extension("tmp").exists());
    }

    #[test]
    fn an_unreadable_file_is_not_overwritten() {
        let dir = Fixture::new("unreadable");
        let before = dir.filled();
        // Others may write and replace it, just not read it: only the failed
        // read can stop the edit.
        let held = hold(&dir.path(), 2 | 4);
        let mut asked = false;
        let e = edit_at(&dir.path(), |_| asked = true).unwrap_err();
        assert!(!asked && e.starts_with("Could not read"), "{e}");
        assert!(load_at(&dir.path()).is_err());
        drop(held);
        dir.assert_kept(&before);
        // it works again once it can be read
        let b = edit_at(&dir.path(), |b| b.set_pinned(saved("x", "X"), true)).unwrap();
        assert_eq!((b.pinned.len(), b.nicks.len(), b.buried_items.len()), (2, 1, 1));

        let other = Fixture::new("directory");
        fs::create_dir(other.path()).unwrap();
        assert!(edit_at(&other.path(), |_| ()).is_err());
        assert!(other.path().is_dir());
    }

    #[test]
    fn a_damaged_file_is_not_overwritten() {
        let dir = Fixture::new("damaged");
        let good = String::from_utf8(dir.filled()).unwrap();
        let line = good.lines().count() + 1;
        for bad in ["pin\tapps", "nick\tb3\tapps", "bury", "favorite-folder", "buried-folder\ta\tb", "pin\ta\tb\tc\td", "secret words", "pin\tapps\tid\0\0", "\0\0\0"] {
            let text = format!("{good}{bad}\n");
            fs::write(dir.path(), &text).unwrap();
            let e = edit_at(&dir.path(), |b| b.pinned.clear()).unwrap_err();
            assert!(e.contains(&format!("line {line} ")), "{bad:?}: {e}");
            assert!(!e.contains("secret")); // it goes to the log
            dir.assert_kept(text.as_bytes());
            // what can be read is still shown
            assert!(show_at(&dir.path(), None).0.nicks_of("bl").eq(["b3.1"]));
        }
        // cut in the heading, too
        for bad in [&b""[..], b"\r\n", b"\0\0\0\0", b"pin\ta\t\xff\tx\n", b"#", b"# drawer sea", b"\xef\xbb\xbf# drawer sea", HEADING[..HEADING.len() - 1].as_bytes()] {
            fs::write(dir.path(), bad).unwrap();
            let e = edit_at(&dir.path(), |_| ()).unwrap_err();
            dir.assert_kept(bad);
            // it says which file, and what to do
            assert!(["drawer-bias.tsv next to drawer.exe", "Repair", "delete"].iter().all(|s| e.contains(s)), "{bad:?}: {e}");
            // and there's something to say where the list is shown
            let (shown, read) = show_at(&dir.path(), None);
            assert_eq!(read, Err(e));
            assert!(shown.is_unset());
        }
    }

    #[test]
    fn a_whole_heading_is_not_a_cut_one() {
        for good in [HEADING.to_string(), format!("{HEADING}\r\n"), "# drawer, by hand\n".into(), format!("{HEADING}\n# drawer\n")] {
            assert_eq!(Bias::parse_lines(&good), (Bias::default(), None), "{good:?}");
        }
    }

    #[test]
    fn a_hand_edited_file_is_fine() {
        let (b, damaged) = Bias::parse_lines("\u{feff}# mine\r\n\r\npin\tapps\tx\r\nnick\tn\tapps\tx\r\nfavorite-folder\tC:\\a");
        assert_eq!(damaged, None);
        assert_eq!((b.pinned.len(), b.nicks.len(), b.favorite_folders), (1, 1, vec![r"C:\a".to_string()]));
    }

    #[test]
    fn a_failed_save_keeps_the_file() {
        let dir = Fixture::new("commit");
        let before = dir.filled();
        // The old file can't be replaced.
        let held = hold(&dir.path(), 1);
        let e = edit_at(&dir.path(), |b| b.pinned.clear()).unwrap_err();
        assert!(e.starts_with("Could not save"), "{e}");
        dir.assert_kept(&before);
        drop(held);
        // The new one can't be written.
        let tmp = dir.path().with_extension("tmp");
        fs::create_dir(&tmp).unwrap();
        assert!(edit_at(&dir.path(), |b| b.pinned.clear()).is_err());
        dir.assert_kept(&before);
        fs::remove_dir(&tmp).unwrap();
        // A leftover isn't in the way, and isn't published.
        fs::write(&tmp, "cut sho").unwrap();
        let b = edit_at(&dir.path(), |b| b.pinned.clear()).unwrap();
        assert_eq!(load_at(&dir.path()), Ok(b));
        assert!(!tmp.exists());
    }

    /// Threads here, and processes running only this test, which edit the
    /// list they're given.
    #[test]
    fn edits_at_once_all_stay() {
        const LIST: &str = "DRAWER_BIAS_TEST_LIST";
        const EACH: usize = 10;
        let edit = |path: &Path, who: &str| {
            for i in 0..EACH {
                let id = format!("{who}-{i}");
                edit_at(path, |b| match i % 3 {
                    0 => b.set_pinned(saved(&id, &id), true),
                    1 => nick(b, &id, saved(&id, &id)),
                    _ => b.set_buried(saved(&id, &id), true),
                })
                .unwrap();
            }
        };
        if let Some(path) = std::env::var_os(LIST) {
            return edit(Path::new(&path), &format!("process{}", std::process::id()));
        }
        let dir = Fixture::new("at-once");
        dir.filled();
        let path = dir.path();
        let children: Vec<_> = (0..3)
            .map(|_| {
                std::process::Command::new(std::env::current_exe().unwrap()).creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
                    .args(["--exact", "spotlight::bias::tests::edits_at_once_all_stay"])
                    .env(LIST, &path)
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let mut who: Vec<String> = children.iter().map(|c| format!("process{}", c.id())).collect();
        std::thread::scope(|s| {
            for t in 0..4 {
                let name = format!("thread{t}");
                who.push(name.clone());
                let (path, edit) = (&path, &edit);
                s.spawn(move || edit(path, &name));
            }
        });
        for mut c in children {
            assert!(c.wait().unwrap().success());
        }
        let b = load_at(&path).unwrap();
        for w in &who {
            for i in 0..EACH {
                let id = format!("{w}-{i}");
                assert!(b.pin_index(&id).is_some() || b.nicks_of(&id).next().is_some() || b.is_buried(&id), "{id} is gone");
            }
        }
        assert_eq!(b.pinned.len() + b.nicks.len() + b.buried_items.len(), 3 + who.len() * EACH);
        assert!(b.pin_index("ae").is_some() && b.is_buried("junk") && b.nicks_of("bl").eq(["b3.1"]));
    }

    #[test]
    fn a_failed_read_shows_the_last_list() {
        let dir = Fixture::new("shown");
        dir.filled();
        let (first, read) = show_at(&dir.path(), None);
        assert!(read.is_ok() && first.pin_index("ae").is_some());
        let held = hold(&dir.path(), 2 | 4);
        let (now, read) = show_at(&dir.path(), Some(first.clone()));
        assert!(read.is_err());
        assert_eq!(now, first);
        drop(held);
        fs::remove_file(dir.path()).unwrap();
        assert_eq!(*show_at(&dir.path(), Some(first)).0, Bias::defaults());
    }

    /// As `current` does, half a second after the last look.
    fn look(cache: &mut Option<Cache>, path: &Path) -> (Arc<Bias>, bool) {
        let c = refresh(cache, path, Duration::ZERO);
        (c.bias.clone(), c.problem.is_some())
    }

    #[test]
    fn the_last_good_list_stays_until_the_next() {
        let dir = Fixture::new("recovery");
        dir.filled();
        let mut cache = None;
        let (good, bad) = look(&mut cache, &dir.path());
        assert!(!bad && good.pin_index("ae").is_some());
        // It changes, and can't be read, however often it's tried.
        edit_at(&dir.path(), |b| b.set_pinned(saved("x", "X"), true)).unwrap();
        let held = hold(&dir.path(), 2 | 4);
        for _ in 0..3 {
            assert_eq!(look(&mut cache, &dir.path()), (good.clone(), true));
        }
        // Then it can, though it hasn't changed since the failed read.
        drop(held);
        assert_eq!(refresh(&mut cache, &dir.path(), RECHECK).bias, good); // not looked at yet
        let (now, bad) = look(&mut cache, &dir.path());
        assert!(!bad && now.pin_index("x") == Some(1));
        // An emptied file isn't an empty list.
        fs::write(dir.path(), "").unwrap();
        assert_eq!(look(&mut cache, &dir.path()), (now, true));
    }

    /// The bar's first read fails, so it shows the item as not pinned, not
    /// pushed down and in no favorite folder. All three are so in the file.
    #[test]
    fn an_edit_from_a_failed_read_undoes_nothing() {
        let dir = Fixture::new("intent");
        edit_at(&dir.path(), |b| {
            b.set_pinned(saved("x", "X"), true);
            b.set_pinned(saved("y", "Y"), true);
            b.set_buried(saved("z", "Z"), true);
            b.set_favorite_folder(r"C:\f", true);
        })
        .unwrap();
        let before = fs::read(dir.path()).unwrap();
        let held = hold(&dir.path(), 2 | 4);
        let (seen, _) = look(&mut None, &dir.path());
        drop(held);
        edit_at(&dir.path(), |b| b.set_pinned(saved("x", "X"), seen.pin_index("x").is_none())).unwrap();
        dir.assert_kept(&before);
        edit_at(&dir.path(), |b| b.set_buried(saved("z", "Z"), !seen.is_buried("z"))).unwrap();
        dir.assert_kept(&before);
        edit_at(&dir.path(), |b| b.set_favorite_folder(r"C:\f", !seen.is_favorite_folder(r"C:\f"))).unwrap();
        dir.assert_kept(&before);
    }

    #[test]
    fn nothing_is_saved_while_the_saved_items_move() {
        let dir = Fixture::new("moving");
        fs::write(dir.path(), "pin\ttexts\ttext:a\n").unwrap();
        fs::write(dir.path().with_file_name("drawer-migration.json"), r#"{"state":"moving"}"#).unwrap();
        let why = edit_at(&dir.path(), |b| b.set_favorite_folder(r"C:\f", true)).map(drop).unwrap_err();
        assert!(why.contains("hasn't finished moving"), "{why}");
        assert_eq!(fs::read_to_string(dir.path()).unwrap(), "pin\ttexts\ttext:a\n");
    }
}
