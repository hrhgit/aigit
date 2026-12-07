//! Interactions with `aigit` CLI (`aigit dirs --json`, `aigit agent tell`).

use crate::git::{Repo, short_id};
use crate::state::StateDb;
use serde_json::Value;
use std::ffi::OsString;
use std::process::{Command, Stdio};

pub const TELL_KEY: &str = "aigit-test";

#[derive(Debug, Clone)]
pub struct WorkDirInfo {
    pub dir: String,
    pub branch: Option<String>,
    pub change: Option<String>,
}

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

/// Call `aigit dirs --json` for this repository.
pub fn list_dirs(repo: &Repo) -> Option<Vec<WorkDirInfo>> {
    let out = Command::new(aigit_exe())
        .args(["--json", "dirs"])
        .current_dir(&repo.common_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: Value = serde_json::from_slice(&out.stdout).ok()?;
    let arr = val.get("dirs")?.as_array()?;
    let mut dirs = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(dir) = item.get("dir").and_then(Value::as_str) else {
            continue;
        };
        dirs.push(WorkDirInfo {
            dir: dir.to_string(),
            branch: item
                .get("branch")
                .and_then(Value::as_str)
                .map(str::to_string),
            change: item
                .get("change")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    }
    Some(dirs)
}

/// Snapshot current `change -> dir` mappings into `state.db` so we can still
/// locate a work directory even if `aigit land` closes the change shortly after.
pub fn snapshot_change_dirs(repo: &Repo, db: &StateDb) {
    let Some(dirs) = list_dirs(repo) else {
        return;
    };
    for d in dirs {
        if let Some(change) = d.change {
            let _ = db.remember_change_dir(&change, &d.dir);
        }
    }
}

/// Resolve the active work directory for `change_id` using live `aigit dirs --json`,
/// falling back to a previously observed mapping only if that directory is still alive.
pub fn find_dir_for_change(repo: &Repo, db: &StateDb, change_id: &str) -> Option<String> {
    let dirs = list_dirs(repo)?;
    for d in &dirs {
        if let Some(ch) = &d.change {
            let _ = db.remember_change_dir(ch, &d.dir);
        }
    }
    if let Some(found) = dirs.iter().find(|d| d.change.as_deref() == Some(change_id)) {
        return Some(found.dir.clone());
    }
    let remembered = db.lookup_change_dir(change_id).ok().flatten()?;
    if dirs.iter().any(|d| d.dir == remembered) {
        return Some(remembered);
    }
    None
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
