//! The byte transformations for moving saved items out of settings.
//!
//! The journal owns the ordered assignments. It must first decode the legacy
//! items and check their payloads. Here we check the correspondence before
//! removing rows, and change references without round-tripping any settings.

use std::collections::{HashMap, HashSet};

/// Keep an absent optional file distinct from a present, empty one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Files<T> {
    pub ini: T,
    pub bias: Option<T>,
    pub history: Option<T>,
}

impl Files<Vec<u8>> {
    pub fn as_bytes(&self) -> Files<&[u8]> {
        Files { ini: &self.ini, bias: self.bias.as_deref(), history: self.history.as_deref() }
    }
}

/// Counts occurrences, including repeated references to the same missing item.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Missing {
    pub ini: usize,
    pub bias: usize,
    pub history: usize,
}

pub struct Migration {
    pub files: Files<Vec<u8>>,
    pub missing: Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum File {
    Ini,
    Bias,
    History,
}

/// Safe to report. Line and record numbers are one-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidAssignment(usize),
    Damaged(File, usize),
    Collision(File, usize),
    UnknownId(File, usize),
    WrongMap,
    Changed(File),
    WrongMissingCount,
}

struct Index<'a> {
    first: HashMap<String, &'a str>,
    ids: HashSet<&'a str>,
}

impl<'a> Index<'a> {
    fn new(assignments: &'a [(String, String)]) -> Result<Self, Error> {
        let mut first = HashMap::new();
        let mut ids = HashSet::new();
        for (i, (name, id)) in assignments.iter().enumerate() {
            if name.trim().is_empty() || id.is_empty() || id.trim() != id
                || id.contains(['\0', '\t', '\r', '\n']) || !ids.insert(id.as_str())
            {
                return Err(Error::InvalidAssignment(i + 1));
            }
            // Match saved_texts::find, including its first match for duplicates.
            first.entry(name.to_lowercase()).or_insert(id.as_str());
        }
        Ok(Self { first, ids })
    }
}
