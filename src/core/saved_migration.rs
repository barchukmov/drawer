//! The byte transformations for moving saved items out of settings.
//!
//! The journal owns the ordered assignments. It must first decode the legacy
//! items and check their payloads. Here we check the correspondence before
//! removing rows, and change references without round-tripping any settings.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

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
    UnknownId(File, usize),
    WrongMap,
    Changed(File),
    WrongMissingCount,
}

struct Index<'a> {
    assignments: &'a [(String, String)],
    first: HashMap<String, &'a str>,
    ids: HashSet<&'a str>,
    others: Option<&'a HashSet<String>>,
}

impl<'a> Index<'a> {
    fn new(assignments: &'a [(String, String)]) -> Result<Self, Error> {
        let mut first = HashMap::new();
        let mut ids = HashSet::new();
        for (i, (name, id)) in assignments.iter().enumerate() {
            if name.trim().is_empty() || id.is_empty() || id.trim() != id || id.contains(['\0', '\t', '\r', '\n']) || !ids.insert(id.as_str()) {
                return Err(Error::InvalidAssignment(i + 1));
            }
            // Match saved_texts::find, including its first match for duplicates.
            first.entry(name.to_lowercase()).or_insert(id.as_str());
        }
        Ok(Self { assignments, first, ids, others: None })
    }
}

/// Assignments are (legacy name, opaque id without the "saved:" prefix).
/// Use the same assignments for every retry, including on already migrated files.
///
/// `others` are the ids of the items that have moved before, if any have: what
/// points at one stays so, and at one that's gone since is only counted. In a
/// first move there can't be such a reference.
pub fn migrate(assignments: &[(String, String)], others: Option<&HashSet<String>>, input: Files<&[u8]>) -> Result<Migration, Error> {
    rewrite(assignments, others, input, false)
}

fn rewrite(assignments: &[(String, String)], others: Option<&HashSet<String>>, input: Files<&[u8]>, require_legacy: bool) -> Result<Migration, Error> {
    let index = Index { others, ..Index::new(assignments)? };
    let mut missing = Missing::default();
    let transform = |file, bytes, count| rewrite_file(file, bytes, &index, count, require_legacy);
    let files = Files {
        ini: transform(File::Ini, input.ini, &mut missing.ini)?,
        bias: input.bias.map(|b| transform(File::Bias, b, &mut missing.bias)).transpose()?,
        history: input.history.map(|b| transform(File::History, b, &mut missing.history)).transpose()?,
    };
    Ok(Migration { files, missing })
}

/// Verify the bytes read back against the backup, not just against themselves.
/// Exact comparison also verifies the identity and position of every dangling
/// reference. Reparse the result to check that all remaining targets are final.
pub fn validate(assignments: &[(String, String)], others: Option<&HashSet<String>>, backup: Files<&[u8]>, actual: Files<&[u8]>, missing: Missing) -> Result<(), Error> {
    for (source, require_legacy) in [(backup, true), (actual, false)] {
        let expected = rewrite(assignments, others, source, require_legacy)?;
        let files = expected.files.as_bytes();
        if files.ini != actual.ini {
            return Err(Error::Changed(File::Ini));
        }
        if files.bias != actual.bias {
            return Err(Error::Changed(File::Bias));
        }
        if files.history != actual.history {
            return Err(Error::Changed(File::History));
        }
        if expected.missing != missing {
            return Err(Error::WrongMissingCount);
        }
    }
    Ok(())
}

enum Row<'a> {
    Keep,
    Legacy(String),
    // Always a subslice of the input line, even after trimming.
    Reference(&'a str, Kind<'a>),
}

enum Kind<'a> {
    Rank(&'a [u8], u32),
    PinOrBury,
    Other,
}

#[derive(PartialEq, Eq, Hash)]
enum Key<'a> {
    Rank(&'a [u8], &'a str),
    // Keep the operation, source and title distinct, even for the same id.
    Bias(&'a [u8], &'a str, &'a [u8]),
}

#[derive(Default)]
struct Group {
    first: usize,
    rewritten: bool,
    total: u32,
    later: Vec<Range<usize>>,
}

// A rewritten row can come after several already-final rows. Wait until
// we know the whole group before dropping any of them or changing a count.
fn merge(out: Vec<u8>, groups: HashMap<Key<'_>, Group>) -> Vec<u8> {
    let mut edits = Vec::new();
    for (key, group) in groups {
        if !group.rewritten || group.later.is_empty() {
            continue;
        }
        if let Key::Rank(..) = key {
            // The first tab ends the count, regardless of its original width.
            let width = out[group.first..].iter().take_while(|&&b| b != b'\t').count();
            edits.push((group.first..group.first + width, group.total.to_string()));
        }
        edits.extend(group.later.into_iter().map(|row| (row, String::new())));
    }
    if edits.is_empty() {
        return out;
    }
    edits.sort_unstable_by_key(|(span, _)| span.start);
    let mut merged = Vec::with_capacity(out.len());
    let mut pos = 0;
    for (span, replacement) in edits {
        merged.extend_from_slice(&out[pos..span.start]);
        merged.extend_from_slice(replacement.as_bytes());
        pos = span.end;
    }
    merged.extend_from_slice(&out[pos..]);
    merged
}

fn rewrite_file(file: File, bytes: &[u8], index: &Index, missing: &mut usize, require_legacy: bool) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut body = bytes;
    while let Some(rest) = body.strip_prefix(b"\xef\xbb\xbf") {
        out.extend_from_slice(b"\xef\xbb\xbf");
        body = rest;
    }
    if file == File::Bias && body.trim_ascii().is_empty() {
        return Err(Error::Damaged(file, 1));
    }

    let mut removed = 0;
    let mut groups = HashMap::<Key, Group>::new();
    for (i, raw) in body.split_inclusive(|&b| b == b'\n').enumerate() {
        let number = i + 1;
        let line = raw.strip_suffix(b"\r\n").or_else(|| raw.strip_suffix(b"\n")).unwrap_or(raw);
        let damaged = Error::Damaged(file, number);
        // A second BOM hidden behind a removed row could become a file
        // prefix and expose a different key when the output is read back.
        if line.contains(&b'\r') || line.contains(&0) || line.starts_with(b"\xef\xbb\xbf") {
            return Err(damaged);
        }
        let row = match file {
            File::Ini => ini(line),
            File::Bias => bias(line, i == 0),
            File::History => history(line),
        }
        .ok_or(damaged)?;
        let (id, kind) = match row {
            Row::Keep => {
                out.extend_from_slice(raw);
                continue;
            }
            Row::Legacy(name) => {
                if index.assignments.get(removed).is_none_or(|(expected, _)| *expected != name) {
                    return Err(Error::WrongMap);
                }
                removed += 1;
                continue;
            }
            Row::Reference(id, kind) => (id, kind),
        };

        let (target, rewritten) = if let Some(name) = id.strip_prefix("text:") {
            if name.trim().is_empty() {
                return Err(damaged);
            }
            if let Some(&target) = index.first.get(&name.to_lowercase()) {
                (target, true)
            } else {
                *missing += 1;
                out.extend_from_slice(raw);
                continue;
            }
        } else if let Some(target) = id.strip_prefix("saved:") {
            if !index.ids.contains(target) {
                let others = index.others.ok_or(Error::UnknownId(file, number))?;
                *missing += usize::from(!others.contains(target));
                out.extend_from_slice(raw);
                continue;
            }
            (target, false)
        } else {
            out.extend_from_slice(raw);
            continue;
        };

        // Use the field's position, never a substring search. A title,
        // nickname or query can contain the very same bytes.
        let start = id.as_ptr().addr() - raw.as_ptr().addr();
        let row_start = out.len();
        if rewritten {
            out.extend_from_slice(&raw[..start]);
            out.extend_from_slice(b"saved:");
            out.extend_from_slice(target.as_bytes());
            out.extend_from_slice(&raw[start + id.len()..]);
        } else {
            out.extend_from_slice(raw);
        }
        let (key, count) = match kind {
            Kind::Rank(query, count) => (Key::Rank(query, target), count),
            Kind::PinOrBury => (Key::Bias(&line[..start], target, &line[start + id.len()..]), 0),
            Kind::Other => continue,
        };
        let group = groups.entry(key).or_insert_with(|| Group { first: row_start, ..Group::default() });
        group.rewritten |= rewritten;
        group.total = group.total.saturating_add(count);
        if row_start != group.first {
            group.later.push(row_start..out.len());
        }
    }
    // Only a retry may have already removed all the legacy rows.
    if file == File::Ini && (require_legacy || removed != 0) && removed != index.assignments.len() {
        return Err(Error::WrongMap);
    }
    Ok(merge(out, groups))
}

// Normal settings parsing drops malformed rows, fills in defaults and trims
// values. Bias parsing also loses the original byte spans. Only decode fields
// needed to classify the row and interpret the reference.
fn field(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok().filter(|s| !s.trim().is_empty())
}

fn ini(line: &[u8]) -> Option<Row<'_>> {
    const KEYS: [&str; 7] = ["saved_text", "saved_item", "shortcut_off", "shortcut", "clipboard_shortcut", "dictation_shortcut", "search_shortcut"];
    let mut parts = line.splitn(2, |&b| b == b'=');
    let head = parts.next()?;
    let value = parts.next();
    let key = String::from_utf8_lossy(head);
    let key = key.trim();
    if key.starts_with([';', '#']) || line.trim_ascii().is_empty() {
        return Some(Row::Keep);
    }
    if !KEYS.contains(&key) {
        // Preserve opaque settings, even when their values aren't UTF-8.
        // A broken delimiter or unreadable key can hide a reference.
        let broken_key =
            KEYS.iter().any(|k| key.strip_prefix(k).is_some_and(|tail| tail.starts_with(char::is_whitespace) || tail.starts_with([':', '\u{fffd}'])));
        let unclassified = value.is_some() && (key.contains('\u{fffd}') || key.is_empty());
        if broken_key || (unclassified && (line.windows(5).any(|s| s == b"text:") || line.windows(6).any(|s| s == b"saved:"))) {
            return None;
        }
        return Some(Row::Keep);
    }
    let value = value?;
    if key == "saved_text" {
        // Settings trims the whole value before saved_texts::parse splits it.
        let value = std::str::from_utf8(value).ok()?.trim();
        let (name, _) = value.split_once('\t').unwrap_or((value, ""));
        let name = name.trim();
        return Some(if name.is_empty() { Row::Keep } else { Row::Legacy(name.into()) });
    }
    if key == "saved_item" {
        // The saved collection decoder owns validation of the nested entry
        // and its attachments. Check the envelope and ordered name here too.
        #[derive(serde::Deserialize)]
        struct Legacy {
            name: String,
            #[serde(default, rename = "text")]
            _text: String,
            #[serde(default)]
            copy: serde_json::Value,
        }
        let item: Legacy = serde_json::from_slice(value).ok()?;
        if item.name.trim().is_empty() || !(item.copy.is_null() || item.copy.is_object()) {
            return None;
        }
        return Some(Row::Legacy(item.name));
    }
    if key == "shortcut_off" {
        // OffRule::parse splits once. Tabs inside the final id are data.
        let mut fields = value.splitn(2, |&b| b == b'\t');
        field(fields.next()?)?;
        return Some(Row::Reference(field(fields.next()?)?.trim(), Kind::Other));
    }

    let mut fields = value.split(|&b| b == b'\t');
    let hotkey = crate::bindings::parse_hotkey(field(fields.next()?)?)?;
    field(fields.next()?)?;
    let id = field(fields.next()?)?.trim();
    fields.next(); // optional title
    if hotkey.vk == 0 || fields.next().is_some() {
        return None;
    }
    if key != "shortcut" {
        // Window shortcuts refer only to local commands.
        return (!id.starts_with("text:") && !id.starts_with("saved:")).then_some(Row::Keep);
    }
    Some(Row::Reference(id, Kind::Other))
}

fn bias(line: &[u8], first: bool) -> Option<Row<'_>> {
    const HEADING: &[u8] = b"# drawer search bias: pin / nick / bury / favorite-folder / buried-folder, tab-separated";
    if line.starts_with(b"#") {
        // As in Bias::parse_lines, reject a first line cut off in the heading.
        return (!(first && line != HEADING && HEADING.starts_with(line))).then_some(Row::Keep);
    }
    if line.trim_ascii().is_empty() {
        return Some(Row::Keep);
    }
    let mut fields = line.split(|&b| b == b'\t');
    let kind = fields.next()?;
    match kind {
        b"favorite-folder" | b"buried-folder" => {
            return (!fields.next()?.trim_ascii().is_empty() && fields.next().is_none()).then_some(Row::Keep);
        }
        b"nick" => {
            if fields.next()?.trim_ascii().is_empty() {
                return None;
            }
        }
        b"pin" | b"bury" => {}
        _ => return None,
    }
    field(fields.next()?)?; // source
    let id = field(fields.next()?)?;
    fields.next(); // optional title
    if kind == b"nick" {
        fields.next(); // optional icon
    }
    let reference = if kind == b"nick" { Kind::Other } else { Kind::PinOrBury };
    fields.next().is_none().then_some(Row::Reference(id, reference))
}

fn history(line: &[u8]) -> Option<Row<'_>> {
    if line.is_empty() || line.starts_with(b"#") {
        return Some(Row::Keep);
    }
    // Match history::parse: the query may be empty and the id is the
    // entire remainder. Do not normalize queries or prune.
    let mut fields = line.splitn(3, |&b| b == b'\t');
    let count = field(fields.next()?)?.parse::<u32>().ok()?;
    let query = fields.next()?;
    Some(Row::Reference(field(fields.next()?)?, Kind::Rank(query, count)))
}

#[cfg(test)]
mod tests;
