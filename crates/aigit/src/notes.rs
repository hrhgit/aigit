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

const MAX_FAIL_BODY_LINES: usize = 5;

fn is_tests_source(item: &Value, first_line: &str) -> bool {
    match item["source"].as_str() {
        Some(src) => src == "tests",
        None => source_and_outcome(first_line).0 == Some("tests"),
    }
}

fn item_outcome<'a>(item: &'a Value, first_line: &str) -> Option<&'a str> {
    if let Some(val) = item.get("outcome") {
        return val.as_str();
    }
    source_and_outcome(first_line).1
}

/// Current main (`behind == 0`) shows every latest note; older commits
/// (`behind > 0`) only stay visible when the structured conclusion is `fail`.
fn show_main_note_item(behind: u64, outcome: Option<&str>) -> bool {
    behind == 0 || outcome == Some("fail")
}

fn format_main_note_group(is_tests: bool, behind: u64, commit: &str, said: &str) -> String {
    match (is_tests, behind) {
        (_, 0) => format!("主干 {commit} 上有说明：{said}"),
        (true, n) => format!(
            "最新测过的是较早的主干提交 {commit}（非当前主干，之后还有 {n} 个提交没测）：{said}"
        ),
        (false, n) => format!(
            "较早的主干提交 {commit}（非当前主干，之后还有 {n} 个提交无新说明）上有说明：{said}"
        ),
    }
}

fn fail_body_lines(text: &str, commit: &str) -> Vec<String> {
    let mut para: Vec<&str> = Vec::new();
    for raw in text.lines().skip(1) {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            if para.is_empty() {
                continue;
            }
            break;
        }
        para.push(line);
    }
    if para.is_empty() {
        return vec![];
    }
    let mut out: Vec<String> = para
        .iter()
        .take(MAX_FAIL_BODY_LINES)
        .map(|l| format!("  {l}"))
        .collect();
    if para.len() > MAX_FAIL_BODY_LINES {
        let rest = para.len() - MAX_FAIL_BODY_LINES;
        out.push(format!(
            "  还有 {rest} 行，git notes --ref aigit show {commit}"
        ));
    }
    out
}

enum NoteGroup<'a> {
    Summary {
        is_tests: bool,
        behind: u64,
        commit: String,
        firsts: Vec<&'a str>,
    },
    Detail {
        is_tests: bool,
        behind: u64,
        commit: String,
        first: &'a str,
        body: Vec<String>,
    },
}

fn latest_note_lines(
    latest: &[Value],
    fallback_commit: &str,
    fallback_behind: u64,
    details: bool,
) -> Vec<String> {
    let mut groups: Vec<NoteGroup<'_>> = vec![];
    for item in latest {
        let Some(full) = item["text"].as_str() else {
            continue;
        };
        let Some(first) = full.lines().next() else {
            continue;
        };
        let behind = item["behind"].as_u64().unwrap_or(fallback_behind);
        let outcome = item_outcome(item, first);
        if !show_main_note_item(behind, outcome) {
            continue;
        }
        let commit = match item["commit"].as_str() {
            Some(_) => crate::text::short(&item["commit"]),
            None => fallback_commit.to_string(),
        };
        let tests_tag = behind > 0 && is_tests_source(item, first);
        let body = if details && outcome == Some("fail") {
            fail_body_lines(full, &commit)
        } else {
            vec![]
        };
        if !body.is_empty() {
            groups.push(NoteGroup::Detail {
                is_tests: tests_tag,
                behind,
                commit,
                first,
                body,
            });
        } else if let Some(NoteGroup::Summary { firsts, .. }) = groups.iter_mut().find(|g| {
            matches!(g, NoteGroup::Summary { is_tests: t, behind: b, commit: c, .. } if *t == tests_tag && *b == behind && *c == commit)
        }) {
            firsts.push(first);
        } else {
            groups.push(NoteGroup::Summary {
                is_tests: tests_tag,
                behind,
                commit,
                firsts: vec![first],
            });
        }
    }
    let mut out = Vec::new();
    for g in groups {
        match g {
            NoteGroup::Summary {
                is_tests,
                behind,
                commit,
                firsts,
            } => out.push(format_main_note_group(
                is_tests,
                behind,
                &commit,
                &firsts.join("；"),
            )),
            NoteGroup::Detail {
                is_tests,
                behind,
                commit,
                first,
                body,
            } => {
                out.push(format_main_note_group(is_tests, behind, &commit, first));
                out.extend(body);
            }
        }
    }
    out
}

/// With --all and in bare centers every failed note brings out the
/// first paragraph of its body (capped at `MAX_FAIL_BODY_LINES` lines with an
/// overflow pointer to `git notes --ref aigit show <commit>`), while all other
/// outcomes stay single-line.
pub(crate) fn main_note_lines(note: &Value, details: bool) -> Vec<String> {
    let Some(text) = note["text"].as_str() else {
        return note["error"]
            .as_str()
            .map(|e| vec![format!("没能读主干上的说明：{e}")])
            .unwrap_or_default();
    };
    let fallback_commit = crate::text::short(&note["commit"]);
    let fallback_behind = note["behind"].as_u64().unwrap_or(0);
    if let Some(latest) = note["latest"].as_array().filter(|a| !a.is_empty()) {
        return latest_note_lines(latest, &fallback_commit, fallback_behind, details);
    }
    let first = text.lines().next().unwrap_or("");
    let (source, outcome) = source_and_outcome(first);
    if !show_main_note_item(fallback_behind, outcome) {
        return vec![];
    }
    let tests_tag = fallback_behind > 0 && source == Some("tests");
    let mut out = vec![format_main_note_group(
        tests_tag,
        fallback_behind,
        &fallback_commit,
        first,
    )];
    if details && outcome == Some("fail") {
        out.extend(fail_body_lines(text, &fallback_commit));
    }
    out
}

/// Join only structured test records. The note can mention several culprit
/// commits, only some of which have a confirmed delivery for this main.
pub(crate) fn notified_dirs(r: &Value) -> Vec<String> {
    use crate::workdir::items;
    use std::collections::BTreeMap;
    let Some(note) = items(&r["main_note"]["latest"]).find(|item| {
        item["source"] == "tests"
            && item["outcome"] == "fail"
            && item["behind"] == 0
            && item["commit"] == r["main"]
            && item["commit"].is_string()
    }) else {
        return vec![];
    };
    let culprits: HashSet<&str> = crate::text::s(&note["text"])
        .lines()
        .filter_map(|line| line.strip_prefix("culprit: "))
        .filter(|id| matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    let mut sent: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for receipt in items(&r["plugins"])
        .filter(|p| p["name"] == "test" && p["ok"] == true)
        .flat_map(|p| items(&p["notifications"]))
    {
        let field = |key: &str| crate::text::s(&receipt[key]);
        if receipt["main"] == r["main"]
            && culprits.contains(field("culprit_commit"))
            && !field("key").is_empty()
            && !field("dir").is_empty()
            && !field("block").is_empty()
        {
            sent.entry(field("dir")).or_default().push(field("block"));
        }
    }
    sent.into_iter()
        .map(|(dir, blocks)| format!("  已通知负责目录 {dir}（测试块 {}）", blocks.join("、")))
        .collect()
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

    #[test]
    fn main_note_lines_shows_fail_first_paragraph_and_keeps_others_single_line() {
        let main_note_lines = |note: &serde_json::Value| super::main_note_lines(note, true);
        use serde_json::json;

        let older_tests_fail = json!({
            "commit": "1111111100000000", "behind": 20,
            "text": "tests: fail\n- all：失败，源自 aaaa1111\nculprit: aaaa11110000\n\n第二段不显示",
            "latest": [{
                "source": "tests", "outcome": "fail", "commit": "1111111100000000", "behind": 20,
                "text": "tests: fail\n- all：失败，源自 aaaa1111\nculprit: aaaa11110000\n\n第二段不显示"
            }]
        });
        assert_eq!(
            main_note_lines(&older_tests_fail),
            vec![
                "最新测过的是较早的主干提交 11111111（非当前主干，之后还有 20 个提交没测）：tests: fail",
                "  - all：失败，源自 aaaa1111",
                "  culprit: aaaa11110000",
            ]
        );

        let overflow = json!({
            "commit": "5555555500000000", "behind": 0,
            "text": "lint: fail\nl1\nl2\nl3\nl4\nl5\nl6\nl7\n\nsecond",
            "latest": [{
                "source": "lint", "outcome": "fail", "commit": "5555555500000000", "behind": 0,
                "text": "lint: fail\nl1\nl2\nl3\nl4\nl5\nl6\nl7\n\nsecond"
            }]
        });
        assert_eq!(
            main_note_lines(&overflow),
            vec![
                "主干 55555555 上有说明：lint: fail",
                "  l1",
                "  l2",
                "  l3",
                "  l4",
                "  l5",
                "  还有 2 行，git notes --ref aigit show 55555555",
            ]
        );

        let older_flaky = json!({
            "commit": "aaaa111100000000", "behind": 8,
            "text": "tests: flaky（时好时坏，不怪任何落地）\n- all：时好时坏（不怪任何落地）",
            "latest": [{"source": "tests", "outcome": "flaky", "commit": "aaaa111100000000", "behind": 8, "text": "tests: flaky（时好时坏，不怪任何落地）\n- all：时好时坏（不怪任何落地）"}]
        });
        assert!(main_note_lines(&older_flaky).is_empty());

        let current_both = json!({
            "commit": "3333333300000000", "behind": 0, "text": "lint: ok\n\ntests: flaky（时好时坏，不怪任何落地）\n- all：时好时坏",
            "latest": [
                {"source": "lint", "outcome": "ok", "commit": "3333333300000000", "behind": 0, "text": "lint: ok"},
                {"source": "tests", "outcome": "flaky", "commit": "3333333300000000", "behind": 0, "text": "tests: flaky（时好时坏，不怪任何落地）\n- all：时好时坏"}
            ]
        });
        assert_eq!(
            main_note_lines(&current_both),
            vec!["主干 33333333 上有说明：lint: ok；tests: flaky（时好时坏，不怪任何落地）"]
        );

        let fallback_fail =
            json!({"commit": "4444444400000000", "behind": 3, "text": "tests: fail\n- x failed"});
        assert_eq!(
            main_note_lines(&fallback_fail),
            vec![
                "最新测过的是较早的主干提交 44444444（非当前主干，之后还有 3 个提交没测）：tests: fail",
                "  - x failed",
            ]
        );
    }
}
