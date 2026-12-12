//! What plugins say about commits on main, shown by `status`.
//!
//! A plugin that looks at main after a landing (runs the slow tests, say)
//! writes what it found as a git note on that commit, all of them under one
//! notes ref: `git notes --ref=aigit append -m "..." <commit>`. The kernel
//! does not read them. `status` shows the newest one on main, and of it what
//! each plugin said last: a plugin that looks again appends what it finds
//! now, and what it said before no longer holds.
use crate::center::Center;
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use serde_json::{Value, json};
use std::collections::HashSet;

pub const NOTES: &str = "refs/notes/aigit";

/// How far back along main a note is looked for.
const LOOK_BACK: usize = 50;

/// The newest note on main's first-parent line, within its last `LOOK_BACK`
/// commits: on which commit, how many commits `main` (the one the rest of
/// the answer speaks of; main now if not given) has gone past it, and what it
/// says. Each source (`tests:`, `lint:`, …) looks back independently within
/// those `LOOK_BACK` commits so one plugin's note on a newer commit does not
/// hide another plugin's note on an earlier commit. `null` when there is none.
pub fn on_main(center: &Center, main: Option<&str>) -> Result<Value> {
    if !center.git.has_ref(NOTES)? {
        return Ok(Value::Null);
    }
    let main = match main {
        Some(main) => main.to_string(),
        None => match center.git.ref_commit(MAIN)? {
            Some(main) => main,
            None => return Ok(Value::Null),
        },
    };
    let found = center.git.first_parent_notes(&main, NOTES, LOOK_BACK)?;
    let mut newest: Option<(String, usize, String)> = None;
    let mut seen: HashSet<String> = HashSet::new();
    let mut per_source: Vec<Value> = vec![];
    for (commit, behind, text) in found {
        for (source, body) in latest_pairs(&text) {
            if seen.insert(source.clone()) {
                let outcome = parse_outcome(&source, &body);
                per_source.push(json!({
                    "source": source,
                    "outcome": outcome,
                    "text": body,
                    "commit": commit,
                    "behind": behind,
                }));
            }
        }
        if newest.is_none() {
            newest = Some((commit, behind, text));
        }
    }
    let Some((commit, behind, text)) = newest else {
        return Ok(Value::Null);
    };
    Ok(json!({"commit": commit, "behind": behind, "text": text, "latest": per_source}))
}

/// Recognize a `来源: ` (or full-width `来源：`) prefix at column 0 of `line`.
/// Indented lines, bullets, URLs (`https://...`), file locations (`a.rs:42:`),
/// and colons in body prose return `None` so they do not start a new source.
fn source_header(line: &str) -> Option<&str> {
    let mut chars = line.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_alphanumeric() {
        return None;
    }
    for (idx, ch) in chars {
        if ch == ':' {
            let rest = &line[idx + 1..];
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                return Some(&line[..idx]);
            }
            return None;
        }
        if ch == '：' {
            return Some(&line[..idx]);
        }
        if !(ch.is_alphanumeric() || matches!(ch, '-' | '_')) {
            return None;
        }
    }
    None
}

fn flush_block<'a>(
    note: &'a str,
    blk: (usize, usize, &'a str),
    cur: &mut Option<(&'a str, usize, usize)>,
    out: &mut Vec<(&'a str, &'a str)>,
) {
    let (b_start, b_end, first_line) = blk;
    if let Some(src) = source_header(first_line) {
        if let Some((prev_src, p_start, p_end)) = cur.replace((src, b_start, b_end)) {
            out.retain(|(who, _)| *who != prev_src);
            out.push((prev_src, note[p_start..p_end].trim_end()));
        }
    } else if let Some((_, _, p_end)) = cur {
        *p_end = b_end;
    } else {
        *cur = Some(("", b_start, b_end));
    }
}

fn latest_pairs(note: &str) -> Vec<(String, String)> {
    let mut said: Vec<(&str, &str)> = vec![];
    let mut current: Option<(&str, usize, usize)> = None;
    let mut block: Option<(usize, usize, &str)> = None;

    let mut offset = 0;
    for raw in note.split_inclusive('\n') {
        let line_start = offset;
        offset += raw.len();
        let content = raw.trim_end_matches(['\r', '\n']);
        let content_end = line_start + content.len();
        if content.trim().is_empty() {
            if let Some(blk) = block.take() {
                flush_block(note, blk, &mut current, &mut said);
            }
        } else if let Some((_, b_end, _)) = &mut block {
            *b_end = content_end;
        } else {
            block = Some((line_start, content_end, content));
        }
    }
    if let Some(blk) = block.take() {
        flush_block(note, blk, &mut current, &mut said);
    }
    if let Some((src, start, end)) = current {
        said.retain(|(who, _)| *who != src);
        said.push((src, note[start..end].trim_end()));
    }
    said.into_iter()
        .map(|(src, text)| (src.to_string(), text.to_string()))
        .collect()
}

/// Parse `(source, outcome)` from the first line of a note paragraph.
/// `source` is recognized from `<source>: ` or `<source>：` at column 0;
/// `outcome` is recognized from the leading structured keyword immediately
/// following the colon (`pass`, `ok`, `flaky`, `fail`), never guessed from prose.
pub(crate) fn source_and_outcome(first_line: &str) -> (Option<&str>, Option<&'static str>) {
    let Some(source) = source_header(first_line) else {
        return (None, None);
    };
    (Some(source), outcome_after_source(source, first_line))
}

fn outcome_after_source(source: &str, first_line: &str) -> Option<&'static str> {
    if source.is_empty() {
        return None;
    }
    let rest = first_line.strip_prefix(source)?;
    let rest = rest
        .strip_prefix(':')
        .or_else(|| rest.strip_prefix('：'))?
        .trim_start();
    let token = rest
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
        .next()?;
    match token.to_ascii_lowercase().as_str() {
        "pass" => Some("pass"),
        "ok" => Some("ok"),
        "flaky" => Some("flaky"),
        "fail" => Some("fail"),
        _ => None,
    }
}

fn parse_outcome(source: &str, body: &str) -> Option<&'static str> {
    body.lines()
        .next()
        .and_then(|first| outcome_after_source(source, first))
}

#[cfg(test)]
fn latest(note: &str) -> Vec<Value> {
    latest_pairs(note)
        .into_iter()
        .map(|(source, text)| {
            let outcome = parse_outcome(&source, &text);
            json!({"source": source, "outcome": outcome, "text": text})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{latest, parse_outcome, source_and_outcome};

    #[test]
    fn each_says_what_it_said_last() {
        let note = "tests: fail\n- all：失败\n\nlint: ok\n\ntests: pass\n";
        let got = latest(note);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0]["source"], "lint");
        assert_eq!(got[0]["outcome"], "ok");
        assert_eq!(got[1]["text"], "tests: pass");
        assert_eq!(got[1]["outcome"], "pass");
        assert_eq!(latest("hello")[0]["source"], "");
        assert!(latest("hello")[0]["outcome"].is_null());
    }

    #[test]
    fn outcome_parses_structured_header_tokens_without_guessing_prose() {
        assert_eq!(parse_outcome("tests", "tests: pass"), Some("pass"));
        assert_eq!(
            parse_outcome("tests", "tests: pass (core, cli)"),
            Some("pass")
        );
        assert_eq!(
            parse_outcome(
                "tests",
                "tests: flaky（时好时坏，不怪任何落地）\n- all：时好时坏（不怪任何落地）"
            ),
            Some("flaky")
        );
        assert_eq!(
            parse_outcome("tests", "tests: fail\n- all：失败\nculprit: abcdef0"),
            Some("fail")
        );
        assert_eq!(parse_outcome("tests", "tests：FAIL"), Some("fail"));
        assert_eq!(parse_outcome("lint", "lint: ok"), Some("ok"));
        assert_eq!(parse_outcome("lint", "lint: fail\n- unused"), Some("fail"));

        // Unsourced notes, partial word prefixes, and prose are never guessed.
        assert_eq!(parse_outcome("", "fail"), None);
        assert_eq!(parse_outcome("tests", "tests: passing"), None);
        assert_eq!(
            parse_outcome("tests", "tests: 时好时坏（不怪任何落地）"),
            None
        );
        assert_eq!(parse_outcome("deploy", "deploy: v1.0"), None);
        assert_eq!(
            source_and_outcome("tests: flaky（时好时坏，不怪任何落地）"),
            (Some("tests"), Some("flaky"))
        );
        assert_eq!(source_and_outcome("plain note"), (None, None));
    }

    #[test]
    fn blank_lines_and_body_colons_stay_with_previous_source() {
        let note = concat!(
            "plain note\n\n",
            "tests: fail\n- unit failed\n\n",
            "more details with colon: not a source\n",
            "  indented: not a source\n",
            "- bullet: not a source\n",
            "https://example.com/run/1\n",
            "src/lib.rs:42: compiler error\n\n",
            "lint: ok\n",
        );
        let got = latest(note);
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[0]["source"], "");
        assert_eq!(got[0]["text"], "plain note");
        assert_eq!(got[1]["source"], "tests");
        assert!(
            got[1]["text"]
                .as_str()
                .unwrap()
                .contains("more details with colon: not a source")
                && got[1]["text"]
                    .as_str()
                    .unwrap()
                    .contains("https://example.com/run/1"),
            "{got:?}"
        );
        assert_eq!(got[2]["source"], "lint");
        assert_eq!(got[2]["text"], "lint: ok");
    }
}
