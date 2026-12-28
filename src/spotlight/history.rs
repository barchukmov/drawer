//! What the user picked, so picks rise next time (after Flow Launcher's
//! UserSelectedRecord). Counted per item, and per item for the query typed,
//! in `drawer-history.tsv` next to the exe.

use crate::base::storage;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

const MAX_ENTRIES: usize = 5000;
/// How often to look whether another process (settings) changed the file.
const RECHECK: Duration = Duration::from_millis(500);

#[derive(Default)]
struct Counts {
    by_item: HashMap<String, u32>,
    by_query: HashMap<String, u32>, // "query\tid"
}

struct State {
    c: Counts,
    stamp: Option<SystemTime>,
    checked: Instant,
}

fn file() -> std::path::PathBuf {
    std::env::current_exe().map(|p| p.with_file_name("drawer-history.tsv")).unwrap_or_else(|_| "drawer-history.tsv".into())
}

fn modified() -> Option<SystemTime> {
    std::fs::metadata(file()).and_then(|m| m.modified()).ok()
}

/// The counts, and the number of the first line that isn't one: the file is
/// damaged, and saving would drop that line.
fn parse(text: &str) -> (Counts, Option<usize>) {
    let mut c = Counts::default();
    let mut damaged = None;
    for (i, line) in text.lines().enumerate() {
        // n \t query (may be empty) \t id
        let mut parts = line.splitn(3, '\t');
        let (Some(Ok(n)), Some(q), Some(id)) = (parts.next().map(str::parse::<u32>), parts.next(), parts.next()) else {
            if !line.is_empty() {
                damaged.get_or_insert(i + 1);
            }
            continue;
        };
        if id.is_empty() || id.contains('\0') || q.contains('\0') {
            damaged.get_or_insert(i + 1); // a write that lost power can leave zeros
            continue;
        }
        if q.is_empty() {
            c.by_item.insert(id.to_string(), n);
        } else {
            c.by_query.insert(format!("{q}\t{id}"), n);
        }
    }
    (c, damaged)
}

static CACHE: Mutex<Option<State>> = Mutex::new(None);

/// For showing and ranking, which make do with what can be read. Edits don't
/// use the short-lived cache.
fn with<R>(f: impl FnOnce(&Counts) -> R) -> R {
    let mut g = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let stale = match g.as_mut() {
        None => true,
        Some(s) if s.checked.elapsed() >= RECHECK => {
            s.checked = Instant::now();
            modified() != s.stamp
        }
        Some(_) => false,
    };
    if stale {
        let stamp = modified();
        let (c, _) = parse(&storage::read(&file()).ok().flatten().unwrap_or_default());
        *g = Some(State { stamp, c, checked: Instant::now() });
    }
    f(&g.as_ref().unwrap().c)
}

fn update(path: &Path, edit: impl FnOnce(&mut Counts)) -> Result<(), String> {
    storage::edit(path, |old| {
        let (mut c, damaged) = parse(old.unwrap_or_default());
        if let Some(line) = damaged {
            return Err(format!("Line {line} of drawer-history.tsv is damaged, so the search ranks stay as they are. Reset all ranks to start over."));
        }
        edit(&mut c);
        Ok(serialize(&mut c))
    })
    .map_err(|e| e.about("the search ranks"))?;
    *CACHE.lock().unwrap_or_else(|p| p.into_inner()) = None;
    Ok(())
}

fn key(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// (times picked for this query, times picked at all).
pub fn picks(query: &str, id: &str) -> (u32, u32) {
    let q = format!("{}\t{id}", key(query));
    with(|c| (*c.by_query.get(&q).unwrap_or(&0), *c.by_item.get(id).unwrap_or(&0)))
}

/// One item the user picked: how often, and what was typed for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Picked {
    pub id: String,
    pub times: u32,
    /// Most used first.
    pub queries: Vec<String>,
}

/// Read fresh for Settings. Reset must be available even when no row survived.
pub fn all() -> (Vec<Picked>, bool) {
    all_at(&file())
}

fn all_at(path: &Path) -> (Vec<Picked>, bool) {
    match storage::read(path) {
        Ok(Some(text)) => {
            let (counts, damaged) = parse(&text);
            (ranked(&counts), damaged.is_some())
        }
        Ok(None) => (Vec::new(), false),
        Err(_) => (Vec::new(), true),
    }
}

fn ranked(c: &Counts) -> Vec<Picked> {
    let mut queries: HashMap<&str, Vec<(u32, &str)>> = HashMap::new();
    for (k, n) in &c.by_query {
        if let Some((q, id)) = k.split_once('\t') {
            queries.entry(id).or_default().push((*n, q));
        }
    }
    let mut out: Vec<Picked> = c
        .by_item
        .iter()
        .map(|(id, n)| {
            let mut typed = queries.remove(id.as_str()).unwrap_or_default();
            typed.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
            Picked { id: id.clone(), times: *n, queries: typed.into_iter().map(|(_, q)| q.to_string()).collect() }
        })
        .collect();
    out.sort_by(|a, b| b.times.cmp(&a.times).then_with(|| a.id.cmp(&b.id)));
    out
}

/// Records a pick and saves.
pub fn record(query: &str, id: &str) {
    if id.contains(['\t', '\n']) {
        return;
    }
    if update(&file(), |c| {
        let n = c.by_item.entry(id.to_string()).or_default();
        *n = n.saturating_add(1);
        let q = key(query);
        if !q.is_empty() {
            let n = c.by_query.entry(format!("{q}\t{id}")).or_default();
            *n = n.saturating_add(1);
        }
    }).is_err() {
        crate::log!("could not save search history");
    }
}

/// Forgets every pick of one item, so it ranks as if never picked.
pub fn reset(id: &str) -> Result<(), String> {
    let tail = format!("\t{id}");
    update(&file(), |c| {
        c.by_item.remove(id);
        c.by_query.retain(|k, _| !k.ends_with(&tail));
    })
}

/// Whatever the file says, so also when it's damaged.
pub fn reset_all() -> Result<Option<PathBuf>, String> {
    reset_at(&file())
}

fn reset_at(path: &Path) -> Result<Option<PathBuf>, String> {
    let backup = storage::reset(path, |text| parse(text).1.is_some()).map_err(|e| e.about("the search ranks"))?;
    *CACHE.lock().unwrap_or_else(|p| p.into_inner()) = None;
    Ok(backup)
}

/// Whether this item was ever picked, as of the last ranking: it's asked for
/// each time something is drawn, so it never reads the file.
pub fn picked(id: &str) -> bool {
    let cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    cache.as_ref().is_some_and(|s| s.c.by_item.get(id).is_some_and(|n| *n > 0))
}

fn serialize(c: &mut Counts) -> String {
    // Keep the file small: drop the least picked once it grows.
    for map in [&mut c.by_item, &mut c.by_query] {
        if map.len() > MAX_ENTRIES {
            let mut v: Vec<_> = map.iter().map(|(k, n)| (k.clone(), *n)).collect();
            v.sort_by(|a, b| b.1.cmp(&a.1));
            v.truncate(MAX_ENTRIES * 4 / 5);
            *map = v.into_iter().collect();
        }
    }
    let mut out = String::new();
    for (id, n) in &c.by_item {
        out += &format!("{n}\t\t{id}\n");
    }
    for (qid, n) in &c.by_query {
        out += &format!("{n}\t{qid}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_picked_first() {
        let (c, _) = parse("2\t\ta\n5\t\tb\n1\tbee\tb\n4\tb\tb\n2\t\tC:\\x y\n9\tgone\tz\n");
        let p = |id: &str, times, queries: &[&str]| Picked { id: id.into(), times, queries: queries.iter().map(|q| q.to_string()).collect() };
        assert_eq!(ranked(&c), [p("b", 5, &["b", "bee"]), p("C:\\x y", 2, &[]), p("a", 2, &[])]);
    }

    #[test]
    fn a_pick_never_costs_the_others() {
        let dir = std::env::temp_dir().join(format!("drawer-ranks-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("drawer-history.tsv");
        let pick = |id: &str| update(&path, |c| *c.by_item.entry(id.into()).or_default() += 1);
        pick("a").unwrap();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| pick("a").unwrap());
            }
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"5\t\ta\n");
        // Not text, cut short, zeros after a power cut, or another line than ours.
        for bad in [&b"5\t\ta\n\xff"[..], b"5\t\ta\n2\tb", b"5\t\ta\0\0", &[0; 20], b"5\t\ta\nx\t\tb\n"] {
            std::fs::write(&path, bad).unwrap();
            assert!(pick("b").is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bad);
        }
        assert!(pick("b").unwrap_err().starts_with("Line 2 of"));
        let backup = reset_at(&path).unwrap().unwrap();
        assert_eq!(std::fs::read(backup).unwrap(), b"5\t\ta\nx\t\tb\n");
        pick("b").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"1\t\tb\n");
        // Something else in its place.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(pick("b").is_err() && path.is_dir());
        assert!(reset_at(&path).is_err() && path.is_dir());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reset_recovers_even_when_no_rank_can_be_displayed() {
        use std::fs;
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("drawer-rank-reset-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("drawer-history.tsv");
        assert_eq!(all_at(&path), (vec![], false));
        for (i, bytes) in [b"bad\n".as_slice(), b"\xff\xfe", b"2\t\ta\nbad\n"].into_iter().enumerate() {
            let sub = dir.join(i.to_string());
            fs::create_dir(&sub).unwrap();
            let path = sub.join("drawer-history.tsv");
            fs::write(&path, bytes).unwrap();
            let (rows, damaged) = all_at(&path);
            assert!(damaged);
            assert_eq!(rows.len(), usize::from(i == 2));
            let backup = reset_at(&path).unwrap().unwrap();
            assert!(backup.file_name().unwrap().to_str().unwrap().starts_with("drawer-history.tsv.damaged-"));
            assert_eq!(all_at(&path), (vec![], false));
            update(&path, |c| { c.by_item.insert("new".into(), 1); }).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"1\t\tnew\n");
            assert_eq!(reset_at(&path).unwrap(), None);
            assert_eq!(fs::read(&path).unwrap(), b"");
            assert_eq!(fs::read(&backup).unwrap(), bytes);
        }
        fs::write(&path, b"unreadable").unwrap();
        let held = fs::File::options().read(true).share_mode(0).open(&path).unwrap();
        assert_eq!(all_at(&path), (vec![], true));
        assert!(reset_at(&path).is_err());
        drop(held);
        assert_eq!(fs::read(&path).unwrap(), b"unreadable");
        // A handle can forbid reading while still permitting rename.
        let held = fs::File::options().read(true).share_mode(4).open(&path).unwrap();
        let backup = reset_at(&path).unwrap().unwrap();
        drop(held);
        assert_eq!(fs::read(backup).unwrap(), b"unreadable");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_pick_is_counted_while_the_saved_items_move() {
        let dir = std::env::temp_dir().join(format!("drawer-ranks-moving-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("drawer-history.tsv");
        std::fs::write(&path, "5\t\ttext:a\n").unwrap();
        std::fs::write(dir.join("drawer-migration.json"), r#"{"state":"moving"}"#).unwrap();
        let why = update(&path, |c| c.by_item.clear()).unwrap_err();
        assert!(why.contains("hasn't finished moving"), "{why}");
        assert_eq!(std::fs::read(&path).unwrap(), b"5\t\ttext:a\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
