//! Matching a query against a name, after Flow Launcher's StringMatcher:
//! substring, acronym ("vs19" -> Visual Studio 2019, "ps" -> PowerShell)
//! and in-order fuzzy ("chrm" -> Chrome). Every whitespace-separated term
//! must match; the result scores 0..=100 and says which bytes matched.

use std::ops::Range;

pub struct Match {
    pub score: f32,
    /// Byte ranges of the text that matched, sorted, merged.
    pub ranges: Vec<Range<usize>>,
}

/// Matches `query` against `text`; None if any term doesn't match well enough.
pub fn fuzzy(query: &str, text: &str) -> Option<Match> {
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return None;
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let lower: Vec<char> = chars.iter().map(|&(_, c)| fold(c)).collect();
    let starts = word_starts(&chars);
    let mut total = 0.;
    let mut picked: Vec<usize> = Vec::new(); // char indices
    for term in &terms {
        let t: Vec<char> = term.chars().map(fold).collect();
        let (score, ix) = term_match(&t, &lower, &starts)?;
        total += score;
        picked.extend(ix);
    }
    picked.sort_unstable();
    picked.dedup();
    let ranges = to_ranges(&picked, &chars, text.len());
    Some(Match { score: total / terms.len() as f32, ranges })
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Where words start: the beginning, after a non-alphanumeric, at a camelCase
/// hump, and where a run of digits or letters begins.
fn word_starts(chars: &[(usize, char)]) -> Vec<bool> {
    let mut out = vec![false; chars.len()];
    for i in 0..chars.len() {
        let c = chars[i].1;
        if !c.is_alphanumeric() {
            continue;
        }
        out[i] = match i.checked_sub(1).map(|p| chars[p].1) {
            None => true,
            Some(p) => !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase()) || (p.is_ascii_digit() != c.is_ascii_digit()),
        };
    }
    out
}

/// Best way one term matches: (score, matched char indices).
fn term_match(t: &[char], s: &[char], starts: &[bool]) -> Option<(f32, Vec<usize>)> {
    if t.is_empty() || t.len() > s.len() {
        return None;
    }
    let mut best: Option<(f32, Vec<usize>)> = None;
    let mut consider = |score: f32, ix: Vec<usize>| {
        if best.as_ref().is_none_or(|b| score > b.0) {
            best = Some((score, ix));
        }
    };
    // Substring: whole, prefix, at a word start, anywhere.
    let mut at_word = None;
    let mut anywhere = None;
    for i in 0..=s.len() - t.len() {
        if s[i..i + t.len()] == *t {
            if starts[i] && at_word.is_none() {
                at_word = Some(i);
            }
            anywhere.get_or_insert(i);
        }
    }
    if let Some(i) = at_word.or(anywhere) {
        let whole_word_end = i + t.len() == s.len() || !s[i + t.len()].is_alphanumeric();
        let score = if i == 0 && t.len() == s.len() {
            100.
        } else if i == 0 && whole_word_end {
            92. // "report" in "report.docx"
        } else if i == 0 {
            85.
        } else if starts[i] {
            70.
        } else {
            45.
        };
        // Covering more of the name is better.
        consider(score + 8. * t.len() as f32 / s.len() as f32, (i..i + t.len()).collect());
    }
    if let Some((ratio, ix)) = acronym(t, s, starts) {
        consider(55. + 25. * ratio, ix);
    }
    if let Some((compact, ix)) = subsequence(t, s, starts) {
        consider(15. + 25. * compact, ix);
    }
    best
}

/// Each query char matches the next word start; a digit may also continue the
/// digit run it is in ("vs19"). Returns (share of the words used, indices).
fn acronym(t: &[char], s: &[char], starts: &[bool]) -> Option<(f32, Vec<usize>)> {
    if t.len() < 2 {
        return None;
    }
    let mut ix: Vec<usize> = Vec::new();
    let mut si = 0;
    for &c in t {
        let mut found = None;
        // continue a digit run
        if let Some(&last) = ix.last() {
            if c.is_ascii_digit() && last + 1 < s.len() && s[last].is_ascii_digit() && s[last + 1] == c {
                found = Some(last + 1);
            }
        }
        if found.is_none() {
            found = (si..s.len()).find(|&j| starts[j] && s[j] == c);
        }
        // a number may be typed by its end ("19" for 2019)
        if found.is_none() && c.is_ascii_digit() {
            found = (si..s.len()).find(|&j| s[j] == c);
        }
        let j = found?;
        ix.push(j);
        si = j + 1;
    }
    let words = starts.iter().filter(|&&b| b).count().max(1);
    let used = ix.iter().filter(|&&j| starts[j]).count();
    Some((used as f32 / words as f32, ix))
}

/// All chars in order. Rejected when they are spread too thin and the first
/// one isn't at a word start. Returns (compactness 0..1, indices).
fn subsequence(t: &[char], s: &[char], starts: &[bool]) -> Option<(f32, Vec<usize>)> {
    let first = (0..s.len()).find(|&j| s[j] == t[0] && starts[j]).or_else(|| s.iter().position(|&c| c == t[0]))?;
    let mut ix = vec![first];
    let mut j = first + 1;
    for &c in &t[1..] {
        while j < s.len() && s[j] != c {
            j += 1;
        }
        if j == s.len() {
            return None;
        }
        ix.push(j);
        j += 1;
    }
    let span = (ix[ix.len() - 1] - ix[0] + 1) as f32;
    let compact = t.len() as f32 / span;
    if t.len() < 3 || (compact < 0.5 && !starts[first]) || compact < 0.25 {
        return None;
    }
    Some((compact, ix))
}

fn to_ranges(ix: &[usize], chars: &[(usize, char)], len: usize) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for &i in ix {
        let (start, c) = chars[i];
        let end = chars.get(i + 1).map_or(len, |n| n.0).min(start + c.len_utf8().max(1)).max(start + c.len_utf8());
        match out.last_mut() {
            Some(r) if r.end == start => r.end = end,
            _ => out.push(start..end),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::fuzzy;

    fn score(q: &str, t: &str) -> f32 {
        fuzzy(q, t).map_or(-1., |m| m.score)
    }

    #[test]
    fn kinds_of_match() {
        assert!(score("chrome", "Google Chrome") > 0.);
        assert!(score("vs19", "Visual Studio 2019") > 0.);
        assert!(score("ps", "PowerShell") > 0.);
        assert!(score("chrm", "Google Chrome") > 0.);
        assert!(score("xyz", "Google Chrome") < 0.);
        // every term must match
        assert!(score("google edge", "Google Chrome") < 0.);
        assert!(score("chr goo", "Google Chrome") > 0.);
    }

    #[test]
    fn better_matches_score_higher() {
        assert!(score("note", "Notepad") > score("note", "OneNote"));
        assert!(score("notepad", "Notepad") > score("notepad", "Notepad++"));
        assert!(score("vsc", "Visual Studio Code") > score("vsc", "vlc player settings center"));
        assert!(score("code", "Visual Studio Code") > score("code", "Barcode Maker"));
    }

    #[test]
    fn highlights_are_byte_ranges() {
        let m = fuzzy("vs", "Visual Studio").unwrap();
        assert_eq!(m.ranges, vec![0..1, 7..8]);
        let m = fuzzy("שלו", "שלום עולם").unwrap();
        assert_eq!(m.ranges, vec![0..6]);
    }
}
