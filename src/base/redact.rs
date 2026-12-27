//! Process-local API keys. Logging must never load settings (the load itself can fail).
use std::sync::RwLock;

/// Shorter isn't a key: masking a letter or two would only garble messages.
const SHORTEST: usize = 8;

#[derive(Default)]
struct Keys(RwLock<Vec<String>>);

static CURRENT: Keys = Keys(RwLock::new(Vec::new()));

impl Keys {
    fn set(&self, keys: [&str; 3]) {
        let mut keys: Vec<_> = keys.into_iter().filter(|k| k.len() >= SHORTEST).map(str::to_owned).collect();
        // One key may be a prefix of another.
        keys.sort_by_key(|k| std::cmp::Reverse(k.len()));
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = keys;
    }

    fn redact(&self, s: &str) -> String {
        let mut out = s.to_owned();
        for key in self.0.read().unwrap_or_else(|e| e.into_inner()).iter() {
            if out.contains(key) {
                out = out.replace(key, "***");
            }
        }
        out
    }
}

pub fn set(keys: [&str; 3]) {
    CURRENT.set(keys);
}

pub fn text(s: &str) -> String {
    CURRENT.redact(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_every_occurrence_and_refreshes_without_reading_settings() {
        let keys = Keys::default();
        keys.set(["test-key", "test-key-long", "third-key"]);
        assert_eq!(keys.redact("test-key-long test-key third-key/test-key"), "*** *** ***/***");
        keys.set(["other-key", "te", ""]);
        assert_eq!(keys.redact("test-key other-key"), "test-key ***");
    }
}
