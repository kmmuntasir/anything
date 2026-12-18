//! Everything-style query language: whitespace-separated terms with quotes, `-` negation,
//! `*`/`?` wildcards, `ext:`/`parent:` filters and `size:`/`dm:` metadata filters, matched
//! against the name index.
//!
//! A term containing `/` is matched against the full path; `parent:` is matched against the
//! path of the containing folder; `ext:` against the name's extension. Everything is AND-ed;
//! negated terms must not match. Needles are lowercased at parse time when the search is
//! case-insensitive, so they compare against the index's lowercased names.
//!
//! `size:` (e.g. `size:>10mb`, `size:1gb..2gb`) and `dm:` (e.g. `dm:today`,
//! `dm:>2024-01-01`, `dm:2024-01-01..2024-06-30`) filter on metadata, not the name, so the
//! caller reads each candidate's size and modified time and narrows with [`Query::matches_meta`].
//! Date windows are local calendar days; relative keywords (`today`, `this-week`, …) resolve
//! against "today" at parse time. A malformed filter value falls back to a literal text term,
//! the same policy as an empty `ext:`.

use std::time::{SystemTime, UNIX_EPOCH};

/// What a text term is matched against.
#[
    derive(Clone,
         Copy,
         PartialEq,
         Debug,
    )
]
enum Target {
    /// The file or folder name (or the full path when Match Path is on).
    Name,
    /// The full path.
    Path,
    /// The path of the containing folder (the full path up to its last `/`).
    ParentDir,
}

enum Term {
    Text {
        negated: bool,
        target: Target,
        /// Substring pattern (when not a wildcard).
        sub: Option<Vec<u8>>,
        /// Wildcard pattern (`*` and `?`), matched byte-wise.
        wild: Option<Vec<u8>>,
    },
    /// `ext:` filter: the extension must equal or wildcard-match one alternative.
    Ext {
        negated: bool,
        /// (pattern, is_wildcard) per `|`-separated alternative, leading `.` stripped.
        alts: Vec<(Vec<u8>, bool)>,
    },
}

/// A filter on file metadata, matched after the name pass (see [`Query::matches_meta`]).
enum MetaTerm {
    /// `size:` filter.
    Size { negated: bool, filter: SizeFilter },
    /// `dm:` filter: inclusive local calendar-day bounds (days since 1970-01-01, negative
    /// before); `None` is unbounded on that side.
    Date { negated: bool, lo: Option<i64>, hi: Option<i64> },
}

/// A parsed `size:` value: a comparison, or an inclusive range.
struct SizeFilter {
    op: SizeOp,
    /// The operand of Gt/Lt/Eq, or the inclusive lower bound of a range.
    a: u64,
    /// The inclusive upper bound of a range, when given.
    b: Option<u64>,
}

enum SizeOp {
    Gt,
    Lt,
    Eq,
    Range,
}

impl SizeFilter {
    fn matches(&self, len: u64) -> bool {
        match self.op {
            SizeOp::Gt => len > self.a,
            SizeOp::Lt => len < self.a,
            SizeOp::Eq => len == self.a,
            SizeOp::Range => len >= self.a && self.b.is_none_or(|b| len <= b),
        }
    }
}

/// A parsed query. `needs_path` says whether matching requires the entry's full path.
pub struct Query {
    terms: Vec<Term>,
    /// `size:`/`dm:` filters, matched against metadata instead of the name.
    meta: Vec<MetaTerm>,
    /// Match Path toggle: plain name terms are matched against the full path.
    name_is_path: bool,
    /// Match Whole Word toggle: text terms must match at word boundaries.
    match_word: bool,
    pub needs_path: bool,
}

impl Query {
    /// True when the query places no constraint on names (every entry matches by name).
    /// Metadata filters may still apply; see [`needs_stats`](Self::needs_stats).
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// True when the query has `size:`/`dm:` filters: the caller must read each candidate's
    /// metadata and narrow with [`matches_meta`](Self::matches_meta).
    pub fn needs_stats(&self) -> bool {
        !self.meta.is_empty()
    }

    /// Whether `name` (and `path`, when [`needs_path`](Self::needs_path)) matches the name
    /// terms. Metadata filters are not checked here; see [`matches_meta`](Self::matches_meta).
    pub fn matches(&self, name: &[u8], path: Option<&[u8]>) -> bool {
        self.terms
            .iter()
            .all(|t| t.matches(name, path, self.name_is_path, self.match_word) != t.negated())
    }

    /// Whether `len` bytes and an `mtime` pass every metadata filter. A missing `mtime` fails
    /// `dm:` terms (an unknown date cannot satisfy one) but leaves `size:` terms to `len`.
    pub fn matches_meta(&self, len: u64, mtime: Option<SystemTime>) -> bool {
        self.meta.is_empty()
            || self.matches_meta_day(len, mtime.map(local_civil_day))
    }

    /// Day-based core of [`matches_meta`](Self::matches_meta), for tests.
    fn matches_meta_day(&self, len: u64, day: Option<i64>) -> bool {
        self.meta.iter().all(|t| match t {
            MetaTerm::Size { negated, filter } => filter.matches(len) != *negated,
            MetaTerm::Date { negated, lo, hi } => {
                let m = day.is_some_and(|d| lo.is_none_or(|lo| d >= lo) && hi.is_none_or(|hi| d <= hi));
                m != *negated
            }
        })
    }

    /// Parses `query` for the current local day (the reference for `dm:` keywords).
    pub fn parse(query: &str, match_case: bool, match_path: bool, match_word: bool) -> Query {
        Query::parse_at(query, match_case, match_path, match_word, local_civil_day(SystemTime::now()))
    }

    /// [`parse`](Self::parse) with "today" fixed to `today` (a local calendar day), so the
    /// relative date keywords are deterministic in tests.
    pub fn parse_at(query: &str, match_case: bool, match_path: bool, match_word: bool, today: i64) -> Query {
        let mut terms = Vec::new();
        let mut meta = Vec::new();
        for token in tokenize(query) {
            // Case-insensitive searches compare lowercased needles against lowercased names.
            let token = if match_case { token } else { token.to_lowercase() };
            let (negated, token) = match token.strip_prefix('-') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, token.as_str()),
            };
            // Metadata filters first; a malformed value falls through to a literal text term.
            if let Some(value) = token.strip_prefix("size:") {
                if let Some(filter) = parse_size_value(value) {
                    meta.push(MetaTerm::Size { negated, filter });
                    continue;
                }
            }
            if let Some(value) = token.strip_prefix("dm:") {
                if let Some((lo, hi)) = parse_date_value(value, today) {
                    meta.push(MetaTerm::Date { negated, lo, hi });
                    continue;
                }
            }
            let term = if let Some(value) = token.strip_prefix("ext:") {
                let alts: Vec<(Vec<u8>, bool)> = value
                    .split('|')
                    .filter(|a| !a.is_empty())
                    .map(|a| {
                        let a = a.strip_prefix('.').unwrap_or(a);
                        (a.as_bytes().to_vec(), a.contains('*') || a.contains('?'))
                    })
                    .collect();
                // An empty filter would silently match nothing; keep it a literal term instead.
                match alts.is_empty() {
                    true => text_term(negated, Target::Name, token),
                    false => Term::Ext { negated, alts },
                }
            } else if let Some(value) = token.strip_prefix("parent:") {
                match value.is_empty() {
                    true => text_term(negated, Target::Name, token),
                    false => text_term(negated, Target::ParentDir, value),
                }
            } else if token.contains('/') {
                text_term(negated, Target::Path, token)
            } else {
                text_term(negated, Target::Name, token)
            };
            terms.push(term);
        }
        let name_is_path = match_path;
        let needs_path = terms.iter().any(|t| match t {
            Term::Text { target: Target::Path | Target::ParentDir, .. } => true,
            Term::Text { target: Target::Name, .. } => name_is_path,
            Term::Ext { .. } => false,
        });
        Query { terms, meta, name_is_path, match_word, needs_path }
    }
}

impl Term {
    fn negated(&self) -> bool {
        match self {
            Term::Text { negated, .. } | Term::Ext { negated, .. } => *negated,
        }
    }

    fn matches(&self, name: &[u8], path: Option<&[u8]>, name_is_path: bool, match_word: bool) -> bool {
        match self {
            Term::Text { target, sub, wild, .. } => {
                let subject = match target {
                    Target::Name => if name_is_path { path.unwrap_or(name) } else { name },
                    Target::Path => path.unwrap_or(name),
                    Target::ParentDir => {
                        let p = path.unwrap_or(name);
                        &p[..p.iter().rposition(|&b| b == b'/').unwrap_or(0)]
                    }
                };
                match (sub, wild) {
                    // Match Whole Word applies to substring terms; wildcard patterns match
                    // whole names by definition, so the toggle leaves them alone.
                    (Some(needle), _) => {
                        if match_word { contains_whole(subject, needle) } else { contains(subject, needle) }
                    }
                    (None, Some(pat)) => wild_match(pat, subject),
                    _ => false,
                }
            }
            Term::Ext { alts, .. } => {
                let Some(dot) = name.iter().rposition(|&b| b == b'.') else { return false };
                let ext = &name[dot + 1..];
                alts.iter().any(|(pat, is_wild)| {
                    if *is_wild { wild_match(pat, ext) } else { ext == pat }
                })
            }
        }
    }
}

/// A literal (or wildcard) text term.
fn text_term(negated: bool, target: Target, needle: &str) -> Term {
    let bytes = needle.as_bytes().to_vec();
    let wild = bytes.contains(&b'*') || bytes.contains(&b'?');
    Term::Text {
        negated,
        target,
        sub: (!wild).then(|| bytes.clone()),
        wild: wild.then_some(bytes),
    }
}

/// Substring search. Names are at most 255 bytes, so this stays fast next to rayon.
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Substring search where the match must be a whole word: the bytes around it, when any,
/// must not be alphanumeric or `_`.
fn contains_whole(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return false;
    }
    hay.windows(needle.len()).enumerate().any(|(i, w)| {
        w == needle
            && (i == 0 || !is_word_byte(hay[i - 1]))
            && (i + needle.len() == hay.len() || !is_word_byte(hay[i + needle.len()]))
    })
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Parses a `size:` value: `>10mb`, `<1gb`, `1kb..2gb` (either side may be empty for an
/// open range), or a bare number (exact). Returns `None` when malformed, so the caller can
/// fall back to a literal text term.
fn parse_size_value(v: &str) -> Option<SizeFilter> {
    if let Some(rest) = v.strip_prefix('>') {
        Some(SizeFilter { op: SizeOp::Gt, a: parse_size_number(rest)?, b: None })
    } else if let Some(rest) = v.strip_prefix('<') {
        Some(SizeFilter { op: SizeOp::Lt, a: parse_size_number(rest)?, b: None })
    } else if let Some((lo, hi)) = v.split_once("..") {
        if lo.is_empty() && hi.is_empty() {
            return None;
        }
        Some(SizeFilter {
            op: SizeOp::Range,
            a: if lo.is_empty() { 0 } else { parse_size_number(lo)? },
            b: if hi.is_empty() { None } else { Some(parse_size_number(hi)?) },
        })
    } else {
        Some(SizeFilter { op: SizeOp::Eq, a: parse_size_number(v)?, b: None })
    }
}

/// A size number: optional decimal and an optional 1024-based unit (b, kb, mb, gb, tb);
/// a bare number is bytes.
fn parse_size_number(s: &str) -> Option<u64> {
    let digits_end = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    let (num, unit) = s.split_at(digits_end);
    if num.is_empty() || num == "." || num.matches('.').count() > 1 {
        return None;
    }
    let mult: u64 = match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "kb" => 1024,
        "mb" => 1024 * 1024,
        "gb" => 1024 * 1024 * 1024,
        "tb" => 1024u64.pow(4),
        _ => return None,
    };
    let f: f64 = num.parse().ok()?;
    if !f.is_finite() || f < 0.0 {
        return None;
    }
    let bytes = f * mult as f64;
    if bytes > u64::MAX as f64 {
        return None;
    }
    Some(bytes as u64)
}

/// Parses a `dm:` value into inclusive local calendar-day bounds (`None` is unbounded).
/// `today` is the local calendar day at parse time, the reference for relative keywords.
/// Returns `None` when malformed, so the caller can fall back to a literal text term.
fn parse_date_value(v: &str, today: i64) -> Option<(Option<i64>, Option<i64>)> {
    if let Some(rest) = v.strip_prefix('>') {
        return Some((Some(parse_iso_day(rest)?), None));
    }
    if let Some(rest) = v.strip_prefix('<') {
        return Some((None, Some(parse_iso_day(rest)?)));
    }
    if let Some((lo, hi)) = v.split_once("..") {
        if lo.is_empty() && hi.is_empty() {
            return None;
        }
        return Some((
            if lo.is_empty() { None } else { Some(parse_iso_day(lo)?) },
            if hi.is_empty() { None } else { Some(parse_iso_day(hi)?) },
        ));
    }
    Some(match v {
        "today" => (Some(today), Some(today)),
        "yesterday" => (Some(today - 1), Some(today - 1)),
        // ISO weeks start Monday. 1970-01-01 was a Thursday; weekdays run 0=Sunday.
        "this-week" | "last-week" => {
            let since_monday = ((today + 4).rem_euclid(7) + 6) % 7;
            let monday = today - since_monday;
            if v == "this-week" { (Some(monday), Some(monday + 6)) } else { (Some(monday - 7), Some(monday - 1)) }
        }
        "this-month" | "last-month" => {
            let (y, m, _) = days_to_civil(today);
            let (py, pm) = if v == "this-month" {
                (y, m)
            } else if m == 1 {
                (y - 1, 12)
            } else {
                (y, m - 1)
            };
            let first = civil_days(py, pm, 1);
            (Some(first), Some(first + days_in_month(py, pm) - 1))
        }
        "this-year" | "last-year" => {
            let (y, _, _) = days_to_civil(today);
            let y = if v == "this-year" { y } else { y - 1 };
            (Some(civil_days(y, 1, 1)), Some(civil_days(y, 12, 31)))
        }
        // A bare ISO date is that calendar day.
        _ => {
            let d = parse_iso_day(v)?;
            (Some(d), Some(d))
        }
    })
}

/// A strict `YYYY-MM-DD` date as a calendar day number, or `None` when malformed or
/// impossible (month 13, February 30, …).
fn parse_iso_day(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    if !b[..4].iter().all(|c| c.is_ascii_digit())
        || !b[5..7].iter().all(|c| c.is_ascii_digit())
        || !b[8..10].iter().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let y: i64 = s[..4].parse().ok()?;
    let m: i64 = s[5..7].parse().ok()?;
    let d: i64 = s[8..10].parse().ok()?;
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    Some(civil_days(y, m, d))
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn civil_days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Inverse of [`civil_days`]: the (year, month, day) of a day number.
fn days_to_civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The local calendar day (days since 1970-01-01) a system time falls on in the process's
/// time zone.
fn local_civil_day(t: SystemTime) -> i64 {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(i64::MIN);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r only writes into the tm we pass.
    if unsafe { libc::localtime_r(&(secs as libc::time_t), &mut tm) }.is_null() {
        return civil_days(1970, 1, 1);
    }
    civil_days(tm.tm_year as i64 + 1900, tm.tm_mon as i64 + 1, tm.tm_mday as i64)
}

/// Splits on whitespace; `"..."` groups into one term (quotes are removed, an unterminated
/// quote runs to the end).
fn tokenize(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut started = false;
    for ch in query.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if !quoted && c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// `*` matches any run of bytes (including `/`), `?` exactly one. Two-pointer match with
/// backtracking to the last `*`.
fn wild_match(pat: &[u8], s: &[u8]) -> bool {
    let (mut p, mut at) = (0, 0);
    let mut star: Option<usize> = None;
    let mut star_at = 0;
    while at < s.len() {
        if p < pat.len() && (pat[p] == b'?' || pat[p] == s[at]) {
            p += 1;
            at += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star = Some(p);
            p += 1;
            star_at = at;
        } else if let Some(sp) = star {
            // Give the last `*` one more byte.
            p = sp + 1;
            star_at += 1;
            at = star_at;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parseq(query: &str) -> Query {
        Query::parse(query, false, false, false)
    }

    /// "Today" fixed to Friday 2024-03-15 (calendar day 19797), for date tests.
    fn parseq_at(query: &str) -> Query {
        Query::parse_at(query, false, false, false, 19797)
    }

    #[test]
    fn tokenizes_with_quotes() {
        assert_eq!(tokenize(r#"foo "bar baz" -q"#), ["foo", "bar baz", "-q"]);
        assert_eq!(tokenize("\"unterminated"), ["unterminated"]);
        assert_eq!(tokenize("  a\tb  "), ["a", "b"]);
        assert_eq!(tokenize("\"\""), [""]);
    }

    #[test]
    fn plain_and_negated() {
        let q = parseq("-foo bar");
        assert!(q.matches(b"xxbarxx", None));
        assert!(!q.matches(b"foobar", None)); // contains foo, which is excluded
        assert!(q.matches(b"barbaz", None)); // bar matches, foo absent
        assert!(!parseq("foo bar").matches(b"foo only", None));
        assert!(parseq("foo bar").matches(b"foo and bar", None));
    }

    #[test]
    fn quoted_phrase_is_one_term() {
        let q = parseq("\"foo bar\"");
        assert!(q.matches(b"a foo bar b", None));
        assert!(!q.matches(b"foo x bar", None));
    }

    #[test]
    fn wildcards() {
        // Like Everything, a wildcard pattern matches the whole name.
        let q = parseq("*.md");
        assert!(q.matches(b"notes.md", None));
        assert!(!q.matches(b"notes.txt", None));
        assert!(parseq("?ote").matches(b"note", None)); // ? matches one byte
        assert!(!parseq("?ote").matches(b"notes.md", None));
        // A plain term stays a substring search.
        assert!(parseq("notes").matches(b"my-notes.md", None));
    }

    #[test]
    fn ext_filter() {
        let q = parseq("ext:txt|md");
        assert!(q.matches(b"a.txt", None));
        assert!(q.matches(b"a.md", None));
        assert!(!q.matches(b"a.rs", None));
        assert!(!q.matches(b"noext", None));
        // Leading dots and wildcards in the value.
        assert!(parseq("ext:.txt").matches(b"a.txt", None));
        assert!(parseq("ext:mp3|?v").matches(b"a.gv", None));
        // Match Case compares raw bytes.
        let q = Query::parse("ext:TXT", true, false, false);
        assert!(q.matches(b"A.TXT", None));
        assert!(!q.matches(b"a.txt", None));
        // An empty filter falls back to a literal term.
        assert!(parseq("ext:").matches(b"myext:file", None));
    }

    #[test]
    fn path_and_parent_terms() {
        let q = parseq("music/ song");
        assert!(q.matches(b"song.mp3", Some(b"/home/x/music/a/song.mp3")));
        assert!(!q.matches(b"song", Some(b"/home/x/video/song")));

        let q = parseq("parent:/home/x/Music");
        assert!(q.matches(b"report 1.txt", Some(b"/home/x/music/a/report 1.txt")));
        assert!(q.matches(b"x", Some(b"/home/x/music/x"))); // a folder under Music
        assert!(!q.matches(b"report", Some(b"/home/x/video/report")));
        // Substring semantics, like Everything: a sibling that merely contains the needle
        // in its own path also matches.
        assert!(q.matches(b"report", Some(b"/home/x/musician/report")));

        // With a second term, the name must contain it too.
        let q = parseq("parent:/home/x/Music report");
        assert!(q.matches(b"report 1.txt", Some(b"/home/x/music/a/report 1.txt")));
        assert!(!q.matches(b"x", Some(b"/home/x/music/x")));
    }

    #[test]
    fn match_path_sends_names_to_the_path() {
        let q = Query::parse("gamma data", false, true, false);
        assert!(q.needs_path);
        assert!(q.matches(b"data.csv", Some(b"/home/x/gamma/data.csv")));
        assert!(!q.matches(b"data.csv", Some(b"/home/x/delta/data.csv")));
        // Filters are unaffected by the toggle.
        let q = Query::parse("ext:csv", false, true, false);
        assert!(!q.needs_path);
        assert!(q.matches(b"data.csv", None));
    }

    #[test]
    fn empty_query_and_needs_path() {
        assert!(parseq("").is_empty());
        assert!(parseq("   ").is_empty());
        assert!(!parseq("foo").needs_path);
        assert!(!parseq("ext:txt").needs_path);
        assert!(parseq("foo/").needs_path);
        assert!(parseq("parent:x").needs_path);
    }

    #[test]
    fn wildcard_matcher() {
        assert!(wild_match(b"", b""));
        assert!(wild_match(b"*", b"anything"));
        assert!(wild_match(b"a*c", b"abbbbc"));
        assert!(wild_match(b"a?*c", b"abbc"));
        assert!(wild_match(b"*a*a*", b"banana"));
        assert!(!wild_match(b"a*c", b"abd"));
        assert!(!wild_match(b"ab", b"a"));
        assert!(!wild_match(b"*ab", b"ba"));
    }

    #[test]
    fn size_filter() {
        let epoch = UNIX_EPOCH;
        let q = parseq("size:>1kb");
        assert!(q.needs_stats());
        assert!(q.matches_meta(2048, Some(epoch)));
        assert!(!q.matches_meta(1024, Some(epoch))); // > is strict
        let q = parseq("size:<1kb");
        assert!(!q.matches_meta(1024, Some(epoch)));
        assert!(q.matches_meta(1023, Some(epoch)));
        // Ranges are inclusive at both ends.
        let q = parseq("size:1kb..2kb");
        assert!(q.matches_meta(1024, Some(epoch)));
        assert!(q.matches_meta(2048, Some(epoch)));
        assert!(!q.matches_meta(2049, Some(epoch)));
        // Open ranges.
        assert!(parseq("size:..5kb").matches_meta(5120, Some(epoch)));
        assert!(parseq("size:5kb..").matches_meta(u64::MAX, Some(epoch)));
        // Units are 1024-based; decimals and exact sizes work.
        let q = parseq("size:>1.5mb");
        assert!(q.matches_meta((1.5 * 1024.0 * 1024.0) as u64 + 1, Some(epoch)));
        assert!(!q.matches_meta((1.5 * 1024.0 * 1024.0) as u64, Some(epoch)));
        assert!(parseq("size:10b").matches_meta(10, Some(epoch)));
        assert!(parseq("size:>1GB").matches_meta(1024 * 1024 * 1024 + 1, Some(epoch)));
        // Negation inverts the filter.
        let q = parseq("-size:>1kb");
        assert!(q.matches_meta(10, Some(epoch)));
        assert!(!q.matches_meta(2048, Some(epoch)));
        // Plain queries need no stats; size terms alone still match every name.
        assert!(!parseq("foo ext:txt").needs_stats());
        let q = parseq("size:>1kb");
        assert!(q.is_empty()); // no name constraint
        assert!(q.needs_stats());
        // A malformed value falls back to a literal text term.
        let q = parseq("size:abc");
        assert!(!q.needs_stats());
        assert!(q.matches(b"my size:abc file", None));
        assert!(!parseq("size:..").needs_stats());
        assert!(!parseq("size:>").needs_stats());
    }

    #[test]
    fn date_filter() {
        // today = Friday 2024-03-15 = day 19797. Windows are inclusive day ranges.
        let q = parseq_at("dm:today");
        assert!(q.needs_stats());
        assert!(q.matches_meta_day(0, Some(19797)));
        assert!(!q.matches_meta_day(0, Some(19796)));
        assert!(!q.matches_meta_day(0, Some(19798)));
        assert!(parseq_at("dm:yesterday").matches_meta_day(0, Some(19796)));
        // this-week: Mon 2024-03-11 (19793) .. Sun 2024-03-17 (19799).
        let q = parseq_at("dm:this-week");
        assert!(q.matches_meta_day(0, Some(19793)));
        assert!(q.matches_meta_day(0, Some(19799)));
        assert!(!q.matches_meta_day(0, Some(19792)));
        assert!(!q.matches_meta_day(0, Some(19800)));
        assert!(parseq_at("dm:last-week").matches_meta_day(0, Some(19786)));
        assert!(parseq_at("dm:last-week").matches_meta_day(0, Some(19792)));
        // this-month: March 2024 = 19783 .. 19813; last-month: February = 19754 .. 19782.
        let q = parseq_at("dm:this-month");
        assert!(q.matches_meta_day(0, Some(19783)));
        assert!(q.matches_meta_day(0, Some(19813)));
        assert!(!q.matches_meta_day(0, Some(19814)));
        let q = parseq_at("dm:last-month");
        assert!(q.matches_meta_day(0, Some(19754)));
        assert!(q.matches_meta_day(0, Some(19782)));
        assert!(!q.matches_meta_day(0, Some(19783)));
        // this-year: 2024 (leap) = 19723 .. 20088; last-year: 2023 = 19358 .. 19722.
        let q = parseq_at("dm:this-year");
        assert!(q.matches_meta_day(0, Some(19723)));
        assert!(q.matches_meta_day(0, Some(20088)));
        assert!(!q.matches_meta_day(0, Some(20089)));
        let q = parseq_at("dm:last-year");
        assert!(q.matches_meta_day(0, Some(19358)));
        assert!(q.matches_meta_day(0, Some(19722)));
        assert!(!q.matches_meta_day(0, Some(19723)));
        // Comparisons and ranges over ISO dates.
        let q = parseq_at("dm:>2024-01-01");
        assert!(q.matches_meta_day(0, Some(19723)));
        assert!(!q.matches_meta_day(0, Some(19722)));
        assert!(q.matches_meta_day(0, Some(999_999)));
        let q = parseq_at("dm:<2024-01-01");
        // Date bounds are inclusive calendar days: <D matches up to and including D.
        assert!(q.matches_meta_day(0, Some(19723)));
        assert!(!q.matches_meta_day(0, Some(19724)));
        let q = parseq_at("dm:2024-01-01..2024-03-01");
        assert!(q.matches_meta_day(0, Some(19723)));
        assert!(q.matches_meta_day(0, Some(19783))); // 2024-03-01, the inclusive end
        assert!(!q.matches_meta_day(0, Some(19784)));
        // Open ranges and a bare ISO date (that day only).
        assert!(parseq_at("dm:..2024-01-01").matches_meta_day(0, Some(1)));
        assert!(!parseq_at("dm:..2024-01-01").matches_meta_day(0, Some(19724)));
        assert!(parseq_at("dm:2024-01-01..").matches_meta_day(0, Some(999_999)));
        let q = parseq_at("dm:2024-03-15");
        assert!(q.matches_meta_day(0, Some(19797)));
        assert!(!q.matches_meta_day(0, Some(19796)));
        // Negation and unknown mtime.
        let q = parseq_at("-dm:today");
        assert!(q.matches_meta_day(0, Some(19796)));
        assert!(!q.matches_meta_day(0, Some(19797)));
        assert!(!parseq_at("dm:today").matches_meta(0, None)); // unknown mtime fails dm:
        assert!(parseq_at("-dm:today").matches_meta(0, None));
        // Malformed values fall back to literal text terms.
        for bad in ["dm:notaday", "dm:2024-13-01", "dm:2024-02-30", "dm:24-03-15", "dm:"] {
            let q = parseq_at(bad);
            assert!(!q.needs_stats(), "{bad} should fall back");
        }
        assert!(parseq_at("dm:notaday").matches(b"a dm:notaday file", None));
        // Size and date terms AND together.
        let q = parseq_at("dm:today size:>1kb");
        assert!(q.matches_meta_day(2048, Some(19797))); // both pass
        assert!(!q.matches_meta_day(10, Some(19797))); // size fails
        assert!(!q.matches_meta_day(2048, Some(19796))); // date fails
    }

    #[test]
    fn whole_word() {
        let q = Query::parse("cat", false, false, true);
        assert!(q.matches(b"cat", None)); // the whole name
        assert!(q.matches(b"the cat.mat", None)); // bounded by space and '.'
        assert!(q.matches(b"cat and dog", None));
        assert!(q.matches(b"-cat", None)); // '-' is not a word byte
        assert!(!q.matches(b"concatenate", None));
        assert!(!q.matches(b"catalog", None));
        assert!(!q.matches(b"scat", None));
        assert!(!q.matches(b"_cat", None)); // '_' is a word byte
        assert!(!q.matches(b"cat_dog", None));
        // Off (the default) keeps substring behaviour.
        assert!(parseq("cat").matches(b"concatenate", None));
        // Wildcard patterns match whole names anyway; the toggle leaves them alone.
        let q = Query::parse("*.rs", false, false, true);
        assert!(q.matches(b"main.rs", None));
        // Whole word applies to path terms too (Match Path sends names to the path).
        let q = Query::parse("cat", false, true, true);
        assert!(q.matches(b"cat.txt", Some(b"/x/cat.txt")));
        assert!(!q.matches(b"cat.txt", Some(b"/x/scat.txt")));
    }

    #[test]
    fn civil_date_helpers() {
        assert_eq!(civil_days(1970, 1, 1), 0);
        assert_eq!(civil_days(1970, 1, 2), 1);
        assert_eq!(civil_days(1969, 12, 31), -1);
        // 2024-03-15 was a Friday; day 19797 per the date tests.
        assert_eq!(civil_days(2024, 3, 15), 19797);
        for z in [-719_468, -1, 0, 1, 19797, 19_797 * 365, 100_000] {
            let (y, m, d) = days_to_civil(z);
            assert_eq!(civil_days(y, m, d), z, "round trip for {z}");
            assert!((1..=12).contains(&m));
            assert!(d >= 1 && d <= days_in_month(y, m));
        }
        assert_eq!(days_in_month(2024, 2), 29); // leap: divisible by 4, not a century
        assert_eq!(days_in_month(2023, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29); // century leap year
        assert_eq!(days_in_month(1900, 2), 28); // century, not divisible by 400
        assert_eq!(days_in_month(2024, 4), 30);
        assert_eq!(days_in_month(2024, 12), 31);
        assert_eq!(parse_iso_day("2024-02-29"), Some(civil_days(2024, 2, 29)));
        assert_eq!(parse_iso_day("2023-02-29"), None);
        assert_eq!(parse_iso_day("2024-04-31"), None);
        assert_eq!(parse_iso_day("2024-3-15"), None);
        assert_eq!(parse_iso_day("2024-03-150"), None);
    }
}
