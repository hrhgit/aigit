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
    let path = normalize_path(path);
    if path.is_empty() {
        return false;
    }
    let raw = normalize_pattern(pattern);
    if raw.is_empty() {
        return false;
    }
    if raw == "**" {
        return true;
    }
    if !has_wildcards(&raw) {
        return path == raw
            || (path.len() > raw.len()
                && path.starts_with(&raw)
                && path.as_bytes()[raw.len()] == b'/');
    }

    let trailing_globstar = raw.ends_with("/**");
    let p_segs: Vec<&str> = raw.split('/').collect();
    let s_segs: Vec<&str> = path.split('/').collect();
    match_segments(&p_segs, &s_segs, trailing_globstar)
}

/// Check whether `path` matches any pattern in `patterns`.
pub fn matches_any(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|p| matches(p, path))
}

fn normalize_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    p.trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn normalize_pattern(pattern: &str) -> String {
    let p = pattern.trim().replace('\\', "/");
    let p = p.trim_start_matches("./").trim_start_matches('/');
    if let Some(dir) = p.strip_suffix('/') {
        if dir.is_empty() {
            return String::new();
        }
        format!("{dir}/**")
    } else {
        p.to_string()
    }
}

fn has_wildcards(pat: &str) -> bool {
    pat.contains(['*', '?', '['])
}

/// Dynamic-programming matcher over `/`-separated segments.
fn match_segments(p_segs: &[&str], s_segs: &[&str], trailing_globstar: bool) -> bool {
    let pn = p_segs.len();
    let sn = s_segs.len();
    let mut dp = vec![vec![false; sn + 1]; pn + 1];
    dp[pn][sn] = true;

    for pi in (0..pn).rev() {
        let is_trailing_star = trailing_globstar && pi + 1 == pn;
        if p_segs[pi] == "**" {
            // Trailing `/**` must consume at least one path segment so `a/**` doesn't match file `a`.
            dp[pi][sn] = if is_trailing_star {
                false
            } else {
                dp[pi + 1][sn]
            };
            for si in (0..sn).rev() {
                dp[pi][si] = if is_trailing_star {
                    dp[pi + 1][si + 1] || dp[pi][si + 1]
                } else {
                    dp[pi + 1][si] || dp[pi][si + 1]
                };
            }
        } else {
            for si in (0..sn).rev() {
                if match_segment(p_segs[pi], s_segs[si]) {
                    dp[pi][si] = dp[pi + 1][si + 1];
                }
            }
        }
    }
    dp[0][0]
}

/// Match one path segment against a segment pattern (`*`, `?`, `[...]`, `\`).
fn match_segment(pat: &str, seg: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let s: Vec<char> = seg.chars().collect();
    let (pn, sn) = (p.len(), s.len());

    // Pre-parse tokens for `*`, `?`, `[...]` and `\x`.
    let mut tokens: Vec<Token> = Vec::with_capacity(pn);
    let mut i = 0;
    while i < pn {
        match p[i] {
            '*' => {
                if !matches!(tokens.last(), Some(Token::Star)) {
                    tokens.push(Token::Star);
                }
                i += 1;
            }
            '?' => {
                tokens.push(Token::Any);
                i += 1;
            }
            '\\' if i + 1 < pn => {
                tokens.push(Token::Literal(p[i + 1]));
                i += 2;
            }
            '[' => {
                if let Some((tok, next)) = parse_class(&p, i) {
                    tokens.push(tok);
                    i = next;
                } else {
                    tokens.push(Token::Literal('['));
                    i += 1;
                }
            }
            c => {
                tokens.push(Token::Literal(c));
                i += 1;
            }
        }
    }

    let tn = tokens.len();
    let mut prev = vec![false; sn + 1];
    let mut curr = vec![false; sn + 1];
    prev[sn] = true;

    for ti in (0..tn).rev() {
        curr.fill(false);
        match &tokens[ti] {
            Token::Star => {
                curr[sn] = prev[sn];
                for si in (0..sn).rev() {
                    curr[si] = prev[si] || curr[si + 1];
                }
            }
            tok => {
                for si in (0..sn).rev() {
                    if tok.matches_char(s[si]) {
                        curr[si] = prev[si + 1];
                    }
                }
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[0]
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
    fn matches_char(&self, c: char) -> bool {
        match self {
            Token::Star => true,
            Token::Any => true,
            Token::Literal(expected) => *expected == c,
            Token::Class { negate, ranges } => {
                let hit = ranges.iter().any(|(lo, hi)| c >= *lo && c <= *hi);
                if *negate { !hit } else { hit }
            }
        }
    }
}

fn parse_class(p: &[char], start: usize) -> Option<(Token, usize)> {
    let mut i = start + 1;
    if i >= p.len() {
        return None;
    }
    let negate = matches!(p[i], '!' | '^');
    if negate {
        i += 1;
    }
    let mut ranges = Vec::new();
    let first = i;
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
