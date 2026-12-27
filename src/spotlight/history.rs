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

fn parse(text: &str) -> Counts {
    let mut c = Counts::default();
    for line in text.lines() {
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

static CACHE: Mutex<Option<State>> = Mutex::new(None);

/// Only reads use the short-lived cache.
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
        let c = parse(&std::fs::read_to_string(file()).unwrap_or_default());
        *g = Some(State { stamp, c, checked: Instant::now() });
    }
    f(&g.as_ref().unwrap().c)
}

/// Settings and the shell share one exclusive writer at a time. Lock a
/// stable neighbor because the history file itself is replaced on commit.
pub(super) fn edit_file(path: &std::path::Path, edit: impl FnOnce(&str) -> String) -> std::io::Result<()> {
    let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path.with_extension("lock"))?;
    lock.lock()?;
    let old = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let tmp = path.with_extension("tmp");
    let result = std::fs::write(&tmp, edit(&old)).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn update(edit: impl FnOnce(&mut Counts)) -> Result<(), String> {
    edit_file(&file(), |text| {
        let mut c = parse(text);
        edit(&mut c);
        serialize(&mut c)
    }).map_err(|e| format!("Could not save search ranks: {e}"))?;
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

/// Everything picked, most picked first.
pub fn all() -> Vec<Picked> {
    with(ranked)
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
    if let Err(e) = update(|c| {
        let n = c.by_item.entry(id.to_string()).or_default();
        *n = n.saturating_add(1);
        let q = key(query);
        if !q.is_empty() {
            let n = c.by_query.entry(format!("{q}\t{id}")).or_default();
            *n = n.saturating_add(1);
        }
    }) {
        crate::log!("{e}");
    }
}

/// Forgets every pick of one item, so it ranks as if never picked.
pub fn reset(id: &str) -> Result<(), String> {
    let tail = format!("\t{id}");
    update(|c| {
        c.by_item.remove(id);
        c.by_query.retain(|k, _| !k.ends_with(&tail));
    })
}

pub fn reset_all() -> Result<(), String> {
    update(|c| *c = Counts::default())
}

/// Times this item was picked at all.
pub fn total(id: &str) -> u32 {
    with(|c| *c.by_item.get(id).unwrap_or(&0))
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
        let c = parse("2\t\ta\n5\t\tb\n1\tbee\tb\n4\tb\tb\n2\t\tC:\\x y\n9\tgone\tz\n");
        let p = |id: &str, times, queries: &[&str]| Picked { id: id.into(), times, queries: queries.iter().map(|q| q.to_string()).collect() };
        assert_eq!(ranked(&c), [p("b", 5, &["b", "bee"]), p("C:\\x y", 2, &[]), p("a", 2, &[])]);
    }
}
