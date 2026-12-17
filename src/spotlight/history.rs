//! What the user picked, so picks rise next time (after Flow Launcher's
//! UserSelectedRecord). Counted per item, and per item for the query typed,
//! in `drawer-history.tsv` next to the exe.

use std::collections::HashMap;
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

fn read() -> Counts {
    let mut c = Counts::default();
    for line in std::fs::read_to_string(file()).unwrap_or_default().lines() {
        // n \t query (may be empty) \t id
        let mut parts = line.splitn(3, '\t');
        let (Some(n), Some(q), Some(id)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let Ok(n) = n.parse::<u32>() else { continue };
        if q.is_empty() {
            c.by_item.insert(id.to_string(), n);
        } else {
            c.by_query.insert(format!("{q}\t{id}"), n);
        }
    }
    c
}

/// Runs `f` on the counts, read again first if the file changed. `write`:
/// `f` saves them.
fn with<R>(write: bool, f: impl FnOnce(&mut Counts) -> R) -> R {
    static S: Mutex<Option<State>> = Mutex::new(None);
    let mut g = S.lock().unwrap_or_else(|p| p.into_inner());
    let stale = match g.as_mut() {
        None => true,
        Some(s) if s.checked.elapsed() >= RECHECK => {
            s.checked = Instant::now();
            modified() != s.stamp
        }
        Some(_) => false,
    };
    if stale {
        *g = Some(State { stamp: modified(), c: read(), checked: Instant::now() });
    }
    let s = g.as_mut().unwrap();
    let r = f(&mut s.c);
    if write {
        s.stamp = modified(); // our own save isn't a change to read back
    }
    r
}

fn key(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// (times picked for this query, times picked at all).
pub fn picks(query: &str, id: &str) -> (u32, u32) {
    let q = format!("{}\t{id}", key(query));
    with(false, |c| (*c.by_query.get(&q).unwrap_or(&0), *c.by_item.get(id).unwrap_or(&0)))
}

/// Records a pick and saves.
pub fn record(query: &str, id: &str) {
    if id.contains(['\t', '\n']) {
        return;
    }
    with(true, |c| {
        *c.by_item.entry(id.to_string()).or_default() += 1;
        let q = key(query);
        if !q.is_empty() && !q.contains('\t') {
            *c.by_query.entry(format!("{q}\t{id}")).or_default() += 1;
        }
        save(c);
    })
}

/// Forgets every pick of one item, so it ranks as if never picked.
pub fn reset(id: &str) {
    let tail = format!("\t{id}");
    with(true, |c| {
        c.by_item.remove(id);
        c.by_query.retain(|k, _| !k.ends_with(&tail));
        save(c);
    })
}

/// Forgets every pick.
pub fn reset_all() {
    with(true, |c| {
        c.by_item.clear();
        c.by_query.clear();
        save(c);
    })
}

/// Times this item was picked at all.
pub fn total(id: &str) -> u32 {
    with(false, |c| *c.by_item.get(id).unwrap_or(&0))
}

fn save(c: &mut Counts) {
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
    if let Err(e) = std::fs::write(file(), out) {
        crate::log!("spotlight: saving history failed: {e}");
    }
}
