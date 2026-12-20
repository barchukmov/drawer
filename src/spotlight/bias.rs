//! The user's say in the order: pinned items, nicknames, favorite folders,
//! and folders or items pushed to the back.
//!
//! - **Pinned** items come first, in the user's order, for as long as the
//!   query still matches them: pin After Effects and `a`, `af`, `after e`
//!   all bring it up top.
//! - A **nickname** (`b3.1` for the launcher in `Blender 3.1`) puts its
//!   item first when typed in full, and high while being typed.
//! - Results inside a **favorite folder** rise; results inside a **buried
//!   folder** (node_modules, temp...) or **buried items** sink.
//!
//! Kept in `drawer-bias.tsv` next to the exe, shared by the bar and the
//! settings window (separate processes). Each process caches it and reads it
//! again when the file changes. Without a file, a few noisy folders are
//! buried by default.

use std::path::PathBuf;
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

/// Folders buried until the user changes the list. Plain names match a
/// folder of that name anywhere; paths (and %VARS%) match that folder.
pub const DEFAULT_BURIED: &[&str] = &["node_modules", ".git", "target", "$recycle.bin", "%TEMP%", "AppData", r"Windows\WinSxS", r".cargo\registry"];

/// An item, as the bias list remembers it: enough to find it again and to
/// name it in settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    /// The source that made it (and can bring it back by id).
    pub source: String,
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Nick {
    /// As typed, lowercased.
    pub nick: String,
    pub item: Saved,
    /// Its picture: `lucide:<name>` or the full path of an image file.
    /// None = the item's own icon.
    pub icon: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Bias {
    /// Hard favorites, best first.
    pub pinned: Vec<Saved>,
    pub nicks: Vec<Nick>,
    pub buried_items: Vec<Saved>,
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
    /// else the shortest it starts. With how many bytes the query covers.
    pub fn nick_for(&self, query: &str, item_id: &str) -> Option<(String, usize)> {
        let q = norm(query);
        if q.is_empty() {
            return None;
        }
        self.nicks_of(item_id).filter(|n| n.to_lowercase().starts_with(&q)).min_by_key(|n| n.len()).map(|n| (n.to_string(), q.len()))
    }

    /// Everything the bias adds to an item's score for this query.
    pub fn score(&self, query: &str, item_id: &str, title: &str) -> f32 {
        let q = norm(query);
        let mut s = self.folder_boost(item_id);
        if self.is_buried(item_id) {
            s += BURIED_ITEM;
        }
        if q.is_empty() {
            return s;
        }
        let mut nick = 0f32;
        for n in self.nicks_of(item_id) {
            let n = n.to_lowercase();
            if n == q {
                nick = nick.max(NICK_EXACT);
            } else if n.starts_with(&q) {
                nick = nick.max(NICK_PREFIX);
            }
        }
        s += nick;
        if let Some(i) = self.pin_index(item_id) {
            if nick > 0. || super::fuzzy::fuzzy(&q, title).is_some() {
                s += PINNED - i as f32 * 10.;
            }
        }
        s
    }

    /// The saved items this query should bring up at once, before any
    /// source answers: pins it matches and nicknames it starts.
    pub fn wanted(&self, query: &str) -> Vec<Saved> {
        let q = norm(query);
        if q.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<Saved> = Vec::new();
        for n in &self.nicks {
            if n.nick.to_lowercase().starts_with(&q) && !out.iter().any(|s| s.id == n.item.id) {
                out.push(n.item.clone());
            }
        }
        for p in &self.pinned {
            if super::fuzzy::fuzzy(&q, &p.title).is_some() && !out.iter().any(|s| s.id == p.id) {
                out.push(p.clone());
            }
        }
        out
    }

    // -------------------------------------------------------- changes ----

    pub fn toggle_pin(&mut self, item: Saved) {
        match self.pin_index(&item.id) {
            Some(i) => {
                self.pinned.remove(i);
            }
            None => {
                self.buried_items.retain(|s| s.id != item.id);
                self.pinned.push(item);
            }
        }
    }

    /// Moves a pin from one place to another.
    pub fn move_pin(&mut self, from: usize, to: usize) {
        if from < self.pinned.len() {
            let p = self.pinned.remove(from);
            self.pinned.insert(to.min(self.pinned.len()), p);
        }
    }

    pub fn toggle_buried(&mut self, item: Saved) {
        if self.is_buried(&item.id) {
            self.buried_items.retain(|s| s.id != item.id);
        } else {
            self.pinned.retain(|s| s.id != item.id);
            self.buried_items.push(item);
        }
    }

    /// Sets a nickname, kept as typed (matched ignoring case); a nickname
    /// names one item, so it moves if taken.
    pub fn set_nick(&mut self, nick: &str, item: Saved) -> Result<(), String> {
        let nick = tidy(nick);
        if nick.is_empty() {
            return Err("A nickname can't be empty.".into());
        }
        if nick.contains(['\t', '\n']) {
            return Err("A nickname can't have tabs or line breaks.".into());
        }
        let key = nick.to_lowercase();
        let icon = self.nicks.iter().find(|n| n.nick.to_lowercase() == key && n.item.id == item.id).and_then(|n| n.icon.clone());
        self.nicks.retain(|n| n.nick.to_lowercase() != key);
        self.nicks.push(Nick { nick, item, icon });
        Ok(())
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

    pub fn remove_nick(&mut self, nick: &str) {
        let nick = norm(nick);
        self.nicks.retain(|n| n.nick.to_lowercase() != nick);
    }

    pub fn toggle_favorite_folder(&mut self, folder: &str) {
        let f = folder.trim().trim_end_matches('\\').to_string();
        if f.is_empty() {
            return;
        }
        if let Some(i) = self.favorite_folders.iter().position(|x| x.eq_ignore_ascii_case(&f)) {
            self.favorite_folders.remove(i);
        } else {
            self.favorite_folders.push(f);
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

    // ----------------------------------------------------------- file ----

    fn parse(text: &str) -> Bias {
        let mut b = Bias::default();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let saved = |at: usize| -> Option<Saved> {
                Some(Saved { source: f.get(at)?.to_string(), id: f.get(at + 1)?.to_string(), title: f.get(at + 2).unwrap_or(&"").to_string() })
            };
            match f[0] {
                "pin" => b.pinned.extend(saved(1)),
                "bury" => b.buried_items.extend(saved(1)),
                "nick" => {
                    if let (Some(n), Some(item)) = (f.get(1), saved(2)) {
                        let icon = f.get(5).filter(|s| !s.is_empty()).map(|s| s.to_string());
                        b.nicks.push(Nick { nick: n.to_string(), item, icon });
                    }
                }
                "favorite-folder" => b.favorite_folders.extend(f.get(1).map(|s| s.to_string())),
                "buried-folder" => b.buried_folders.extend(f.get(1).map(|s| s.to_string())),
                _ => {}
            }
        }
        b
    }

    fn to_text(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        let saved = |s: &Saved| format!("{}\t{}\t{}", clean(&s.source), clean(&s.id), clean(&s.title));
        let mut out = String::from("# drawer search bias: pin / nick / bury / favorite-folder / buried-folder, tab-separated\n");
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

fn read() -> Bias {
    match std::fs::read_to_string(file()) {
        Ok(t) => Bias::parse(&t),
        Err(_) => Bias::defaults(),
    }
}

fn modified() -> Option<SystemTime> {
    std::fs::metadata(file()).and_then(|m| m.modified()).ok()
}

struct Cache {
    bias: Arc<Bias>,
    stamp: Option<SystemTime>,
    checked: Instant,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
/// How often `current` looks at the file's time.
const RECHECK: Duration = Duration::from_millis(500);

/// The bias, from memory; re-read when the file changed (checked at most
/// every half second).
pub fn current() -> Arc<Bias> {
    let mut g = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(c) = g.as_mut() {
        if c.checked.elapsed() < RECHECK {
            return c.bias.clone();
        }
        let stamp = modified();
        c.checked = Instant::now();
        if stamp == c.stamp {
            return c.bias.clone();
        }
    }
    let stamp = modified();
    let bias = Arc::new(read());
    *g = Some(Cache { bias: bias.clone(), stamp, checked: Instant::now() });
    bias
}

/// Changes the bias on a fresh read of the file and saves it.
pub fn update(f: impl FnOnce(&mut Bias)) -> Result<(), String> {
    let mut g = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let mut b = read();
    f(&mut b);
    std::fs::write(file(), b.to_text()).map_err(|e| format!("Saving the search bias failed: {e}"))?;
    *g = Some(Cache { bias: Arc::new(b), stamp: modified(), checked: Instant::now() });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(id: &str, title: &str) -> Saved {
        Saved { source: "t".into(), id: id.into(), title: title.into() }
    }

    #[test]
    fn folders() {
        let mut b = Bias::defaults();
        assert_eq!(b.folder_boost(r"C:\code\app\node_modules\x\index.js"), BURIED_FOLDER);
        assert_eq!(b.folder_boost(r"C:\code\app\src\main.rs"), 0.);
        assert_eq!(b.folder_boost(r"C:\code\TARGET\debug\a.exe"), BURIED_FOLDER);
        assert_eq!(b.folder_boost(r"C:\Windows\WinSxS\foo.dll"), BURIED_FOLDER);
        assert_eq!(b.folder_boost("shell:AppsFolder\\x"), 0.);
        b.toggle_favorite_folder(r"C:\code\app\");
        assert_eq!(b.folder_boost(r"C:\code\app\src\main.rs"), FAVORITE_FOLDER);
        assert_eq!(b.folder_boost(r"C:\code\app"), FAVORITE_FOLDER); // the folder itself
        assert_eq!(b.folder_boost(r"C:\code\apple\x"), 0.); // not a prefix of a name
        // the deeper rule wins
        assert_eq!(b.folder_boost(r"C:\code\app\node_modules\x"), BURIED_FOLDER);
        b.toggle_favorite_folder(r"C:\Users\me\AppData\Roaming\Blender");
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
        b.toggle_pin(saved("ae", "Adobe After Effects 2025"));
        b.toggle_pin(saved("ai", "Adobe Illustrator"));
        assert!(b.score("a", "ae", "Adobe After Effects 2025") > PINNED - 1.);
        assert!(b.score("after e", "ae", "Adobe After Effects 2025") > PINNED - 1.);
        assert!(b.score("a", "ae", "Adobe After Effects 2025") > b.score("a", "ai", "Adobe Illustrator"));
        assert!(b.score("blender", "ae", "Adobe After Effects 2025") < 1.);
        b.move_pin(1, 0);
        assert!(b.score("a", "ai", "Adobe Illustrator") > b.score("a", "ae", "Adobe After Effects 2025"));
        assert_eq!(b.wanted("ad").len(), 2);
        assert!(b.wanted("zz").is_empty());
    }

    #[test]
    fn nicknames() {
        let mut b = Bias::default();
        let launcher = saved(r"C:\Apps\Blender 3.1\blender-launcher.exe", "blender-launcher.exe");
        b.set_nick("B3.1", launcher.clone()).unwrap();
        let id = launcher.id.as_str();
        assert_eq!(b.score("b3.1", id, "blender-launcher.exe"), NICK_EXACT);
        assert_eq!(b.score("b3", id, "blender-launcher.exe"), NICK_PREFIX);
        assert_eq!(b.score("x", id, "blender-launcher.exe"), 0.);
        // the row shows the nickname it was found by
        assert_eq!(b.nick_for("b3", id), Some(("B3.1".to_string(), 2))); // kept as typed
        assert_eq!(b.nick_for("blender", id), None);
        let mut two = Bias::default();
        two.set_nick("b3.1", launcher.clone()).unwrap();
        two.set_nick("b3", launcher.clone()).unwrap();
        assert_eq!(two.nick_for("b3", id), Some(("b3".to_string(), 2))); // the one it spells
        assert_eq!(b.wanted("b3")[0].id, id);
        // one name, one item
        b.set_nick("b3.1", saved("other", "other")).unwrap();
        assert_eq!(b.nicks.len(), 1);
        assert!(b.set_nick("  ", launcher).is_err());
    }

    #[test]
    fn pin_and_bury_exclude_each_other() {
        let mut b = Bias::default();
        b.toggle_pin(saved("x", "x"));
        b.toggle_buried(saved("x", "x"));
        assert!(b.pinned.is_empty() && b.is_buried("x"));
        b.toggle_pin(saved("x", "x"));
        assert!(!b.is_buried("x") && b.pin_index("x") == Some(0));
    }

    #[test]
    fn round_trip() {
        let mut b = Bias::defaults();
        b.toggle_pin(saved(r"shell:AppsFolder\Adobe.AE", "After Effects"));
        b.set_nick("b3.1", saved(r"C:\b\l.exe", "l.exe")).unwrap();
        b.toggle_buried(saved(r"C:\junk.txt", "junk.txt"));
        b.toggle_favorite_folder(r"C:\Users\me\Projects");
        assert_eq!(Bias::parse(&b.to_text()), b);
        // an emptied list stays empty (no defaults coming back)
        let empty = Bias::default();
        assert_eq!(Bias::parse(&empty.to_text()), empty);
    }
}
