//! What the user picked, so picks rise next time (after Flow Launcher's
//! UserSelectedRecord). Counted per item, and per item for the query typed,
//! in `drawer-history.tsv` next to the exe.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const MAX_ENTRIES: usize = 5000;

#[derive(Default)]
struct Counts {
    by_item: HashMap<String, u32>,
    by_query: HashMap<String, u32>, // "query\tid"
}

fn file() -> std::path::PathBuf {
    std::env::current_exe().map(|p| p.with_file_name("drawer-history.tsv")).unwrap_or_else(|_| "drawer-history.tsv".into())
}

fn counts() -> &'static Mutex<Counts> {
    static C: OnceLock<Mutex<Counts>> = OnceLock::new();
    C.get_or_init(|| {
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
        Mutex::new(c)
    })
}

fn key(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// (times picked for this query, times picked at all).
pub fn picks(query: &str, id: &str) -> (u32, u32) {
    let c = counts().lock().unwrap();
    let q = *c.by_query.get(&format!("{}\t{id}", key(query))).unwrap_or(&0);
    (q, *c.by_item.get(id).unwrap_or(&0))
}

/// Records a pick and saves.
pub fn record(query: &str, id: &str) {
    if id.contains(['\t', '\n']) {
        return;
    }
    let mut guard = counts().lock().unwrap();
    let c = &mut *guard;
    *c.by_item.entry(id.to_string()).or_default() += 1;
    let q = key(query);
    if !q.is_empty() && !q.contains('\t') {
        *c.by_query.entry(format!("{q}\t{id}")).or_default() += 1;
    }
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
