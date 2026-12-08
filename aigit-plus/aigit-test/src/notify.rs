//! Interactions with `aigit` CLI (`aigit agent tell`).

use crate::git::{Repo, short_id};
use aigit_plugin_kit::aigit;
use serde_json::Value;
use std::process::Output;

pub const TELL_KEY: &str = "aigit-test";
pub const GONE_TELL_PREFIX: &str = "aigit-test-gone";
const MAX_LISTED_TESTS: usize = 20;

/// Format a bullet list of test names capped at `MAX_LISTED_TESTS`.
fn format_test_list(tests: &[String]) -> String {
    let mut out = String::new();
    for name in tests.iter().take(MAX_LISTED_TESTS) {
        out.push_str(&format!("\n- {name}"));
    }
    if tests.len() > MAX_LISTED_TESTS {
        out.push_str(&format!("\n- ... 等共 {} 个测试", tests.len()));
    }
    out
}

/// Format the failure message for one broken block.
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
        text.push_str(&format_test_list(failed_tests));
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
        text.push_str(&format_test_list(gone));
    }
    if !skipped.is_empty() {
        text.push_str("\n被跳过：");
        text.push_str(&format_test_list(skipped));
    }
    if !added.is_empty() {
        text.push_str("\n同时新增的测试（若是改名可对照）：");
        text.push_str(&format_test_list(added));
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

/// Run `aigit -C <dir> agent tell --key aigit-test <args…>`, with `input`
/// (if any) on its stdin. `None`: it could not be started.
fn tell(repo: &Repo, dir: &str, args: &[&str], input: Option<String>) -> Option<Output> {
    let input = input.as_ref().map(String::as_bytes);
    aigit::tell(&repo.common_dir, dir, TELL_KEY, args, input)
}

/// Attempt to tell the agent in `dir` about the failure via `aigit -C <dir>
/// agent tell`. `main`: the main commit the failure was seen on; the words
/// hold only while main is there (`--main`, see `docs/plus/agent/`).
/// `Err`: why the words could not be delivered, to keep them in `aigit test status`.
pub fn send_tell(
    repo: &Repo,
    dir: &str,
    text: &str,
    paths: &[String],
    main: &str,
) -> Result<(), &'static str> {
    let args = [
        "--todo",
        "--paths-from",
        "-",
        "--text",
        text,
        "--main",
        main,
    ];
    let input = paths.iter().map(|p| format!("{p}\n")).collect();
    let out = tell(repo, dir, &args, Some(input)).ok_or("no_agent")?;
    if out.status.success() {
        return Ok(());
    }
    let said = [&out.stderr[..], b"\n", &out.stdout[..]].concat();
    let said = String::from_utf8_lossy(&said);
    if ["aigit-agent", "不认识的命令", "usage"]
        .iter()
        .any(|w| said.contains(w))
    {
        Err("no_agent")
    } else {
        Err("tell_failed")
    }
}

/// Send a non-todo note (`aigit agent tell` without `--todo`) to `dir` when
/// previously passing tests disappeared or were skipped.
pub fn send_gone_note(
    repo: &Repo,
    dir: &str,
    block_name: &str,
    text: &str,
    paths: &[String],
) -> Result<(), &'static str> {
    let key = format!("{GONE_TELL_PREFIX}:{block_name}");
    let (args, input): (Vec<&str>, Option<Vec<u8>>) = if paths.is_empty() {
        (vec!["--text", text], None)
    } else {
        let joined: String = paths.iter().map(|p| format!("{p}\n")).collect();
        (
            vec!["--paths-from", "-", "--text", text],
            Some(joined.into_bytes()),
        )
    };
    let out =
        aigit::tell(&repo.common_dir, dir, &key, &args, input.as_deref()).ok_or("no_agent")?;
    if out.status.success() {
        return Ok(());
    }
    let said = [&out.stderr[..], b"\n", &out.stdout[..]].concat();
    let said = String::from_utf8_lossy(&said);
    if ["aigit-agent", "不认识的命令", "usage"]
        .iter()
        .any(|w| said.contains(w))
    {
        Err("no_agent")
    } else {
        Err("tell_failed")
    }
}

/// Clear a previously delivered `aigit-test` message on `dir`, or replace it with
/// remaining failures (seen on `main`) if other blocks blamed on `dir` are still failing.
pub fn clear_or_update_tell(
    repo: &Repo,
    dir: &str,
    remaining_texts: &[String],
    remaining_paths: &[String],
    main: &str,
) {
    if remaining_texts.is_empty() {
        tell(repo, dir, &["--clear"], None);
    } else {
        let joined = remaining_texts.join("\n\n---\n\n");
        let _ = send_tell(repo, dir, &joined, remaining_paths, main);
    }
}

/// Main moved on and is being tested: what was told to `dir` may no longer
/// hold, so the agent waits for the result (`tell --checking`).
pub fn mark_checking(repo: &Repo, dir: &str) {
    tell(repo, dir, &["--checking"], None);
}

/// The failures told to `dir` still hold on `main` (`tell --main` with no
/// text: the words stay as they were). Whether the agent had them to
/// confirm; when not (lost, or no `aigit-agent`), the caller tells again.
pub fn confirm_tell(repo: &Repo, dir: &str, main: &str) -> bool {
    tell(repo, dir, &["--main", main], None).is_some_and(|out| {
        serde_json::from_slice::<Value>(&out.stdout).is_ok_and(|v| v["confirmed"] == true)
    })
}
