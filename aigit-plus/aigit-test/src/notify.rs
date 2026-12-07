//! Interactions with `aigit` CLI (`aigit show --json`, `aigit agent tell`).

use crate::git::{Repo, short_id};
use serde_json::Value;
use std::ffi::OsString;
use std::process::{Command, Stdio};

pub const TELL_KEY: &str = "aigit-test";

#[derive(Debug, Clone)]
pub enum TellOutcome {
    /// Delivered to `aigit agent tell` for this directory.
    Delivered(String),
    /// Could not deliver; caller should keep `text` in `aigit test status`.
    Kept {
        dir: Option<String>,
        reason: &'static str,
        text: String,
    },
}

/// Resolve the `aigit` executable from `AIGIT_EXE`, falling back to `aigit` on PATH.
pub fn aigit_exe() -> OsString {
    match std::env::var_os("AIGIT_EXE") {
        Some(v) if !v.is_empty() => v,
        _ => OsString::from("aigit"),
    }
}

/// Where the agent of a change is, from `aigit show <change> --json`: the
/// center keeps the directory a change was published from after the change
/// is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeDir {
    /// The directory to tell. Kept if `gone` cannot be told (another machine).
    Here(String),
    /// The directory is gone.
    Gone(Option<String>),
    /// Nothing says where (the change was sent without a directory, or
    /// `aigit show` failed).
    Unknown,
}

/// Find the work directory of `change_id` with `aigit show <change> --json`.
pub fn find_dir_for_change(repo: &Repo, change_id: &str) -> ChangeDir {
    let out = Command::new(aigit_exe())
        .args(["show", change_id, "--json"])
        .current_dir(&repo.common_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let Ok(out) = out else {
        return ChangeDir::Unknown;
    };
    if !out.status.success() {
        return ChangeDir::Unknown;
    }
    let Ok(val) = serde_json::from_slice::<Value>(&out.stdout) else {
        return ChangeDir::Unknown;
    };
    dir_of_shown(&val)
}

/// The directory in `aigit show --json`'s answer.
pub fn dir_of_shown(shown: &Value) -> ChangeDir {
    let dir = &shown["dir"];
    let path = dir["path"].as_str().map(str::to_string);
    match (path, dir["gone"].as_bool()) {
        (path, Some(true)) => ChangeDir::Gone(path),
        (Some(path), _) => ChangeDir::Here(path),
        (None, _) => ChangeDir::Unknown,
    }
}

/// Format the failure message for one broken block.
pub fn format_failure_text(
    block_name: &str,
    culprit_commit: &str,
    timed_out: bool,
    timeout_secs: u64,
    output_tail: &str,
) -> String {
    let short = short_id(culprit_commit);
    let mut text = if timed_out {
        format!(
            "aigit-test：这次落地（{short}）让 {block_name} 的测试超时了（超过 {timeout_secs} 秒），请修。"
        )
    } else {
        format!("aigit-test：这次落地（{short}）让 {block_name} 的测试失败了，请修。")
    };
    let tail = output_tail.trim();
    if !tail.is_empty() {
        text.push_str("\n\n失败输出：\n");
        text.push_str(tail);
    }
    text
}

/// Attempt to tell the agent in `dir` about the failure via `aigit agent tell`.
pub fn send_tell(repo: &Repo, dir: &str, text: &str) -> TellOutcome {
    let result = Command::new(aigit_exe())
        .args([
            "agent",
            "tell",
            "--dir",
            dir,
            "--key",
            TELL_KEY,
            "--interrupt",
            "--text",
            text,
        ])
        .current_dir(&repo.common_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();

    match result {
        Ok(out) if out.status.success() => TellOutcome::Delivered(dir.to_string()),
        Ok(out) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout)
            );
            let reason = if combined.contains("aigit-agent")
                || combined.contains("不认识的命令")
                || combined.contains("usage")
            {
                "no_agent"
            } else {
                "tell_failed"
            };
            TellOutcome::Kept {
                dir: Some(dir.to_string()),
                reason,
                text: text.to_string(),
            }
        }
        Err(_) => TellOutcome::Kept {
            dir: Some(dir.to_string()),
            reason: "no_agent",
            text: text.to_string(),
        },
    }
}

/// Clear a previously delivered `aigit-test` message on `dir`, or replace it with
/// remaining failures if other blocks blamed on `dir` are still failing.
pub fn clear_or_update_tell(repo: &Repo, dir: &str, remaining_texts: &[String]) {
    if remaining_texts.is_empty() {
        let _ = Command::new(aigit_exe())
            .args(["agent", "tell", "--dir", dir, "--key", TELL_KEY, "--clear"])
            .current_dir(&repo.common_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        let joined = remaining_texts.join("\n\n---\n\n");
        let _ = send_tell(repo, dir, &joined);
    }
}
