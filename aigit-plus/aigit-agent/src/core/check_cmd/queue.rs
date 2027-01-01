//! Inserting a prefix needs stronger evidence than recognizing a completed
//! check. Accept one foreground command and copy the original shell bytes.

use super::{QUEUED_CHECKS, Scanner, Tok, match_prefix_list};

/// Only delegate the whole tool's hold if `aigit run` owns all the work. Shell setup
/// can precede it, but its arguments never tell us which directory to hold.
pub(in crate::core) fn holds_itself(command: &str) -> bool {
    if !command.contains("aigit") {
        return false;
    }
    let mut found = false;
    let parsed = super::scan_statements(command, |statement| {
        for segment in super::parse_and_segments(&statement)? {
            let words = super::unwrap_segment(&segment, true)?;
            if super::scope::holds_itself(&words) {
                found = true;
            } else if !super::scope::changes_context(&words) {
                return None;
            }
        }
        Some(())
    });
    parsed.is_some() && found
}

pub(in crate::core) fn queued_command(source: &str) -> Option<String> {
    if source.contains(['\n', '\r', '\0', '`']) || source.contains("$(") || source.contains("${") {
        return None;
    }
    let mut scanner = Scanner {
        src: source,
        b: source.as_bytes(),
        i: 0,
    };
    let mut start = None;
    let mut env = false;
    let mut words = Vec::new();
    // Scheduling a command does not make it a landing trigger.
    let prefixes = QUEUED_CHECKS.split(',').map(str::trim).chain([
        "cargo nextest run",
        "cargo-nextest nextest run",
        "lake build",
    ]);
    while scanner.skip_ws(false) {
        let offset = scanner.i;
        if source.as_bytes()[offset] == b'#' {
            return None;
        }
        let Tok::Word(word) = scanner.next_token()? else {
            return None;
        };
        if start.is_none() {
            if word.is_env_assign {
                let (name, _) = word.text.split_once('=')?;
                // Unlike shell assignments, env's arguments can split and
                // supply a different program before the apparent command.
                if changes_execution(name) || (env && word.text.contains(['$', '*', '?', '['])) {
                    return None;
                }
                continue;
            }
            if !env && word.text == "env" && !word.any_quoted {
                env = true;
                continue;
            }
            if !prefixes
                .clone()
                .any(|p| p.split_whitespace().next() == Some(word.text.as_str()))
            {
                return None;
            }
            start = Some(offset);
        }
        words.push(word.text);
    }
    let start = start?;
    let args: Vec<_> = words.iter().map(String::as_str).collect();
    if args
        .iter()
        .any(|s| matches!(*s, "--help" | "-h" | "--version" | "-V"))
    {
        return None;
    }
    match_prefix_list(&args, prefixes)?;
    let (prefix, command) = source.split_at(start);
    Some(format!("{prefix}aigit run -- {command}"))
}

/// The command that `source` gives to `aigit run` for this same directory, in
/// its original shell bytes. Anything else is returned as it is.
pub(in crate::core) fn without_run(source: &str) -> &str {
    let source = source.trim();
    let mut scanner = Scanner {
        src: source,
        b: source.as_bytes(),
        i: 0,
    };
    let (mut words, mut starts) = (Vec::new(), Vec::new());
    while scanner.skip_ws(true) {
        let start = scanner.i;
        let Some(Tok::Word(word)) = scanner.next_token() else {
            break;
        };
        words.push(word.text);
        starts.push(start);
    }
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    match super::scope::run_command(&words) {
        Some((args, None)) => &source[starts[words.len() - args.len()]..],
        _ => source,
    }
}

/// `source` with the one simple command `from` turned into `to`, or `None` when
/// it is not there, or there more than once. The rest keeps its shell bytes.
pub(in crate::core) fn with_words_replaced(
    source: &str,
    from: &[String],
    to: &[String],
) -> Option<String> {
    let mut scanner = Scanner {
        src: source,
        b: source.as_bytes(),
        i: 0,
    };
    let mut found = None;
    let mut words: Vec<(String, usize)> = Vec::new();
    let mut end = 0;
    let mut close = |words: &mut Vec<(String, usize)>, end: usize| {
        if let Some(at) = words.len().checked_sub(from.len())
            && words[at..].iter().map(|(word, _)| word).eq(from)
        {
            found
                .replace(words.get(at)?.1..end)
                .is_none()
                .then_some(())?;
        }
        words.clear();
        Some(())
    };
    while scanner.skip_ws(true) {
        let start = scanner.i;
        if let Tok::Word(word) = scanner.next_token()? {
            words.push((word.text, start));
            end = scanner.i;
        } else {
            close(&mut words, end)?;
        }
    }
    close(&mut words, end)?;
    let place = found?;
    let to: Vec<_> = to.iter().map(|word| quoted(word)).collect();
    let (before, after) = (&source[..place.start], &source[place.end..]);
    Some(format!("{before}{}{after}", to.join(" ")))
}

fn quoted(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:@+,".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

// Don't change which queue/repository is addressed, or forward assignments
// that aigit-run would remove or override when preparing its child.
fn changes_execution(name: &str) -> bool {
    matches!(
        name,
        "PATH" | "HOME" | "TMP" | "TMPDIR" | "TEMP" | "CODEX_THREAD_ID" | "DSH_SESSION_ID"
    ) || ["GIT_", "XDG_", "CLAUDE_CODE_", "ANTIGRAVITY_"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || (name.starts_with("AIGIT_") && !matches!(name, "AIGIT_TEST_LONG" | "AIGIT_NO_LIB"))
}
