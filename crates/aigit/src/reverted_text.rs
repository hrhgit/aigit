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

/// Compact summary of reverted landings for one directory in `aigit dirs --status`,
/// using the exact same headline and skipped wording as `aigit status`.
pub(crate) fn summary_lines(r: &Value) -> Vec<String> {
    let listed: Vec<&Value> = items(&r["reverted"]).collect();
    let skipped = r["reverted_skipped"].as_u64().unwrap_or(0);
    let mut lines = Vec::new();
    if let Some(first) = listed.first() {
        let total = r["reverted_total"]
            .as_u64()
            .unwrap_or(listed.len() as u64)
            .max(listed.len() as u64);
        let (headline, _, _, _) = reverted_row_parts(first);
        let count = if total == 1 {
            "共 1 次".to_string()
        } else {
            format!("共 {total} 次，最新")
        };
        lines.push(format!("被撤回的落地（{count}）：{headline}"));
    }
    lines.extend(reverted_skipped_line(skipped));
    lines
}

/// Full list of reverted landings for `aigit status`, newest revert first,
/// with body lines, `git show` recovery hint, overflow notice, and skipped count.
pub(crate) fn status_lines(r: &Value) -> Vec<String> {
    let listed: Vec<&Value> = items(&r["reverted"]).collect();
    let skipped = r["reverted_skipped"].as_u64().unwrap_or(0);
    if listed.is_empty() && skipped == 0 {
        return vec![];
    }
    let mut lines = Vec::new();
    if !listed.is_empty() {
        lines.push("这个目录被撤回的落地（最新的撤回在前）：".to_string());
        for row in &listed {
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
            if !landing.is_empty() {
                lines.push(format!(
                    "    原内容未丢：git show {landing} 看原改动（要的话在新主干上重做）"
                ));
            }
        }
        let more = r["reverted_total"]
            .as_u64()
            .map_or(0, |total| total.saturating_sub(listed.len() as u64));
        if more > 0 {
            lines.push(format!(
                "另有 {more} 次，用 aigit status --all-reverted 看全部。"
            ));
        }
    }
    lines.extend(reverted_skipped_line(skipped));
    lines
}
