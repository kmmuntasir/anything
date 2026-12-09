//! Everything-style query language: whitespace-separated terms with quotes, `-` negation,
//! `*`/`?` wildcards and `ext:`/`parent:` filters, matched against the name index.
//!
//! A term containing `/` is matched against the full path; `parent:` is matched against the
//! path of the containing folder; `ext:` against the name's extension. Everything is AND-ed;
//! negated terms must not match. Needles are lowercased at parse time when the search is
//! case-insensitive, so they compare against the index's lowercased names.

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

/// A parsed query. `needs_path` says whether matching requires the entry's full path.
pub struct Query {
    terms: Vec<Term>,
    /// Match Path toggle: plain name terms are matched against the full path.
    name_is_path: bool,
    pub needs_path: bool,
}

impl Query {
    /// True when the query has no terms (matches everything).
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Whether `name` (and `path`, when [`needs_path`](Self::needs_path)) matches.
    pub fn matches(&self, name: &[u8], path: Option<&[u8]>) -> bool {
        self.terms.iter().all(|t| t.matches(name, path, self.name_is_path) != t.negated())
    }

    pub fn parse(query: &str, match_case: bool, match_path: bool) -> Query {
        let mut terms = Vec::new();
        for token in tokenize(query) {
            // Case-insensitive searches compare lowercased needles against lowercased names.
            let token = if match_case { token } else { token.to_lowercase() };
            let (negated, token) = match token.strip_prefix('-') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, token.as_str()),
            };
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
        Query { terms, name_is_path, needs_path }
    }
}

impl Term {
    fn negated(&self) -> bool {
        match self {
            Term::Text { negated, .. } | Term::Ext { negated, .. } => *negated,
        }
    }

    fn matches(&self, name: &[u8], path: Option<&[u8]>, name_is_path: bool) -> bool {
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
                    (Some(needle), _) => contains(subject, needle),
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
        Query::parse(query, false, false)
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
        let q = Query::parse("ext:TXT", true, false);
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
        let q = Query::parse("gamma data", false, true);
        assert!(q.needs_path);
        assert!(q.matches(b"data.csv", Some(b"/home/x/gamma/data.csv")));
        assert!(!q.matches(b"data.csv", Some(b"/home/x/delta/data.csv")));
        // Filters are unaffected by the toggle.
        let q = Query::parse("ext:csv", false, true);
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
}
