//! The list as text: a JSON object a line. All of it is good, or none is.

use super::record::{is_id, Record};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Clone)]
pub(super) struct Rows<R> {
    pub records: Vec<R>,
    /// Fields that `R` doesn't have, by id. A newer build does.
    unknown: HashMap<String, Map<String, Value>>,
}

impl<R> Default for Rows<R> {
    fn default() -> Self {
        Rows { records: Vec::new(), unknown: HashMap::new() }
    }
}

impl<R: Record> Rows<R> {
    /// Fails with the number of the first damaged line, from 1.
    pub fn parse(text: &str, dir: &Path) -> Result<Self, usize> {
        let mut rows = Rows::default();
        let mut ids = HashSet::new();
        for (i, line) in text.lines().enumerate() {
            rows.push(line, dir, &mut ids).ok_or(i + 1)?;
        }
        Ok(rows)
    }

    fn push(&mut self, line: &str, dir: &Path, ids: &mut HashSet<String>) -> Option<()> {
        let row: Value = serde_json::from_str(line).ok()?;
        let record = R::from_json(&row, dir)?;
        let id = record.id();
        if !is_id(id) || !record.stem().is_none_or(is_id) || !ids.insert(id.into()) {
            return None;
        }
        let known = record.to_json();
        let known = known.as_object()?;
        let Value::Object(mut unknown) = row else { return None };
        unknown.retain(|k, _| !known.contains_key(k));
        if !unknown.is_empty() {
            self.unknown.insert(id.into(), unknown);
        }
        self.records.push(record);
        Some(())
    }

    /// None if it couldn't be read back.
    pub fn write(&self, dir: &Path) -> Option<String> {
        let mut text = String::new();
        for r in &self.records {
            let Value::Object(mut row) = r.to_json() else { return None };
            for (k, v) in self.unknown.get(r.id()).into_iter().flatten() {
                row.entry(k.as_str()).or_insert_with(|| v.clone());
            }
            text += &Value::Object(row).to_string();
            text.push('\n');
        }
        let back = Self::parse(&text, dir).ok()?;
        back.records.iter().map(R::id).eq(self.records.iter().map(R::id)).then_some(text)
    }

    /// Drops a field that `R` doesn't have, or doesn't write now.
    pub fn forget(&mut self, id: &str, field: &str) -> bool {
        self.unknown.get_mut(id).is_some_and(|row| row.remove(field).is_some())
    }

    pub fn get(&self, id: &str) -> Option<&R> {
        self.records.iter().find(|r| r.id() == id)
    }

    /// Whether the files with this stem are an entry's.
    pub fn holds(&self, stem: &str) -> bool {
        self.records.iter().any(|r| r.stem() == Some(stem))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Note;
    use super::*;
    use serde_json::json;

    fn parse(text: &str) -> Result<Rows<Note>, usize> {
        Rows::parse(text, Path::new(""))
    }

    #[test]
    fn read_back_as_written() {
        let notes = [Note::new("2-1", "two \"lines\"\r\nשתיים\t"), Note { kept: true, ..Note::new("1-1", "") }];
        let rows = Rows { records: notes.to_vec(), ..Default::default() };
        let text = rows.write(Path::new("")).unwrap();
        assert_eq!((text.lines().count(), text.ends_with('\n')), (2, true));
        assert_eq!(parse(&text).ok().unwrap().records, notes);
        assert_eq!(parse("").ok().unwrap().records, []);
    }

    /// Whatever is wrong, it's an error with its line, not one row fewer.
    #[test]
    fn a_damaged_row_fails_all() {
        let good = Note::new("1-1", "text").to_json();
        let row = |k: &str, v: Value| {
            let mut row = good.clone();
            row[k] = v;
            row.to_string()
        };
        let mut damaged: Vec<String> = ["", " ", "{", "null", "[]", "1", "\u{feff}{}", "\0\0\0"].map(String::from).into();
        damaged.push(format!("{good} {good}"));
        damaged.push(good.to_string()[..20].into());
        damaged.push(row("id", json!("1-1"))); // twice
        damaged.extend([json!("..\\x"), json!(""), json!(3)].map(|id| row("id", id)));
        for k in good.as_object().unwrap().keys() {
            damaged.extend([Value::Null, json!(["x"]), json!(-1.5)].map(|v| row(k, v)));
            let mut missing = good.clone();
            missing.as_object_mut().unwrap().remove(k);
            damaged.push(missing.to_string());
        }
        for bad in damaged {
            let other = Note::new("9-9", "").to_json();
            assert_eq!(parse(&format!("{good}\n{bad}\n{other}\n")).err(), Some(2), "{bad:?}");
        }
    }

    #[test]
    fn fields_of_a_newer_build_stay() {
        let mut row = Note::new("1-1", "text").to_json();
        row["origin"] = json!({"from": "ocr"});
        let mut rows = parse(&format!("{row}\n{}\n", Note::new("2-2", "").to_json())).ok().unwrap();
        rows.records[0].text = "changed".into();
        rows.records.swap(0, 1);
        let text = rows.write(Path::new("")).unwrap();
        let back: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        row["text"] = json!("changed");
        assert_eq!(back, [Note::new("2-2", "").to_json(), row]);
        // One that's not true any more can go on its own.
        assert!(!rows.forget("2-2", "origin") && !rows.forget("1-1", "text"));
        let mut other = rows.clone();
        assert!(other.forget("1-1", "origin") && !other.write(Path::new("")).unwrap().contains("origin"));
        // An entry that's gone takes them with it.
        rows.records.remove(1);
        assert!(!rows.write(Path::new("")).unwrap().contains("origin"));
    }

    #[test]
    fn what_could_not_be_read_back_is_not_written() {
        for ids in [&["1-1", "1-1"][..], &["..\\x"], &[""]] {
            let rows = Rows { records: ids.iter().map(|id| Note::new(id, "")).collect(), ..Default::default() };
            assert!(rows.write(Path::new("")).is_none(), "{ids:?}");
        }
    }
}
