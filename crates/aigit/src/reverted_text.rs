//! Shared human-readable formatting for reverted landings across
//! `aigit status` (full list) and `aigit dirs --status` (per-directory summary).
use crate::text::{paths, s, short};
use crate::workdir::{self, items};
use serde_json::Value;

const MAX_REVERT_BODY_LINES: usize = 4;

/// Shared headline and body extraction for one reverted landing row.
fn reverted_row_parts(row: &Value) -> (String, String, String, String) {
    let landing = short(&row["landing"]);
    let revert_commit = short(&row["revert_commit"]);
    let title = match s(&row["title"]).trim() {
        "" => format!("落地 {landing}"),
        title => format!("“{title}”（落地 {landing}）"),
    };
    let (reason_title, reason_body) = if row["default_reason"] == true {
        (String::new(), String::new())
    } else {
        let (parsed_title, parsed_body) = workdir::split_reason_title_body(s(&row["reason"]));
        let body = match row.get("reason_body").and_then(Value::as_str) {
            Some(b) if !b.trim().is_empty() => b.to_string(),
            Some(_) => String::new(),
            None => parsed_body,
        };
        (parsed_title, body)
    };
    let reason = if reason_title.is_empty() {
        String::new()
    } else {
        format!("：{reason_title}")
    };
    (
        format!("{title} 被 {revert_commit} 撤回{reason}"),
        reason_body,
        landing,
        revert_commit,
    )
}

fn reverted_skipped_line(skipped: u64) -> Option<String> {
    (skipped > 0).then(|| format!("另有 {skipped} 条撤回记录的目标提交找不到，已跳过。"))
}

fn reverted_counts(r: &Value, listed: &[&Value]) -> (Vec<Value>, u64, u64) {
    let active: Vec<Value> = listed
        .iter()
        .filter(|row| row["superseded"] != true)
        .map(|row| (*row).clone())
        .collect();
    let shown_superseded = listed.len().saturating_sub(active.len()) as u64;
    let superseded_total = r["reverted_superseded"]
        .as_u64()
        .unwrap_or(shown_superseded)
        .max(shown_superseded);
    let total = r["reverted_total"]
        .as_u64()
        .unwrap_or(listed.len() as u64)
        .max(listed.len() as u64)
        .max(superseded_total);
    (active, total, superseded_total)
}

fn format_status_row(row: &Value, lines: &mut Vec<String>) {
    let (headline, reason_body, landing, revert_commit) = reverted_row_parts(row);
    let sep = if headline.ends_with('。') { "" } else { "。" };
    let files = paths(&row["files"]);
    lines.push(format!("  {headline}{sep}改到的文件：{files}"));
    let body_lines: Vec<&str> = reason_body
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty() && !l.starts_with("Aigit-"))
        .collect();
    for line in body_lines.iter().take(MAX_REVERT_BODY_LINES) {
        lines.push(format!("    {line}"));
    }
    if body_lines.len() > MAX_REVERT_BODY_LINES {
        let rest = body_lines.len() - MAX_REVERT_BODY_LINES;
        lines.push(format!(
            "    ……（另有 {rest} 行，完整说明见 git show {revert_commit}）"
        ));
    }
    let show_cmd = format!("git show {landing}");
    let body_already_guides = !landing.is_empty()
        && body_lines
            .iter()
            .take(MAX_REVERT_BODY_LINES)
            .any(|l| l.contains(&show_cmd));
    if !landing.is_empty() && !body_already_guides {
        lines.push(format!(
            "    原内容未丢：{show_cmd} 看原改动（要的话在新主干上重做）"
        ));
    }
}

/// Compact summary of reverted landings for one directory in `aigit dirs --status`,
/// using the exact same headline, superseded collapsing, and skipped wording as `aigit status`.
pub(crate) fn summary_lines(r: &Value) -> Vec<String> {
    let listed: Vec<&Value> = items(&r["reverted"]).collect();
    let skipped = r["reverted_skipped"].as_u64().unwrap_or(0);
    let (active, total, superseded_total) = reverted_counts(r, &listed);
    let active_total = total.saturating_sub(superseded_total);
    let mut lines = Vec::new();
    if let Some(first) = active.first() {
        let (headline, _, _, _) = reverted_row_parts(first);
        let count = if active_total == 1 {
            "共 1 次".to_string()
        } else {
            format!("共 {active_total} 次，最新")
        };
        lines.push(format!("被撤回的落地（{count}）：{headline}"));
        if superseded_total > 0 {
            lines.push(format!(
                "另有 {superseded_total} 次较早的撤回（之后已有新落地）"
            ));
        }
    } else if superseded_total > 0 {
        lines.push(format!(
            "之前有 {superseded_total} 次落地被撤回（之后已有新落地）"
        ));
    }
    lines.extend(reverted_skipped_line(skipped));
    lines
}

/// Full list of reverted landings for `aigit status`, newest revert first,
/// collapsing older reverts once this directory has landed newer work unless
/// `all_reverted` is true.
pub(crate) fn status_lines(r: &Value, all_reverted: bool) -> Vec<String> {
    let listed: Vec<&Value> = items(&r["reverted"]).collect();
    let skipped = r["reverted_skipped"].as_u64().unwrap_or(0);
    if listed.is_empty() && skipped == 0 {
        return vec![];
    }
    let mut lines = Vec::new();
    if !listed.is_empty() {
        if all_reverted {
            lines.push("这个目录被撤回的落地（最新的撤回在前）：".to_string());
            for row in &listed {
                format_status_row(row, &mut lines);
            }
            let more = r["reverted_total"]
                .as_u64()
                .map_or(0, |total| total.saturating_sub(listed.len() as u64));
            if more > 0 {
                lines.push(format!(
                    "另有 {more} 次，用 aigit status --all-reverted 看全部。"
                ));
            }
        } else {
            let (active, total, superseded_total) = reverted_counts(r, &listed);
            let active_total = total.saturating_sub(superseded_total);
            if active.is_empty() {
                if superseded_total > 0 {
                    lines.push(format!(
                        "这个目录之前有 {superseded_total} 次落地被撤回（之后已有新落地），用 aigit status --all 看全部。"
                    ));
                }
            } else {
                lines.push("这个目录被撤回的落地（最新的撤回在前）：".to_string());
                for row in &active {
                    format_status_row(row, &mut lines);
                }
                let active_more = active_total.saturating_sub(active.len() as u64);
                if active_more > 0 {
                    lines.push(format!(
                        "另有 {active_more} 次，用 aigit status --all-reverted 看全部。"
                    ));
                }
                if superseded_total > 0 {
                    lines.push(format!(
                        "另有 {superseded_total} 次较早的撤回（之后已有新落地），用 aigit status --all 看全部。"
                    ));
                }
            }
        }
    }
    lines.extend(reverted_skipped_line(skipped));
    lines
}
