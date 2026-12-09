//! `refs/notes/aigit` 说明读写约定：按来源取最后一段（与 `crates/aigit/src/notes.rs` 一致），
//! 以及 `tests:` 段落的结构化结果与归因读写。

/// 各插件共用的 git notes 引用名。
pub const NOTES_REF: &str = "refs/notes/aigit";
/// `aigit-test` 等测试插件使用的说明来源名。
pub const SOURCE_TESTS: &str = "tests";

/// 一条 note 里按来源归并后的最后一段说明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paragraph<'a> {
    pub source: &'a str,
    pub text: &'a str,
}

/// `tests:` 段落的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestsOutcome {
    Pass,
    Fail,
}

impl TestsOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}

/// 从一条 commit note 的最新 `tests:` 段落解析出的测试结果和归因提交列表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestsNote {
    pub outcome: TestsOutcome,
    /// 失败归因的提交号（完整提交号或旧格式前缀，去重保序）；通过时为空。
    pub culprits: Vec<String>,
}

/// 识别整行开头的 `来源: `（或全角 `来源：`）前缀；缩进、列表项、URL、文件路径与正文冒号都不算新来源。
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
    out: &mut Vec<Paragraph<'a>>,
) {
    let (b_start, b_end, first_line) = blk;
    if let Some(src) = source_header(first_line) {
        if let Some((prev_src, p_start, p_end)) = cur.replace((src, b_start, b_end)) {
            out.retain(|p| p.source != prev_src);
            out.push(Paragraph {
                source: prev_src,
                text: note[p_start..p_end].trim_end(),
            });
        }
    } else if let Some((_, _, p_end)) = cur {
        *p_end = b_end;
    } else {
        *cur = Some(("", b_start, b_end));
    }
}

/// 按 `git notes append` 的空行分段，每段整行开头的 `来源: `（或 `来源：`）为新来源；
/// 段内有空行时，没有来源前缀的后续段落归到前一个来源；同来源只留最后一段，
/// 按最后一次出现的先后排列（与 `crates/aigit/src/notes.rs` 一致）。
pub fn latest_paragraphs(note: &str) -> Vec<Paragraph<'_>> {
    let mut said: Vec<Paragraph<'_>> = Vec::new();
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
        said.retain(|p| p.source != src);
        said.push(Paragraph {
            source: src,
            text: note[start..end].trim_end(),
        });
    }
    said
}

/// 取指定来源（如 `"tests"`）的最后一段说明正文。
pub fn latest_by_source<'a>(note: &'a str, source: &str) -> Option<&'a str> {
    latest_paragraphs(note)
        .into_iter()
        .find(|p| p.source == source)
        .map(|p| p.text)
}

/// 组装通过时的 `tests:` 段落。
pub fn format_tests_pass(blocks: &[&str]) -> String {
    if blocks.is_empty() {
        "tests: pass".to_string()
    } else {
        format!("tests: pass ({})", blocks.join(", "))
    }
}

/// 组装失败时的 `tests:` 段落：先列给人看的明细行，末尾附结构化 `culprit: <完整提交号>`（去重保序）。
pub fn format_tests_fail(details: &[String], culprits: &[&str]) -> String {
    let mut lines = vec!["tests: fail".to_string()];
    for item in details {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("- ") {
            lines.push(trimmed.to_string());
        } else {
            lines.push(format!("- {trimmed}"));
        }
    }
    let mut seen = Vec::new();
    for &commit in culprits {
        let commit = commit.trim();
        if commit.is_empty() || seen.contains(&commit) {
            continue;
        }
        seen.push(commit);
        lines.push(format!("culprit: {commit}"));
    }
    lines.join("\n")
}

/// 判断已有 note 里 `tests` 来源的最新结果是否和即将追加的 `new_paragraph` 一致：
/// 都是 `tests: pass`（不计括号里跑了哪些块），或失败段落原文相同。
pub fn same_tests_result(existing_note: Option<&str>, new_paragraph: &str) -> bool {
    fn verdict(s: &str) -> &str {
        if s.trim_start().starts_with("tests: pass") {
            "tests: pass"
        } else {
            s.trim()
        }
    }
    existing_note
        .and_then(|note| latest_by_source(note, SOURCE_TESTS))
        .is_some_and(|old| verdict(old) == verdict(new_paragraph))
}

/// 解析一条 commit note 中 `tests` 来源最后一段的结果和失败归因。
pub fn parse_tests_note(note: &str) -> Option<TestsNote> {
    let para = latest_by_source(note, SOURCE_TESTS)?;
    let mut lines = para.lines().map(str::trim).filter(|l| !l.is_empty());
    let head = lines.next()?;
    let (_, rest) = head.split_once(':').or_else(|| head.split_once('：'))?;
    let rest = rest.trim_start();
    if rest.starts_with("pass") {
        return Some(TestsNote {
            outcome: TestsOutcome::Pass,
            culprits: Vec::new(),
        });
    }
    if !rest.starts_with("fail") {
        return None;
    }
    let body: Vec<&str> = lines.collect();
    let mut culprits = Vec::new();
    for &line in &body {
        if let Some(id) = parse_structured_culprit(line) {
            push_unique(&mut culprits, id);
        }
    }
    if culprits.is_empty() {
        for id in legacy_culprits_from_body(&body) {
            push_unique(&mut culprits, id);
        }
    }
    Some(TestsNote {
        outcome: TestsOutcome::Fail,
        culprits,
    })
}

fn push_unique(out: &mut Vec<String>, item: String) {
    if !out.contains(&item) {
        out.push(item);
    }
}

/// 识别结构化归因行：`culprit: <hex>`、`tests-culprit: <hex>`、`culprit=<hex>`。
fn parse_structured_culprit(line: &str) -> Option<String> {
    let trimmed = line.trim_start_matches(['-', '*', ' ']);
    let lower = trimmed.to_ascii_lowercase();
    let rest_idx = if lower.starts_with("tests-culprit:") {
        "tests-culprit:".len()
    } else if lower.starts_with("culprit:") {
        "culprit:".len()
    } else if lower.starts_with("culprit=") {
        "culprit=".len()
    } else {
        return None;
    };
    let val = trimmed[rest_idx..].trim();
    let hex_len = val.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
    (7..=40)
        .contains(&hex_len)
        .then(|| val[..hex_len].to_ascii_lowercase())
}

// 过渡兼容：读取旧格式 `tests: fail` 段落中未写结构化 `culprit:` 行时的散文提交短号
// （例如 `- all：失败，源自 12345678`）。
// 删除条件：确认所有已部署的 `aigit-test` 均已升级为写入结构化 `culprit: <完整提交号>`
// 且不再需要对照历史旧格式笔记时，删去此函数及 `parse_tests_note` 中的回退分支。
fn legacy_culprits_from_body(body: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for &line in body {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_alphanumeric() {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                let tok = &line[start..i];
                if (7..=40).contains(&tok.len())
                    && tok
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                {
                    out.push(tok.to_string());
                }
            } else {
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_paragraphs_keeps_last_per_source_in_order() {
        let note = "tests: fail\n- all：失败\n\nlint: ok\n\ntests: pass\n";
        let got = latest_paragraphs(note);
        assert_eq!(got.len(), 2);
        assert_eq!(
            got[0],
            Paragraph {
                source: "lint",
                text: "lint: ok"
            }
        );
        assert_eq!(
            got[1],
            Paragraph {
                source: "tests",
                text: "tests: pass"
            }
        );
        assert_eq!(latest_by_source(note, SOURCE_TESTS), Some("tests: pass"));
        assert_eq!(latest_by_source(note, "lint"), Some("lint: ok"));
        assert_eq!(latest_by_source(note, "other"), None);
    }

    #[test]
    fn format_and_parse_structured_culprits_roundtrip() {
        let c1 = "0123456789abcdef0123456789abcdef01234567";
        let c2 = "fedcba9876543210fedcba9876543210fedcba98";
        let note = format_tests_fail(
            &[
                "a：失败，源自 01234567".to_string(),
                "- b：失败，源自 fedcba98".to_string(),
            ],
            &[c1, c2, c1],
        );
        assert_eq!(
            note,
            format!(
                "tests: fail\n- a：失败，源自 01234567\n- b：失败，源自 fedcba98\nculprit: {c1}\nculprit: {c2}"
            )
        );
        let parsed = parse_tests_note(&note).unwrap();
        assert_eq!(parsed.outcome, TestsOutcome::Fail);
        assert_eq!(parsed.culprits, vec![c1.to_string(), c2.to_string()]);
    }

    #[test]
    fn retest_pass_overrides_earlier_fail_and_ignores_other_sources() {
        let c1 = "0123456789abcdef0123456789abcdef01234567";
        let fail = format_tests_fail(&["all：失败".to_string()], &[c1]);
        let combined = format!("{fail}\n\nlint: ok\n\ntests: pass (all)\n\nreview: ok");
        let parsed = parse_tests_note(&combined).unwrap();
        assert_eq!(parsed.outcome, TestsOutcome::Pass);
        assert!(parsed.culprits.is_empty());

        // 另一插件追加 lint: ok 后，tests 来源仍是 fail 且保留归因。
        let still_fail = format!("{fail}\n\nlint: ok");
        let parsed2 = parse_tests_note(&still_fail).unwrap();
        assert_eq!(parsed2.outcome, TestsOutcome::Fail);
        assert_eq!(parsed2.culprits, vec![c1.to_string()]);
        assert!(same_tests_result(Some(&still_fail), &fail));
    }

    #[test]
    fn legacy_prose_short_hash_still_parsed_when_no_structured_line() {
        let note = "tests: fail\n- all：失败，源自 1234abcd\n\nlint: ok";
        let parsed = parse_tests_note(note).unwrap();
        assert_eq!(parsed.outcome, TestsOutcome::Fail);
        assert_eq!(parsed.culprits, vec!["1234abcd".to_string()]);
    }

    #[test]
    fn same_tests_result_checks_tests_source_not_whole_note_tail() {
        let existing = "tests: pass (a)\n\nlint: ok";
        assert!(same_tests_result(Some(existing), "tests: pass"));
        assert!(same_tests_result(Some(existing), "tests: pass (b)"));
        assert!(!same_tests_result(Some(existing), "tests: fail\n- a：失败"));
        assert!(!same_tests_result(None, "tests: pass"));
    }

    #[test]
    fn blank_lines_and_body_colons_attach_to_previous_source() {
        let c1 = "0123456789abcdef0123456789abcdef01234567";
        let note = format!(
            "plain\n\ntests: fail\n- all：失败\n\nsee detail: foo\n  indented: bar\nhttps://example.com\nculprit: {c1}\n\nlint: ok\n"
        );
        let got = latest_paragraphs(&note);
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(
            got[0],
            Paragraph {
                source: "",
                text: "plain"
            }
        );
        assert_eq!(got[1].source, "tests");
        assert!(got[1].text.contains("see detail: foo"), "{got:?}");
        assert!(got[1].text.contains(&format!("culprit: {c1}")), "{got:?}");
        assert_eq!(
            got[2],
            Paragraph {
                source: "lint",
                text: "lint: ok"
            }
        );

        let parsed = parse_tests_note(&note).unwrap();
        assert_eq!(parsed.outcome, TestsOutcome::Fail);
        assert_eq!(parsed.culprits, vec![c1.to_string()]);
    }
}
