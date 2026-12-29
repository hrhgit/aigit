//! Inserting a prefix needs stronger evidence than recognizing a completed
//! check. Accept one foreground command and copy the original shell bytes.

use super::{QUEUED_CHECKS, Scanner, Tok, match_prefix_list};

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
    // Keep cargo nextest's existing family and don't promote lake build
    // to a landing trigger in repositories that haven't configured it.
    let prefixes = QUEUED_CHECKS
        .split(',')
        .map(str::trim)
        .chain(["cargo nextest run", "lake build"]);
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
    Some(format!("{prefix}aigit test exec -- {command}"))
}

// Don't change which queue/repository is addressed, or forward assignments
// that exec would remove or override when preparing its child.
fn changes_execution(name: &str) -> bool {
    matches!(
        name,
        "PATH" | "HOME" | "TMP" | "TMPDIR" | "TEMP" | "CODEX_THREAD_ID" | "DSH_SESSION_ID"
    ) || ["GIT_", "XDG_", "CLAUDE_CODE_", "ANTIGRAVITY_"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || (name.starts_with("AIGIT_") && !matches!(name, "AIGIT_TEST_LONG" | "AIGIT_NO_LIB"))
}
