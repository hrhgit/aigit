//! Human-readable Chinese text rendering for `aigit test status`.

use crate::engine::describe_problem;
use crate::git::short_id;
use crate::status::{FailureInfo, FailureItemInfo, StatusReport};
use std::collections::BTreeMap;

/// Render human-readable Chinese status text, grouping failure items by culprit commit.
pub fn render_text(s: &StatusReport) -> String {
    let mut lines = vec![format!(
        "aigit-test（模式：{}，{}）",
        s.mode,
        s.registration.format_status()
    )];
    if let Some(fast) = &s.fast {
        for check in &fast.checks {
            let result = if check.passed { "通过" } else { "失败" };
            let mut line = format!(
                "快速编译 {} {}：{result}",
                short_id(&fast.main),
                check.block
            );
            if let Some(dir) = &check.dir {
                line.push_str(&format!("，负责目录 {dir}"));
            }
            lines.push(line);
        }
    }
    if let Some(shared) = &s.shared {
        let state = match shared.state.as_str() {
            "settled" => "已复用本次主干结论",
            "publishing" => "本机运行并发布结论",
            "different_suite" => "测试定义不同，等待匹配的结论",
            "different_environment" => "测试环境不同，等待匹配的结论",
            "unverified" => "运行机尚未测出结论",
            _ => "等待当前主干的测试结论",
        };
        lines.push(format!(
            "运行机 {}（{}）  {state}",
            shared.runner, shared.environment
        ));
    }
    if let Some(notice) = &s.notice {
        lines.push(format!("提示：{notice}"));
    }
    let short = |v: &Option<String>| v.as_deref().map_or("无", short_id).to_string();
    lines.push(format!(
        "主干：{}  上次测过：{}  上次通过：{}",
        short(&s.main),
        short(&s.last_tested),
        short(&s.last_passed)
    ));
    lines.push(match &s.running {
        Some(r) => format!(
            "正在运行：{} 块 {}（提交 {}，pid {}）",
            r.phase,
            r.block,
            short_id(&r.commit),
            r.pid
        ),
        None => "正在运行：无".to_string(),
    });
    let mut untested = format!("攒着没测的落地：{}", s.untested.count);
    if s.untested.count > 0 {
        let preview: Vec<&str> = s
            .untested
            .commits
            .iter()
            .take(5)
            .map(|c| short_id(c))
            .collect();
        untested.push_str(&format!("（{}）", preview.join(", ")));
    }
    if let Some(until) = s.rest_until {
        let minutes = (until - crate::now()).max(0) / 60 + 1;
        untested.push_str(&format!("，约 {minutes} 分钟后一起测"));
    }
    lines.push(untested);

    if !s.failures.is_empty() {
        lines.push("已知的失败：".to_string());
    }
    for f in &s.failures {
        render_failure_block(f, &mut lines);
    }
    if !s.held.is_empty() {
        lines.push("还没交到 agent 手里的话：".to_string());
    }
    for m in &s.held {
        lines.push(format!("  - [{} / {}] {}", m.block, m.reason, m.text));
    }
    if !s.alarms.is_empty() {
        lines.push("警报：".to_string());
    }
    for a in &s.alarms {
        lines.push(format!("  - {}", a.text));
    }
    lines.join("\n")
}

fn render_failure_block(f: &FailureInfo, lines: &mut Vec<String>) {
    let culprit = f.culprit.as_ref();
    let commit = culprit.map(|c| c.commit.as_str());
    let mut row = format!(
        "  - {}",
        describe_problem(&f.block, &f.state, f.timed_out, commit)
    );
    if let Some(ch) = culprit.and_then(|c| c.change.as_deref()) {
        row.push_str(&format!("，改动 {}", short_id(ch)));
    }
    if let Some(dir) = culprit.and_then(|c| c.dir.as_deref()) {
        row.push_str(&format!("，目录 {dir}"));
    }
    if f.subsequent_failures > 0 {
        row.push_str(&format!("，之后又测了 {} 次仍失败", f.subsequent_failures));
    }
    if f.unverified {
        row.push_str("，待复核（没在最近测的主干上确认，下一轮 part 测试会再核实）");
    }
    if !f.failed_tests.is_empty() {
        let preview: Vec<&str> = f.failed_tests.iter().take(5).map(String::as_str).collect();
        let extra = if f.failed_tests.len() > 5 {
            format!(" 等 {} 个", f.failed_tests.len())
        } else {
            String::new()
        };
        row.push_str(&format!("，失败测试：{}{extra}", preview.join(", ")));
    }
    lines.push(row);

    if f.items.is_empty() || (f.items.len() == 1 && f.items[0].kind == "block") {
        return;
    }

    // Group items by culprit commit, then unresolved / flaky / pending / unknown.
    let mut by_culprit: BTreeMap<&str, Vec<&FailureItemInfo>> = BTreeMap::new();
    let mut unresolved: Vec<&FailureItemInfo> = Vec::new();
    let mut flaky: Vec<&FailureItemInfo> = Vec::new();
    let mut pending: Vec<&FailureItemInfo> = Vec::new();
    let mut unknown: Vec<&FailureItemInfo> = Vec::new();

    for item in &f.items {
        if let Some(c) = item.culprit.as_deref()
            && item.state == "failing"
        {
            by_culprit.entry(c).or_default().push(item);
        } else {
            match item.state.as_str() {
                "unresolved" => unresolved.push(item),
                "flaky" => flaky.push(item),
                "pending" => pending.push(item),
                _ => unknown.push(item),
            }
        }
    }

    for (commit, group) in by_culprit {
        let dir = group
            .iter()
            .find_map(|i| i.dir.as_deref())
            .map(|d| format!("（目录 {d}）"))
            .unwrap_or_default();
        lines.push(format!(
            "    来源 {}{dir}：{}",
            short_id(commit),
            format_item_names(&group)
        ));
    }
    for item in unresolved {
        let cands: Vec<&str> = item.candidates.iter().map(|c| short_id(c)).collect();
        lines.push(format!(
            "    候选 {}：{}",
            cands.join(", "),
            item_label(item)
        ));
    }
    if !flaky.is_empty() {
        lines.push(format!("    时好时坏：{}", format_item_names(&flaky)));
    }
    if !pending.is_empty() {
        lines.push(format!("    尚未查来源：{}", format_item_names(&pending)));
    }
    if !unknown.is_empty() {
        lines.push(format!("    未知来源：{}", format_item_names(&unknown)));
    }
}

fn item_label(item: &FailureItemInfo) -> String {
    match item.path.as_deref() {
        Some(path) if item.kind == "compile" => format!("{} ({path})", item.name),
        _ => item.name.clone(),
    }
}

fn format_item_names(items: &[&FailureItemInfo]) -> String {
    let shown: Vec<String> = items.iter().take(5).map(|i| item_label(i)).collect();
    if items.len() > 5 {
        format!("{} 等 {} 条", shown.join(", "), items.len())
    } else {
        shown.join(", ")
    }
}
