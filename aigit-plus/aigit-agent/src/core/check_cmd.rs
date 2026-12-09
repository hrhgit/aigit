//! Shell command parsing for Signal 3 (verification commands).
//!
//! Determines whether a shell command's exit status indicates that a
//! verification command (test/build/lint) ran to completion in the foreground
//! and passed. Respects single/double quotes and backslash escapes so quoted
//! semicolons (`echo "a; cargo test"`) and backgrounded commands
//! (`cargo test &`) are never mistaken for foreground verification (M-18).

/// Command-line prefixes that verify: build, test, type check.
const CHECKS: &str = "
    cargo test, cargo check, cargo build, cargo clippy, cargo nextest, pytest,
    python -m pytest, python3 -m pytest, tox, npm test, npm run test, npm run build,
    npm run typecheck, npm run check, yarn test, yarn build, pnpm test, pnpm build, bun test,
    tsc, npx tsc, jest, npx jest, vitest, npx vitest, go test, go build, go vet, make test,
    make check, mvn test, mvn verify, gradle test, ./gradlew test, ./gradlew build,
    dotnet test, dotnet build, mypy, pyright, ctest";

/// Words that may come before the command itself.
fn is_wrapper(word: &str) -> bool {
    matches!(word, "env" | "time" | "nice" | "command" | "exec")
        || (word.contains('=') && !word.starts_with('-') && !word.starts_with('='))
}

/// Does this command line verify, with its exit status telling whether the
/// verification passed? Only the last non-empty command (outside quotes, after
/// `;`, newline, or `&`) counts; a command ending in a standalone background
/// `&`, or containing unquoted `||` / pipe `|` on the check segment, does not.
pub fn is_check(command: &str, extra: &[String]) -> bool {
    is_check_lazy(command, || extra)
}

/// Same as [`is_check`], evaluating `extra` lazily only when built-in `CHECKS`
/// do not match (M-21).
pub fn is_check_lazy<'a>(command: &str, extra: impl FnOnce() -> &'a [String]) -> bool {
    let Some(tail) = last_foreground_statement(command) else {
        return false;
    };
    if has_unquoted_or(tail) {
        return false;
    }
    let candidates: Vec<Vec<&str>> = split_unquoted_and(tail)
        .into_iter()
        .filter(|seg| !has_unquoted_pipe(seg))
        .map(command_words)
        .filter(|words| !words.is_empty())
        .collect();
    if candidates.is_empty() {
        return false;
    }
    let matches_prefix = |words: &[&str], prefix: &str| {
        let mut pi = prefix.split_whitespace();
        let mut wi = words.iter();
        let mut any = false;
        for p in &mut pi {
            any = true;
            if wi.next() != Some(&p) {
                return false;
            }
        }
        any
    };
    if candidates
        .iter()
        .any(|words| CHECKS.split(',').any(|p| matches_prefix(words, p)))
    {
        return true;
    }
    let extra = extra();
    !extra.is_empty()
        && candidates
            .iter()
            .any(|words| extra.iter().any(|p| matches_prefix(words, p)))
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
        for cmd in [
            "cargo test",
            "RUST_LOG=debug cargo test --workspace",
            "cd sub && cargo test 2>&1",
            "cargo test &>/tmp/out.log",
            "cargo test 2>&1 && echo done",
            "echo 'foo || bar' && cargo clippy",
            "cargo test -- --nocapture; cargo check",
            "timeout 60 cargo test",
            "timeout 60 env VAR=1 cargo test",
            "timeout -s KILL 60 cargo test",
            "env FOO=1 timeout --signal=KILL 30 cargo check",
        ] {
            assert!(is_check(cmd, &[]), "expected check: {cmd}");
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
            assert!(!is_check(cmd, &[]), "must NOT be check: {cmd}");
        }
    }

    #[test]
    fn lazy_extra_only_evaluated_when_builtin_misses() {
        let mut called = false;
        assert!(is_check_lazy("cargo test", || {
            called = true;
            &[]
        }));
        assert!(!called, "built-in match must not evaluate extra");

        let extra = vec!["./run-checks".to_string()];
        assert!(is_check_lazy("./run-checks --fast", || {
            called = true;
            &extra
        }));
        assert!(called);
    }
}
