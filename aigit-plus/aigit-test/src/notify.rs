//! Interactions with `aigit` CLI (`aigit agent tell`).

use crate::engine::UnitSummary;
use crate::git::{Repo, short_id};
use crate::state::BlockRecord;
use aigit_plugin_kit::aigit::{self, TellAction, TellReport, TellReq, TellTarget};
use aigit_plugin_kit::notes;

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

/// Lookup failure for a change's local working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirMiss {
    pub reason: &'static str,
    /// The landing can arrive on main before the corresponding draft (or without one).
    pub unseen: bool,
    /// Known path reported by the local center, if any.
    pub path: Option<String>,
}

impl DirMiss {
    pub(crate) fn belongs_elsewhere(&self, config: &crate::config::Config) -> bool {
        config.runner.is_some() && (self.reason == "dir_remote" || self.unseen)
    }
}

/// Local working directory of `change` from `aigit show --json`.
/// Returns `Err(DirMiss)` for `dir_gone`, `dir_remote`, or `dir_unknown`.
pub fn dir_of(repo: &Repo, change: &str) -> Result<String, DirMiss> {
    let response =
        aigit_plugin_kit::center::changes(&repo.common_dir, &[change], false).unwrap_or_default();
    let entry = &response["changes"][0];
    let dir = &entry["dir"];
    match aigit::parse_change_dir(dir) {
        Ok(path) => Ok(path),
        Err(reason) => Err(DirMiss {
            reason,
            unseen: entry["error"] == "not_found",
            path: dir["path"].as_str().map(str::to_string),
        }),
    }
}

fn dispatch(repo: &Repo, dir: &str, key: &str, action: TellAction<'_>) -> TellReport {
    aigit::send_tell(
        &repo.common_dir,
        &TellReq {
            target: TellTarget::LocalDir(dir),
            key,
            action,
        },
    )
}

/// Attempt to tell the agent in `dir` about the failure via `aigit agent tell`.
/// `main`: the main commit the failure was seen on; the words hold only while
/// main is there (`--main`, see `docs/plus/agent/`).
pub fn send_tell(
    repo: &Repo,
    dir: &str,
    text: &str,
    paths: &[String],
    main: &str,
) -> Result<(), &'static str> {
    let report = dispatch(
        repo,
        dir,
        TELL_KEY,
        TellAction::Say {
            to: aigit_plugin_kit::tell::TellRecipient::Responsible,
            text,
            todo: true,
            paths,
            version: None,
            main: Some(main),
        },
    );
    match report.outcome.held_reason() {
        None => Ok(()),
        Some(why) => Err(why),
    }
}

/// Key under which `tests_gone` non-todo notes are stored for `block_name`.
pub fn gone_key(block_name: &str) -> String {
    format!("{GONE_TELL_PREFIX}:{block_name}")
}

/// Send a non-todo note (`aigit agent tell` without `--todo`) to `dir` when
/// previously passing tests disappeared or were skipped.
///
/// `aigit-agent tell` rejects non-todo notes without at least one path
/// (`no_paths`); refuse upfront rather than sending an invalid empty-path call.
pub fn send_gone_note(
    repo: &Repo,
    dir: &str,
    block_name: &str,
    text: &str,
    paths: &[String],
) -> Result<(), &'static str> {
    send_gone_note_key(repo, dir, &gone_key(block_name), text, paths)
}

/// Send a non-todo `tests_gone` note under an explicit `key`.
pub fn send_gone_note_key(
    repo: &Repo,
    dir: &str,
    key: &str,
    text: &str,
    paths: &[String],
) -> Result<(), &'static str> {
    let report = dispatch(
        repo,
        dir,
        key,
        TellAction::Say {
            to: aigit_plugin_kit::tell::TellRecipient::Responsible,
            text,
            todo: false,
            paths,
            version: None,
            main: None,
        },
    );
    match report.outcome.held_reason() {
        None => Ok(()),
        Some(why) => Err(why),
    }
}

/// Clear any previously delivered `aigit-agent` message under `key` on `dir`.
pub fn clear_key(repo: &Repo, dir: &str, key: &str) {
    let _ = dispatch(repo, dir, key, TellAction::Clear);
}

/// Clear a previously delivered `aigit-test` message on `dir`.
pub fn clear_tell(repo: &Repo, dir: &str) {
    clear_key(repo, dir, TELL_KEY);
}

/// Clear a previously delivered `aigit-test` message on `dir`, or replace it with
/// remaining failures (seen on `main`) if other blocks blamed on it are still failing.
pub fn clear_or_update_tell(
    repo: &Repo,
    dir: &str,
    remaining_texts: &[String],
    remaining_paths: &[String],
    main: &str,
) {
    if remaining_texts.is_empty() {
        clear_tell(repo, dir);
    } else {
        let joined = remaining_texts.join("\n\n---\n\n");
        let _ = send_tell(repo, dir, &joined, remaining_paths, main);
    }
}

/// Main moved on and is being tested: what was told to `dir` may no longer
/// hold, so the agent waits for the result (`tell --checking`).
pub fn mark_checking(repo: &Repo, dir: &str) {
    let _ = dispatch(repo, dir, TELL_KEY, TellAction::Checking);
}

/// Clear a pending `--checking` state without asserting that an untested main
/// commit still fails (fallback when `confirm_tell` on the prior main fails,
/// e.g. after history rewrite).
pub fn release_checking(repo: &Repo, dir: &str, texts: &[String], paths: &[String]) {
    if texts.is_empty() {
        let _ = dispatch(repo, dir, TELL_KEY, TellAction::Clear);
    } else {
        let joined = texts.join("\n\n---\n\n");
        let _ = dispatch(
            repo,
            dir,
            TELL_KEY,
            TellAction::Say {
                to: aigit_plugin_kit::tell::TellRecipient::Responsible,
                text: &joined,
                todo: true,
                paths,
                version: None,
                main: None,
            },
        );
    }
}

/// The failures told to `dir` still hold on `main` (`tell --main` with no
/// text: the words stay as they were). Returns `true` when confirmed.
pub fn confirm_tell(repo: &Repo, dir: &str, main: &str) -> bool {
    let report = dispatch(
        repo,
        dir,
        TELL_KEY,
        TellAction::Confirm {
            version: None,
            main: Some(main),
        },
    );
    report.outcome.confirmed()
}

/// How a failing or flaky block reads in a note or `status`:
/// `<block>：失败（超时），源自 <commit>`.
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

pub fn build_note(summaries: &[UnitSummary], problems: &[&BlockRecord]) -> String {
    if problems.is_empty() {
        let ran: Vec<&str> = summaries
            .iter()
            .filter(|s| s.block != "all")
            .map(|s| s.block.as_str())
            .collect();
        return notes::format_tests_pass(&ran);
    }
    let mut details = Vec::new();
    let mut culprits = Vec::new();
    for b in problems {
        let culprit = b.culprit_commit.as_deref();
        let line = describe_problem(&b.display_name, &b.state, b.timed_out, culprit);
        let alarm = if b.alarm_text.is_some() {
            " [警报]"
        } else {
            ""
        };
        details.push(format!("{line}{alarm}"));
        if b.state != "flaky"
            && let Some(c) = culprit
        {
            culprits.push(c);
        }
    }
    if problems.iter().all(|b| b.state == "flaky") {
        return notes::format_tests_flaky(&details);
    }
    notes::format_tests_fail(&details, &culprits)
}
