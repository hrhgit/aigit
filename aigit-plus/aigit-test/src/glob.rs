//! Path glob matching for block dependencies (`aigit-test.block.<name>.paths`)
//! and global files (`aigit-test.global`).
//!
//! Supported syntax on `/`-separated repository-relative paths:
//! - `*`: matches any sequence of characters within one path segment (no `/`).
//! - `?`: matches any single character except `/`.
//! - `**`: matches zero or more path segments (trailing `/**` requires at least one segment).
//! - `[abc]`, `[a-z]`, `[!abc]` / `[^abc]`: character classes within a segment.
//! - Trailing `/`: treated as `/**` (everything inside that directory).
//! - Plain path without wildcards: matches exact file or any file under that directory prefix.

/// Check whether `path` (repository-relative, `/`-separated) matches `pattern`.
pub fn matches(pattern: &str, path: &str) -> bool {
    let path = path.replace('\\', "/");
    let path = path.trim_start_matches("./").trim_start_matches('/');
    let raw = pattern.trim().replace('\\', "/");
    let raw = raw.trim_start_matches("./").trim_start_matches('/');
    let raw = match raw.strip_suffix('/') {
        Some("") => return false,
        Some(dir) => format!("{dir}/**"),
        None => raw.to_string(),
    };
    if path.is_empty() || raw.is_empty() {
        return false;
    }
    if raw == "**" {
        return true;
    }
    if !raw.contains(['*', '?', '[']) {
        return path == raw
            || (path.starts_with(&raw) && path.as_bytes().get(raw.len()) == Some(&b'/'));
    }
    let mut segs: Vec<&str> = raw.split('/').collect();
    // A trailing `/**` must consume at least one segment, so `a/**` does not
    // match the file `a`: it is read as `a/*/**`.
    if raw.ends_with("/**") {
        segs.insert(segs.len() - 1, "*");
    }
    let path: Vec<&str> = path.split('/').collect();
    wild(&segs, &path, |p| *p == "**", |p, s| match_segment(p, s))
}

/// Check whether `path` matches any pattern in `patterns`.
pub fn matches_any(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|p| matches(p, path))
}

/// Wildcard matching over any sequence: `star` items match any run of
/// elements, every other item exactly one element it accepts. Greedy, going
/// back only to the last star: linear in practice, `O(p·s)` at worst.
fn wild<P, S>(p: &[P], s: &[S], star: impl Fn(&P) -> bool, one: impl Fn(&P, &S) -> bool) -> bool {
    let (mut pi, mut si, mut back) = (0, 0, None);
    while si < s.len() {
        if pi < p.len() && star(&p[pi]) {
            back = Some((pi + 1, si));
            pi += 1;
        } else if pi < p.len() && one(&p[pi], &s[si]) {
            pi += 1;
            si += 1;
        } else if let Some((bp, bs)) = back {
            back = Some((bp, bs + 1));
            (pi, si) = (bp, bs + 1);
        } else {
            return false;
        }
    }
    p[pi..].iter().all(star)
}

/// Match one path segment against a segment pattern (`*`, `?`, `[...]`, `\`).
fn match_segment(pat: &str, seg: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let mut tokens = Vec::with_capacity(p.len());
    let mut i = 0;
    while i < p.len() {
        let (token, len) = match p[i] {
            '*' => (Token::Star, 1),
            '?' => (Token::Any, 1),
            '\\' if i + 1 < p.len() => (Token::Literal(p[i + 1]), 2),
            '[' => parse_class(&p[i..]).unwrap_or((Token::Literal('['), 1)),
            c => (Token::Literal(c), 1),
        };
        tokens.push(token);
        i += len;
    }
    let s: Vec<char> = seg.chars().collect();
    wild(
        &tokens,
        &s,
        |t| matches!(t, Token::Star),
        Token::matches_char,
    )
}

enum Token {
    Star,
    Any,
    Literal(char),
    Class {
        negate: bool,
        ranges: Vec<(char, char)>,
    },
}

impl Token {
    fn matches_char(&self, c: &char) -> bool {
        match self {
            Token::Star | Token::Any => true,
            Token::Literal(expected) => expected == c,
            Token::Class { negate, ranges } => {
                negate ^ ranges.iter().any(|(lo, hi)| (lo..=hi).contains(&c))
            }
        }
    }
}

/// A class at the start of `p` (which starts with `[`), and how many
/// characters it takes. `None`: never closed, so the `[` is a plain one.
fn parse_class(p: &[char]) -> Option<(Token, usize)> {
    let negate = matches!(p.get(1), Some('!' | '^'));
    let first = 1 + usize::from(negate);
    let mut ranges = Vec::new();
    let mut i = first;
    while i < p.len() {
        if p[i] == ']' && i > first {
            return Some((Token::Class { negate, ranges }, i + 1));
        }
        let lo = p[i];
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let hi = p[i + 2];
            ranges.push((lo.min(hi), lo.max(hi)));
            i += 3;
        } else {
            ranges.push((lo, lo));
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_and_globstar_matching() {
        assert!(matches("Cargo.lock", "Cargo.lock"));
        assert!(!matches("Cargo.lock", "sub/Cargo.lock"));
        assert!(matches("crates/core", "crates/core/src/lib.rs"));
        assert!(!matches("crates/core", "crates/core2/src/lib.rs"));
        assert!(matches("crates/core/", "crates/core/src/lib.rs"));
        assert!(!matches("crates/core/", "crates/core"));
        assert!(matches("crates/core/**", "crates/core/a/b.rs"));
        assert!(!matches("crates/core/**", "crates/core"));
        assert!(matches("**/*.rs", "lib.rs"));
        assert!(matches("**/*.rs", "a/b/lib.rs"));
        assert!(matches("a/**/b.txt", "a/b.txt"));
        assert!(matches("a/**/b.txt", "a/x/y/b.txt"));
        assert!(!matches("src/*.rs", "src/sub/a.rs"));
        assert!(matches("src/*.rs", "src/a.rs"));
        assert!(matches("file-[0-9]?.txt", "file-3a.txt"));
        assert!(!matches("file-[!0-9].txt", "file-3.txt"));
        assert!(matches("file-[!0-9].txt", "file-a.txt"));
        assert!(matches("**", "anything/at/all"));
    }
}
