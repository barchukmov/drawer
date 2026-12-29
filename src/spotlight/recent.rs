//! The searches something was opened from, newest first, for Up in the bar
//! (as a shell's history). In `drawer-searches.txt` next to the exe.

use crate::base::storage;
use std::path::Path;

fn file() -> std::path::PathBuf {
    std::env::current_exe().map(|p| p.with_file_name("drawer-searches.txt")).unwrap_or_else(|_| "drawer-searches.txt".into())
}

/// To show: none if they can't be read.
pub fn list() -> Vec<String> {
    parse(&storage::read(&file()).ok().flatten().unwrap_or_default())
}

fn parse(text: &str) -> Vec<String> {
    text.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()
}

pub fn clear() -> Result<(), String> {
    storage::edit(&file(), |_| Ok(String::new())).map_err(|e| format!("Could not clear recent searches: {e}"))
}

/// To the front, once.
pub fn remember(query: &str) {
    let query = query.trim();
    if query.is_empty() || query.contains(['\n', '\r']) {
        return;
    }
    if add_to(&file(), query).is_err() {
        crate::log!("could not save recent search");
    }
}

fn add_to(path: &Path, query: &str) -> Result<(), String> {
    storage::edit(path, |old| Ok(added(parse(old.unwrap_or_default()), query, crate::settings::get().recent_limit()).join("\n") + "\n")).map_err(|e| e.about("the recent searches"))
}

fn added(mut list: Vec<String>, query: &str, keep: usize) -> Vec<String> {
    list.retain(|q| q != query);
    list.insert(0, query.into());
    list.truncate(keep);
    list
}

#[cfg(test)]
mod tests {
    #[test]
    fn newest_first_once() {
        let list = super::added(vec!["a".into(), "b".into()], "b", 100);
        assert_eq!(list, ["b", "a"]);
        let long = (0..150).fold(Vec::new(), |l, i| super::added(l, &i.to_string(), 100));
        assert_eq!((long.len(), long[0].as_str()), (100, "149"));
    }

    #[test]
    fn one_more_never_costs_the_others() {
        let dir = std::env::temp_dir().join(format!("drawer-searches-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("drawer-searches.txt");
        super::add_to(&path, "a").unwrap();
        super::add_to(&path, "b c").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"b c\na\n");
        std::fs::write(&path, b"b c\na\n\xff").unwrap();
        assert!(super::add_to(&path, "d").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"b c\na\n\xff");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
