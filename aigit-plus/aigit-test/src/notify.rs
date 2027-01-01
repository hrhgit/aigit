//! Format test failures and commit notes.

use crate::engine::UnitSummary;
use crate::git::short_id;
use crate::item::Item;
use crate::state::{BlockRecord, FailureRow, NotRunRecord};
use aigit_plugin_kit::notes;
use std::collections::{BTreeMap, BTreeSet};

/// One stable identity per failure, even when several blocks broke in the same landing.
pub fn failure_key(block_key: &str, culprit: &str) -> String {
    format!("aigit-test:{block_key}:{culprit}")
}
pub const GONE_TELL_PREFIX: &str = "aigit-test-gone";
const MAX_LISTED_TESTS: usize = 20;

/// Format a bullet list capped at `MAX_LISTED_TESTS`.
fn format_item_list(items: &[String], unit_word: &str) -> String {
    let mut out = String::new();
    for name in items.iter().take(MAX_LISTED_TESTS) {
        out.push_str(&format!("\n- {name}"));
    }
    if items.len() > MAX_LISTED_TESTS {
        out.push_str(&format!("\n- ... 等共 {} 个{unit_word}", items.len()));
    }
    out
}

/// Format the failure message for one broken block (legacy block/test form).
pub fn format_failure_text(
    block_name: &str,
    culprit_commit: &str,
    timed_out: bool,
    timeout_secs: u64,
    failed_tests: &[String],
    output_tail: &str,
) -> String {
    let short = short_id(culprit_commit);
    let how = if timed_out {
        format!("超时了（超过 {timeout_secs} 秒）")
    } else {
        "失败了".to_string()
    };
    let mut text = format!("aigit-test：这次落地（{short}）让 {block_name} 的测试{how}，请修。");
    if !failed_tests.is_empty() {
        text.push_str("\n失败的测试：");
        text.push_str(&format_item_list(failed_tests, "测试"));
    }
    let tail = output_tail.trim();
    if !tail.is_empty() {
        text.push_str("\n\n失败输出：\n");
        text.push_str(tail);
    }
    text
}

/// Format one unified failure todo message for `(block_name, culprit_commit)`
/// covering both fast-compile diagnostics and full-suite test/block failures.
pub fn format_grouped_failure_text(
    block_name: &str,
    culprit_commit: &str,
    items: &[&Item],
    timed_out: bool,
    timeout_secs: u64,
    output_tail: &str,
) -> String {
    let mut compile_lines = Vec::new();
    let mut test_names = Vec::new();
    let mut seen_compile = BTreeSet::new();
    let mut seen_tests = BTreeSet::new();
    for item in items {
        match item {
            Item::Compile {
                target, path, code, ..
            } => {
                let line = if target.is_empty() {
                    format!("{path} {code}")
                } else {
                    format!("{path} {code}（{target}）")
                };
                if seen_compile.insert(line.clone()) {
                    compile_lines.push(line);
                }
            }
            Item::Test { class, name, .. } => {
                let full = crate::junit::full_case_name(class, name);
                if seen_tests.insert(full.clone()) {
                    test_names.push(full);
                }
            }
            Item::Block => {}
        }
    }
    if compile_lines.is_empty() {
        return format_failure_text(
            block_name,
            culprit_commit,
            timed_out,
            timeout_secs,
            &test_names,
            output_tail,
        );
    }
    let short = short_id(culprit_commit);
    let mut text = if test_names.is_empty() {
        format!("aigit-test：这次落地（{short}）让 {block_name} 编译失败了，请修。")
    } else {
        format!("aigit-test：这次落地（{short}）让 {block_name} 编译与测试失败了，请修。")
    };
    text.push_str("\n编译错误：");
    text.push_str(&format_item_list(&compile_lines, "错误"));
    if !test_names.is_empty() {
        text.push_str("\n失败的测试：");
        text.push_str(&format_item_list(&test_names, "测试"));
    }
    let tail = output_tail.trim();
    if !tail.is_empty() {
        text.push_str("\n\n失败输出：\n");
        text.push_str(tail);
    }
    text
}

/// Format the non-todo note sent to the author when previously passing tests
/// disappeared or became skipped.
pub fn format_gone_text(
    block_name: &str,
    culprit_commit: &str,
    gone: &[String],
    skipped: &[String],
    added: &[String],
) -> String {
    let short = short_id(culprit_commit);
    let what = match (gone.is_empty(), skipped.is_empty()) {
        (false, true) => "不见了",
        (true, false) => "被跳过了",
        _ => "不见了或被跳过",
    };
    let mut text = format!(
        "aigit-test：这次落地（{short}）之后，块 {block_name} 里原本通过的测试{what}（是有意删的就不用管，不是就补回来）："
    );
    if !gone.is_empty() {
        text.push_str("\n不再存在：");
        text.push_str(&format_item_list(gone, "测试"));
    }
    if !skipped.is_empty() {
        text.push_str("\n被跳过：");
        text.push_str(&format_item_list(skipped, "测试"));
    }
    if !added.is_empty() {
        text.push_str("\n同时新增的测试（若是改名可对照）：");
        text.push_str(&format_item_list(added, "测试"));
    }
    text
}

/// Format the summary text stored in `tests_gone` alarms for `aigit test status`.
pub fn format_gone_alarm_text(
    block_name: &str,
    culprit_commit: &str,
    gone: &[String],
    skipped: &[String],
    added: &[String],
) -> String {
    let short = short_id(culprit_commit);
    let mut parts = Vec::new();
    if !gone.is_empty() {
        parts.push(format!("不见了 {} 个：{}", gone.len(), preview_names(gone)));
    }
    if !skipped.is_empty() {
        parts.push(format!(
            "被跳过 {} 个：{}",
            skipped.len(),
            preview_names(skipped)
        ));
    }
    if !added.is_empty() {
        parts.push(format!(
            "同时新增 {} 个：{}",
            added.len(),
            preview_names(added)
        ));
    }
    format!(
        "块 {block_name} 原本通过的测试{}（源自 {short}）",
        parts.join("；")
    )
}

fn preview_names(tests: &[String]) -> String {
    const LIMIT: usize = 5;
    let shown: Vec<&str> = tests.iter().take(LIMIT).map(String::as_str).collect();
    if tests.len() > LIMIT {
        format!("{} 等 {} 个", shown.join(", "), tests.len())
    } else {
        shown.join(", ")
    }
}

pub fn gone_key(block_name: &str) -> String {
    format!("{GONE_TELL_PREFIX}:{block_name}")
}

pub fn describe_problem(
    block: &str,
    state: &str,
    timed_out: bool,
    culprit: Option<&str>,
) -> String {
    if state == "flaky" {
        return format!("{block}：时好时坏（不怪任何落地）");
    }
    let mut s = format!("{block}：失败");
    if timed_out {
        s.push_str("（超时）");
    }
    if let Some(c) = culprit {
        s.push_str(&format!("，源自 {}", short_id(c)));
    }
    s
}

/// Whether the existing commit note's latest `tests` paragraph already says the same as `new`.
pub fn same_result(existing_note: Option<&str>, new: &str) -> bool {
    notes::same_tests_result(existing_note, new)
}

pub fn build_not_run_note(not_run: &BTreeMap<String, NotRunRecord>) -> String {
    let mut lines = vec!["tests: 没跑起来".to_string()];
    for rec in not_run.values() {
        lines.push(format!(
            "- {}：没跑起来（{}）",
            rec.block,
            short_not_run_reason(&rec.reason)
        ));
    }
    lines.join("\n")
}

/// Build a concise commit note listing problems grouped per culprit commit.
pub fn build_note_with_failures(
    summaries: &[UnitSummary],
    problems: &[&BlockRecord],
    failures_by_block: &BTreeMap<String, Vec<FailureRow>>,
    not_run: &BTreeMap<String, NotRunRecord>,
) -> String {
    if problems.is_empty() {
        let ran: Vec<&str> = summaries
            .iter()
            .filter(|s| s.block != "all")
            .map(|s| s.block.as_str())
            .collect();
        return notes::format_tests_pass(&ran);
    }
    let mut details = Vec::new();
    let mut culprits: Vec<&str> = Vec::new();
    let mut seen_culprits: BTreeSet<&str> = BTreeSet::new();
    for b in problems {
        let alarm = if b.alarm_text.is_some() {
            " [警报]"
        } else {
            ""
        };
        if b.state == "flaky" {
            details.push(format!(
                "{}{alarm}",
                describe_problem(&b.display_name, &b.state, b.timed_out, None)
            ));
            continue;
        }
        let mut block_culprits: Vec<&str> = Vec::new();
        if let Some(rows) = failures_by_block.get(&b.block_key) {
            for row in rows {
                if row.state == "failing"
                    && let Some(c) = row.culprit_commit.as_deref()
                    && !block_culprits.contains(&c)
                {
                    block_culprits.push(c);
                }
            }
        }
        if block_culprits.is_empty() {
            details.push(format!(
                "{}{alarm}",
                describe_problem(&b.display_name, &b.state, b.timed_out, None)
            ));
        } else {
            for (idx, c) in block_culprits.into_iter().enumerate() {
                let suffix = if idx == 0 { alarm } else { "" };
                details.push(format!(
                    "{}{suffix}",
                    describe_problem(&b.display_name, &b.state, b.timed_out, Some(c))
                ));
                if seen_culprits.insert(c) {
                    culprits.push(c);
                }
            }
        }
    }
    for rec in not_run.values() {
        details.push(format!(
            "{}：没跑起来（{}）",
            rec.block,
            short_not_run_reason(&rec.reason)
        ));
    }
    if problems.iter().all(|b| b.state == "flaky") && not_run.is_empty() {
        return notes::format_tests_flaky(&details);
    }
    notes::format_tests_fail(&details, &culprits)
}

pub fn short_not_run_reason(raw: &str) -> String {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("命令无法启动");
    let mut out: String = line.chars().take(120).collect();
    if line.chars().count() > 120 {
        out.push_str("...");
    }
    out
}
