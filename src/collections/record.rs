//! What a collection holds, and the ids that name it.

use serde_json::Value;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub trait Record: Clone + PartialEq + Send + 'static {
    /// From [`Tx::new_id`](super::Tx::new_id), and never another one later.
    fn id(&self) -> &str;

    /// What its files are named by, `<stem>.<what>`; None if it has none. An
    /// entry whose content changes while it stays the same one has another
    /// stem for it each time, from [`Tx::new_id`](super::Tx::new_id) as well.
    fn stem(&self) -> Option<&str> {
        Some(self.id())
    }

    /// An object with every field, also those at their default.
    fn to_json(&self) -> Value;

    /// None if a field is missing or isn't what `to_json` writes: with a guess
    /// for it, the next save would lose what's left. A field added since the
    /// first build may be missing, but not wrong. Fields it doesn't know are
    /// kept in the list without it. `dir` is where the entry's files are.
    fn from_json(row: &Value, dir: &Path) -> Option<Self>;
}

/// Whether it can name an entry and its files. Any process can send one.
pub fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

/// When it was made, in milliseconds, then what makes it the only one: two
/// processes may make one in the same millisecond, before either has the lock.
pub(super) fn some_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    format!("{ms}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_name_files_so_only_ours() {
        assert!(is_id("1766400000000-12") && is_id(&some_id()) && some_id() != some_id());
        // The longest there can be, for a very long time.
        assert!(is_id(&format!("9999999999999-{}-{}", u32::MAX, u32::MAX)));
        for id in ["", "..", r"..\x", "a", "1.2", "1/2", "1 1", "١", &"1".repeat(41)] {
            assert!(!is_id(id), "{id}");
        }
    }
}
