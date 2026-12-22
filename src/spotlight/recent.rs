//! The searches something was opened from, newest first, for Up in the bar
//! (as a shell's history). In `drawer-searches.txt` next to the exe.

const MAX: usize = 100;

fn file() -> std::path::PathBuf {
    std::env::current_exe().map(|p| p.with_file_name("drawer-searches.txt")).unwrap_or_else(|_| "drawer-searches.txt".into())
}

pub fn list() -> Vec<String> {
    parse(&std::fs::read_to_string(file()).unwrap_or_default())
}

fn parse(text: &str) -> Vec<String> {
    text.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()
}

pub fn clear() -> Result<(), String> {
    super::history::edit_file(&file(), |_| String::new()).map_err(|e| format!("Could not clear recent searches: {e}"))
}

/// To the front, once.
pub fn remember(query: &str) {
    let query = query.trim();
    if query.is_empty() || query.contains(['\n', '\r']) {
        return;
    }
    if let Err(e) = super::history::edit_file(&file(), |text| added(parse(text), query).join("\n") + "\n") {
        crate::log!("could not save the recent searches: {e}");
    }
}

fn added(mut list: Vec<String>, query: &str) -> Vec<String> {
    list.retain(|q| q != query);
    list.insert(0, query.into());
    list.truncate(MAX);
    list
}

#[cfg(test)]
mod tests {
    #[test]
    fn newest_first_once() {
        let list = super::added(vec!["a".into(), "b".into()], "b");
        assert_eq!(list, ["b", "a"]);
        let long = (0..150).fold(Vec::new(), |l, i| super::added(l, &i.to_string()));
        assert_eq!((long.len(), long[0].as_str()), (super::MAX, "149"));
    }
}
