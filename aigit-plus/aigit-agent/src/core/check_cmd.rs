//! Shell command parsing for Signal 3 (verification commands).
//!
//! Determines whether a shell command's exit status indicates that a
//! verification command (test/build/lint) ran to completion in the foreground
//! and passed. Respects single/double quotes and backslash escapes so quoted
//! semicolons (`echo "a; cargo test"`) and backgrounded commands
//! (`cargo test &`) are never mistaken for foreground verification (M-18).

/// Command-line prefixes that verify: build, test, type check.
const CHECKS: &[&str] = &[
    "cargo test",
    "cargo check",
    "cargo build",
    "cargo clippy",
    "cargo nextest",
    "pytest",
    "python -m pytest",
    "python3 -m pytest",
    "tox",
    "npm test",
    "npm run test",
    "npm run build",
    "npm run typecheck",
    "npm run check",
    "yarn test",
    "yarn build",
    "pnpm test",
    "pnpm build",
    "bun test",
    "tsc",
    "npx tsc",
    "jest",
    "npx jest",
    "vitest",
    "npx vitest",
    "go test",
    "go build",
    "go vet",
    "make test",
    "make check",
    "mvn test",
    "mvn verify",
    "gradle test",
    "./gradlew test",
    "./gradlew build",
    "dotnet test",
    "dotnet build",
    "mypy",
    "pyright",
    "ctest",
];

/// Words that may come before the command itself.
fn is_wrapper(word: &str) -> bool {
    matches!(word, "env" | "time" | "nice" | "command" | "exec")
        || (word.contains('=') && !word.starts_with('-') && !word.starts_with('='))
}

/// Return the matching verification prefix when this command line verifies and
/// its exit status tells whether verification passed. Only the last non-empty
/// foreground statement (outside quotes, after `;`, newline, or `&`) counts; a
/// command ending in a standalone background `&`, or containing unquoted `||`
/// or pipe `|` on the check segment, does not. For `&&` chains, returns the
/// last matching check segment (the one that determines the exit status).
pub fn is_check<'a>(command: &str, extra: &'a [String]) -> Option<&'a str> {
    is_check_lazy(command, || extra)
}

/// Same as [`is_check`], evaluating `extra` lazily only when built-in `CHECKS`
/// do not match (M-21).
pub fn is_check_lazy<'a>(command: &str, extra: impl FnOnce() -> &'a [String]) -> Option<&'a str> {
    let tail = last_foreground_statement(command)?;
    if has_unquoted_or(tail) {
        return None;
    }
    let candidates: Vec<Vec<&str>> = split_unquoted_and(tail)
        .into_iter()
        .filter(|seg| !has_unquoted_pipe(seg))
        .map(command_words)
        .filter(|words| !words.is_empty())
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let mut extra_fn = Some(extra);
    let mut extra_slice: Option<&'a [String]> = None;
    for words in candidates.iter().rev() {
        if let Some(matched) = match_prefix_list(words, CHECKS.iter().copied()) {
            return Some(matched);
        }
        let configured = *extra_slice.get_or_insert_with(|| extra_fn.take().map_or(&[], |f| f()));
        if !configured.is_empty()
            && let Some(matched) = match_prefix_list(words, configured.iter().map(|s| s.trim()))
        {
            return Some(matched);
        }
    }
    None
}

fn match_prefix_words(words: &[&str], prefix: &str) -> Option<usize> {
    let mut wi = words.iter();
    let mut count = 0usize;
    for p in prefix.split_whitespace() {
        if wi.next() != Some(&p) {
            return None;
        }
        count += 1;
    }
    (count > 0).then_some(count)
}

fn match_prefix_list<'a>(
    words: &[&str],
    prefixes: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let mut best: Option<(&'a str, usize)> = None;
    for prefix in prefixes {
        if let Some(len) = match_prefix_words(words, prefix)
            && best.is_none_or(|(_, best_len)| len > best_len)
        {
            best = Some((prefix, len));
        }
    }
    best.map(|(prefix, _)| prefix)
}

/// Extract the last non-empty shell statement outside quotes/escapes. Returns
/// `None` if that statement is terminated by a standalone background `&`
/// (distinguishing `&&`, `>&`, `<&`, and `&>`).
fn last_foreground_statement(command: &str) -> Option<&str> {
    let b = command.as_bytes();
    let mut start = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut last: Option<(&str, bool)> = None;
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_single {
            if c == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\\' => escaped = true,
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b';' | b'\n' => {
                let seg = command[start..i].trim();
                if !seg.is_empty() {
                    last = Some((seg, false));
                }
                start = i + 1;
            }
            b'&' => {
                let prev = i.checked_sub(1).map(|p| b[p]);
                let next = b.get(i + 1).copied();
                if next == Some(b'&') {
                    // Logical AND (`&&`): keep inside current statement.
                    i += 2;
                    continue;
                }
                let is_redir = matches!(prev, Some(b'>' | b'<')) || next == Some(b'>');
                if !is_redir {
                    let seg = command[start..i].trim();
                    if !seg.is_empty() {
                        last = Some((seg, true));
                    }
                    start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let tail = command[start..].trim();
    if !tail.is_empty() {
        last = Some((tail, false));
    }
    match last {
        Some((stmt, false)) => Some(stmt),
        _ => None,
    }
}

fn has_unquoted_or(s: &str) -> bool {
    let b = s.as_bytes();
    let (mut single, mut double, mut esc) = (false, false, false);
    let mut i = 0;
    while i < b.len() {
        if esc {
            esc = false;
            i += 1;
            continue;
        }
        match b[i] {
            b'\\' if !single => esc = true,
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b'|' if !single && !double && b.get(i + 1) == Some(&b'|') => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

fn has_unquoted_pipe(s: &str) -> bool {
    let b = s.as_bytes();
    let (mut single, mut double, mut esc) = (false, false, false);
    let mut i = 0;
    while i < b.len() {
        if esc {
            esc = false;
            i += 1;
            continue;
        }
        match b[i] {
            b'\\' if !single => esc = true,
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b'|' if !single && !double => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

fn split_unquoted_and(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let (mut single, mut double, mut esc) = (false, false, false);
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        if esc {
            esc = false;
            i += 1;
            continue;
        }
        match b[i] {
            b'\\' if !single => esc = true,
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b'&' if !single && !double && b.get(i + 1) == Some(&b'&') => {
                parts.push(&s[start..i]);
                i += 2;
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&s[start..]);
    parts
}

fn command_words(segment: &str) -> Vec<&str> {
    let mut words: Vec<&str> = segment.split_whitespace().collect();
    loop {
        if words.first().is_some_and(|w| is_wrapper(w)) {
            words.remove(0);
        } else if words.first() == Some(&"timeout") {
            words.remove(0);
            while words.first().is_some_and(|w| w.starts_with('-')) {
                let flag = words.remove(0);
                if matches!(flag, "-s" | "-k" | "--signal" | "--kill-after") && !words.is_empty() {
                    words.remove(0);
                }
            }
            if !words.is_empty() {
                words.remove(0);
            }
        } else {
            break;
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_foreground_checks_and_redirections() {
        for (cmd, expected) in [
            ("cargo test", "cargo test"),
            ("RUST_LOG=debug cargo test --workspace", "cargo test"),
            ("cd sub && cargo test 2>&1", "cargo test"),
            ("cargo test &>/tmp/out.log", "cargo test"),
            ("cargo test 2>&1 && echo done", "cargo test"),
            ("echo 'foo || bar' && cargo clippy", "cargo clippy"),
            ("cargo test -- --nocapture; cargo check", "cargo check"),
            ("timeout 60 cargo test", "cargo test"),
            ("timeout 60 env VAR=1 cargo test", "cargo test"),
            ("timeout -s KILL 60 cargo test", "cargo test"),
            (
                "env FOO=1 timeout --signal=KILL 30 cargo check",
                "cargo check",
            ),
            ("cargo fmt && cargo test", "cargo test"),
            ("cargo clippy && cargo test", "cargo test"),
            ("cargo test && cargo clippy && echo ok", "cargo clippy"),
        ] {
            assert_eq!(
                is_check(cmd, &[]),
                Some(expected),
                "expected check {expected:?} for: {cmd}"
            );
        }
    }

    #[test]
    fn rejects_background_amp_quoted_semicolon_pipes_and_or() {
        for cmd in [
            "cargo test &",
            "cargo test >/dev/null 2>&1 &",
            "cd . && cargo test &",
            "cargo test & ",
            "echo \"a; cargo test\"",
            "echo 'a; cargo test'",
            "echo a\\; cargo test",
            "cargo test 2>&1 | tail -20",
            "cargo test || true",
            "cargo test; echo after",
            "cargo test && echo ok &",
        ] {
            assert_eq!(is_check(cmd, &[]), None, "must NOT be check: {cmd}");
        }
    }

    #[test]
    fn lazy_extra_only_evaluated_when_builtin_misses() {
        let mut called = false;
        assert_eq!(
            is_check_lazy("cargo test", || {
                called = true;
                &[]
            }),
            Some("cargo test")
        );
        assert!(!called, "built-in match must not evaluate extra");

        let extra = vec!["./run-checks".to_string(), "./run-checks lint".to_string()];
        assert_eq!(
            is_check_lazy("./run-checks --fast", || {
                called = true;
                &extra
            }),
            Some("./run-checks")
        );
        assert!(called);
        assert_eq!(
            is_check("cargo test && ./run-checks lint --strict", &extra),
            Some("./run-checks lint")
        );
    }
}
