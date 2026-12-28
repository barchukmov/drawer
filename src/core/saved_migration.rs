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
            if name.trim().is_empty() || id.is_empty() || id.trim() != id || id.contains(['\0', '\t', '\r', '\n']) || !ids.insert(id.as_str()) {
                return Err(Error::InvalidAssignment(i + 1));
            }
            // Match saved_texts::find, including its first match for duplicates.
            first.entry(name.to_lowercase()).or_insert(id.as_str());
        }
        Ok(Self { first, ids })
    }
}

/// Assignments are (legacy name, opaque id without the "saved:" prefix).
/// Use the same assignments for every retry, including on already migrated files.
pub fn migrate(assignments: &[(String, String)], input: Files<&[u8]>) -> Result<Migration, Error> {
    let index = Index::new(assignments)?;
    let mut missing = Missing::default();
    let rewrite = |file, bytes, count| rewrite_file(file, bytes, assignments, &index, count);
    let files = Files {
        ini: rewrite(File::Ini, input.ini, &mut missing.ini)?,
        bias: input.bias.map(|b| rewrite(File::Bias, b, &mut missing.bias)).transpose()?,
        history: input.history.map(|b| rewrite(File::History, b, &mut missing.history)).transpose()?,
    };
    Ok(Migration { files, missing })
}

/// Verify the bytes read back against the backup, not just against themselves.
/// Exact comparison also verifies the identity and position of every dangling
/// reference. Reparse the result to check that all remaining targets are final.
pub fn validate(assignments: &[(String, String)], backup: Files<&[u8]>, actual: Files<&[u8]>, missing: Missing) -> Result<(), Error> {
    for source in [backup, actual] {
        let expected = migrate(assignments, source)?;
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
    Shortcut(u32, u32),
    Rank(&'a [u8]),
    Other,
}

fn rewrite_file(file: File, bytes: &[u8], assignments: &[(String, String)], index: &Index, missing: &mut usize) -> Result<Vec<u8>, Error> {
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
    let mut shortcuts = HashSet::new();
    let mut hotkeys = HashSet::new();
    let mut ranks = HashSet::new();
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
                if assignments.get(removed).is_none_or(|(expected, _)| *expected != name) {
                    return Err(Error::WrongMap);
                }
                removed += 1;
                continue;
            }
            Row::Reference(id, kind) => (id, kind),
        };

        let mut replacement = None;
        if let Some(name) = id.strip_prefix("text:") {
            if name.trim().is_empty() {
                return Err(damaged);
            }
            if let Some(target) = index.first.get(&name.to_lowercase()) {
                replacement = Some(format!("saved:{target}"));
            } else {
                *missing += 1;
            }
        } else if let Some(target) = id.strip_prefix("saved:") {
            if !index.ids.contains(target) {
                return Err(Error::UnknownId(file, number));
            }
        }

        // Assignment and ranking would silently pick a winner on reload.
        // There is no lossless way to merge these rows or their counts.
        let final_id = replacement.as_deref().unwrap_or(id);
        let unique = match kind {
            Kind::Shortcut(mods, vk) => shortcuts.insert(final_id.to_owned()) && hotkeys.insert((mods, vk)),
            Kind::Rank(query) => ranks.insert((query, final_id.to_owned())),
            Kind::Other => true,
        };
        if !unique {
            return Err(Error::Collision(file, number));
        }

        if let Some(new) = replacement {
            // Use the field's position, never a substring search. A title,
            // nickname or query can contain the very same bytes.
            let start = id.as_ptr().addr() - raw.as_ptr().addr();
            out.extend_from_slice(&raw[..start]);
            out.extend_from_slice(new.as_bytes());
            out.extend_from_slice(&raw[start + id.len()..]);
        } else {
            out.extend_from_slice(raw);
        }
    }
    // Zero legacy rows is also the result of an earlier successful pass.
    if removed != 0 && removed != assignments.len() {
        return Err(Error::WrongMap);
    }
    Ok(out)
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
        let unclassified = value.is_none() || key.contains('\u{fffd}') || key.is_empty();
        if broken_key || (unclassified && (line.windows(5).any(|s| s == b"text:") || line.windows(6).any(|s| s == b"saved:"))) {
            return None;
        }
        return Some(Row::Keep);
    }
    let value = value?;
    if key == "saved_text" {
        let (name, _) = std::str::from_utf8(value).ok()?.split_once('\t')?;
        return (!name.trim().is_empty()).then(|| Row::Legacy(name.trim().into()));
    }
    if key == "saved_item" {
        // The saved collection decoder owns validation of the nested entry
        // and its attachments. Check the envelope and ordered name here too.
        #[derive(serde::Deserialize)]
        struct Legacy {
            name: String,
            #[serde(rename = "text")]
            _text: String,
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
    Some(Row::Reference(id, Kind::Shortcut(hotkey.mods, hotkey.vk)))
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
    fields.next().is_none().then_some(Row::Reference(id, Kind::Other))
}

fn history(line: &[u8]) -> Option<Row<'_>> {
    if line.is_empty() || line.starts_with(b"#") {
        return Some(Row::Keep);
    }
    // Match history::parse: the query may be empty and the id is the
    // entire remainder. Do not normalize queries, regenerate counts or prune.
    let mut fields = line.splitn(3, |&b| b == b'\t');
    field(fields.next()?)?.parse::<u32>().ok()?;
    let query = fields.next()?;
    Some(Row::Reference(field(fields.next()?)?, Kind::Rank(query)))
}

#[cfg(test)]
mod tests;
