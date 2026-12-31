//! 渲染给人看的 `aigit multi status` 文字输出及统一的机器数量格式。

use crate::alarms::NOT_RUNNING_TEXT;
use crate::trunk::Relation;
use crate::{format_age, format_duration, now, short_id};
use serde_json::Value;

/// 全包唯一的机器数量格式化：`共 N 台（含本机）`，有已注销时另列 `已注销 M 台`。
pub(crate) fn format_machine_counts(active: usize, forgotten: usize) -> String {
    if forgotten > 0 {
        format!("共 {active} 台（含本机），已注销 {forgotten} 台")
    } else {
        format!("共 {active} 台（含本机）")
    }
}

/// 把 `status::collect` 返回的 JSON 渲染成人可读文本。
pub fn render(report: &Value) -> String {
    if report["installed"] != true {
        let mut lines =
            vec!["aigit-multi：未接上远端（运行 aigit multi install <远端> 启用）".into()];
        lines.extend(local_record_line(report));
        return lines.join("\n");
    }
    let now_secs = now();
    let mut lines = vec![render_headline(report, now_secs)];
    render_daemon_section(report, now_secs, &mut lines);
    if let Some(subscriptions) = report["subscriptions"].as_object() {
        for (name, status) in subscriptions {
            let detail = if let Some(version) = status["incompatible_protocol"].as_u64() {
                format!(
                    "服务器订阅协议 {version} 不兼容，需要协议 {}，请升级服务器。当前轮询",
                    aigit_multi_kit::notify::PROTOCOL
                )
            } else if status["invalid_batch"] == true {
                match status["error"].as_str() {
                    Some(error) => format!("增量核对失败，已改用普通拉取：{error}"),
                    None => "增量核对失败，已改用普通拉取".into(),
                }
            } else if let Some(since) = status["receiving_since"].as_i64() {
                format!("正在接收一批变化，已经 {} 秒", (now_secs - since).max(0))
            } else {
                match status["mode"].as_str() {
                    Some("listening") => "已订阅变化和对象".into(),
                    Some("poll") => "按间隔轮询".into(),
                    Some("connecting") => "正在订阅".into(),
                    _ => "订阅不可用，正在轮询".into(),
                }
            };
            lines.push(format!("{name}：{detail}"));
        }
    }
    if let Some(sources) = report["sources"].as_object() {
        for (name, source) in sources {
            let count = source["selected"].as_array().map_or(0, Vec::len);
            let detail = source["error"]
                .as_str()
                .map_or_else(|| format!("本轮采用 {count} 台机器的现状单"), String::from);
            lines.push(format!("只拉来源 {name}：{detail}"));
        }
    }
    if let Some(check) = report["check"].as_object()
        && check["decision"] == "pending"
    {
        let commit = short_id(check["commit"].as_str().unwrap_or(""));
        lines.push(format!(
            "正在等提交 {commit} 的推前检查。{}",
            check["detail"].as_str().unwrap_or("")
        ));
    }
    render_trunk_section(report, &mut lines);
    lines.extend(local_record_line(report));
    render_recent_yields_line(report, now_secs, &mut lines);
    render_machines_section(report, now_secs, &mut lines);
    render_lists_and_alarms(report, &mut lines);
    lines.join("\n")
}

fn local_record_line(report: &Value) -> Option<String> {
    let gap = report["local_record"]["gap"].as_u64()?;
    let unknown = report["local_record"]["unknown"].as_u64()?;
    (gap > 0 || unknown > 0)
        .then(|| format!("本机有 {gap} 个目录有未记改动，{unknown} 个目录未能核对。"))
}

fn render_daemon_section(report: &Value, now_secs: i64, lines: &mut Vec<String>) {
    let paused = report["paused"] == true;
    let running = report["running"] == true;
    let in_progress = report["current_round"].is_object();

    let daemon_state = if paused {
        "已停（aigit multi start 恢复）".to_string()
    } else if running && in_progress {
        "运行中（这一轮进行中）".to_string()
    } else if running {
        "运行中".to_string()
    } else {
        format!("未运行（{NOT_RUNNING_TEXT}）")
    };
    let round_desc = if let Some(lr) = report["last_round"].as_object() {
        let ms = lr["ms"].as_u64().unwrap_or(0);
        let at = lr["at"].as_i64().unwrap_or(0);
        if lr["ok"] == true {
            format!("上一轮：{}，耗时 {ms} ms", format_age(now_secs, at))
        } else {
            let err = lr["error"].as_str().unwrap_or("未知错误");
            if lr["error_code"].as_str() == Some("center") {
                format!(
                    "同步程序连不上本机中心：{err}（{}）",
                    format_age(now_secs, at)
                )
            } else {
                format!("上一轮失败（{}，{ms} ms）：{err}", format_age(now_secs, at))
            }
        }
    } else {
        "上一轮：还没跑过".to_string()
    };
    lines.push(format!("同步程序：{daemon_state}；{round_desc}"));

    if report["daemon_outdated"] == true {
        let running_ver = report["daemon_version"].as_str().unwrap_or("");
        let current_ver = report["version"].as_str().unwrap_or("");
        lines.push(format!(
            "同步程序还在跑旧版本，下一轮会自己换（运行中：{running_ver}，当前：{current_ver}）"
        ));
    }

    if let Some(cr) = report["current_round"].as_object()
        && cr["stuck"] == true
    {
        let elapsed = cr["elapsed_secs"].as_i64().unwrap_or(0);
        let limit = cr["timeout_secs"].as_u64().unwrap_or(0);
        lines.push(format!(
            "当前一轮：已运行 {}（超过超时上限 {limit} 秒，可能卡住）",
            format_duration(elapsed)
        ));
    }

    if let Some(since) = report["offline_since"].as_i64() {
        lines.push(format!(
            "离线：已离线 {}",
            format_duration(now_secs - since)
        ));
    }
}

fn render_trunk_section(report: &Value, lines: &mut Vec<String>) {
    let Some(trunk) = report["trunk"].as_object() else {
        return;
    };
    let running = report["running"] == true;
    let local = short_id(trunk["local"].as_str().unwrap_or(""));
    let shared = trunk["shared"].as_str().map(short_id).unwrap_or("<无>");
    let synced = trunk["synced_shared"]
        .as_str()
        .map(short_id)
        .unwrap_or("<无>");
    let raw_rel = trunk["relation"].as_str().unwrap_or("");
    let rel = if raw_rel == "same" && !running {
        "上次同步时一样"
    } else {
        Relation::label_zh(raw_rel)
    };
    lines.push(format!(
        "主干：本机 {local}，共有 {shared}（{rel}），上次合上 {synced}"
    ));
    if let Some(pending) = trunk["pending_yield_rollbacks"].as_array()
        && !pending.is_empty()
    {
        lines.push(format!("排着的让路退回（{} 条）：", pending.len()));
        for item in pending {
            let entry = item["entry"].as_i64().unwrap_or(0);
            let to = short_id(item["to"].as_str().unwrap_or(""));
            let st = item["state"].as_str().unwrap_or("");
            lines.push(format!("  - 条目 #{entry}（退回到 {to}，{st}）"));
        }
    }
}

fn render_headline(report: &Value, now_secs: i64) -> String {
    let remote = report["remote"].as_str().unwrap_or("");
    let versions = report["versions"] == true;
    let paused = report["paused"] == true;
    let running = report["running"] == true;
    let mut head = vec![format!("多机：{remote}")];
    if versions {
        let (active, forgotten) = count_status_machines(report);
        head.push(format_machine_counts(active, forgotten));
        if report["drafts"] == false {
            head.push("草稿同步已停用".to_string());
        }
    }
    if paused {
        head.push("已停".to_string());
    } else if let Some(since) = report["offline_since"].as_i64() {
        head.push(format!("离线 {}", format_duration(now_secs - since)));
    } else if let Some(lr) = report["last_round"].as_object() {
        if lr["ok"] == true {
            let at = lr["at"].as_i64().unwrap_or(0);
            head.push(format!("{}同步过", format_age(now_secs, at)));
        } else if lr["error_code"].as_str() == Some("center") {
            head.push("连不上本机中心".to_string());
        } else {
            head.push("上一轮同步失败".to_string());
        }
    } else {
        head.push("还没同步过".to_string());
    }

    let mut parts = vec![head.join("，")];
    if let Some(cr) = report["current_round"].as_object() {
        if cr["stuck"] == true {
            let elapsed = cr["elapsed_secs"].as_i64().unwrap_or(0);
            parts.push(format!("本轮已卡住 {}", format_duration(elapsed)));
        } else {
            parts.push("这一轮进行中".to_string());
        }
    }
    let unshared = report["trunk"]["unshared_landings"].as_u64().unwrap_or(0);
    if unshared > 0 {
        let has_trunk_alarm = report["alarms"].as_array().is_some_and(|arr| {
            arr.iter().any(|a| {
                matches!(
                    a["kind"].as_str(),
                    Some("main_conflict" | "remote_rewritten")
                )
            })
        });
        if running && !paused && report["offline_since"].is_null() && !has_trunk_alarm {
            parts.push(format!(
                "本机有 {unshared} 次落地还没进共有主干（等下一轮推上去）"
            ));
        } else {
            parts.push(format!("本机有 {unshared} 次落地还没进共有主干"));
        }
    }
    match report["trunk"]["relation"].as_str() {
        Some("behind") => parts.push("主干本机在后".to_string()),
        Some("diverged") => parts.push("主干分叉".to_string()),
        _ => {}
    }
    let pending_n = report["trunk"]["pending_yield_rollbacks"]
        .as_array()
        .map_or(0, Vec::len);
    if pending_n > 0 {
        parts.push(format!("有 {pending_n} 条让路退回正在排队"));
    }
    let waiting_n = report["waiting"].as_array().map_or(0, Vec::len);
    if waiting_n > 0 {
        parts.push(format!("{waiting_n} 个别的机器的改动在等主干"));
    }
    parts.join("；")
}

fn count_status_machines(report: &Value) -> (usize, usize) {
    let Some(arr) = report["machines"].as_array() else {
        return (0, 0);
    };
    let mut active = 0usize;
    let mut forgotten = 0usize;
    for m in arr {
        if m["missing_on_remote"] == true {
            continue;
        }
        if m["forgotten"] == true {
            forgotten += 1;
        } else {
            active += 1;
        }
    }
    (active, forgotten)
}

fn render_recent_yields_line(report: &Value, now_secs: i64, lines: &mut Vec<String>) {
    let Some(yields) = report["recent_yields"].as_array() else {
        return;
    };
    let Some(first) = yields.first() else {
        return;
    };
    let landing = short_id(first["landing"].as_str().unwrap_or(""));
    if landing.is_empty() {
        return;
    }
    let age = format_age(now_secs, first["at"].as_i64().unwrap_or(now_secs));
    let where_desc = match first["dir"].as_str().filter(|s| !s.is_empty()) {
        Some(dir) => format!("目录 {dir}，{age}"),
        None => age,
    };
    if yields.len() == 1 {
        lines.push(format!(
            "近期让路：落地 {landing}（{where_desc}）因冲突已撤下；git show {landing} 看原改动"
        ));
    } else {
        lines.push(format!(
            "近期让路：落地 {landing}（{where_desc}）等 {} 次被成段撤下，其中可能含后续独立落地。此处最多列 10 次，git show {landing} 看原改动",
            yields.len()
        ));
    }
}

/// `aigit multi machines` 的文字输出，和 `status` 里的机器一段一样。
pub fn render_machines(report: &Value) -> String {
    let mut lines = Vec::new();
    render_machines_section(report, now(), &mut lines);
    if lines.is_empty() {
        lines.push("没有机器：多机同步没启用，或只共用主干".into());
    }
    lines.join("\n")
}

fn render_machines_section(report: &Value, now_secs: i64, lines: &mut Vec<String>) {
    let Some(machines) = report["machines"].as_array() else {
        return;
    };
    if machines.is_empty() {
        return;
    }
    lines.push("机器：".to_string());
    let quiet = crate::alarms::quiet_machines(machines);
    for m in machines {
        let id = short_id(m["machine"].as_str().unwrap_or(""));
        let name = m["name"].as_str().unwrap_or("");
        let written = m["written"].as_i64().unwrap_or(0);
        let changes = m["changes"].as_u64().unwrap_or(0);
        let mut tags = Vec::new();
        if m["self"] == true {
            tags.push("本机");
        }
        if m["forgotten"] == true {
            tags.push("已注销");
        }
        if m["missing_on_remote"] == true {
            tags.push("远端上不见了");
        }
        if m["stale"] == true {
            tags.push("很久没来");
        }
        let tag_s = if tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", tags.join("，"))
        };
        lines.push(format!(
            "  - {name}（{id}）{tag_s}：{}，{changes} 个改动",
            format_age(now_secs, written)
        ));
        // 不进警报的项在这里照常列出（`multi machines` 的报告里没有 `last_round`）。
        let machine = m["machine"].as_str().unwrap_or("");
        for e in report["last_round"]["peer_errors"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if e["machine"] == machine
                && crate::alarms::is_quiet(e["code"].as_str(), machine, &quiet)
            {
                lines.push(format!("      {}", e["text"].as_str().unwrap_or("")));
            }
        }
    }
}

fn render_lists_and_alarms(report: &Value, lines: &mut Vec<String>) {
    if let Some(waiting) = report["waiting"].as_array()
        && !waiting.is_empty()
    {
        lines.push(format!("{} 个别的机器的改动在等主干：", waiting.len()));
        for w in waiting {
            lines.push(format!(
                "  - 改动 {}（机器 {}，版本 {}，等基线 {}）",
                short_id(w["change"].as_str().unwrap_or("")),
                short_id(w["machine"].as_str().unwrap_or("")),
                short_id(w["commit"].as_str().unwrap_or("")),
                short_id(w["base"].as_str().unwrap_or("")),
            ));
        }
    }
    if let Some(closed_here) = report["closed_here"].as_array()
        && !closed_here.is_empty()
    {
        lines.push("这些外机改动在本机已关闭，后续版本会跳过：".to_string());
        for c in closed_here {
            lines.push(format!(
                "  - 改动 {}（机器 {}）",
                short_id(c["change"].as_str().unwrap_or("")),
                short_id(c["machine"].as_str().unwrap_or("")),
            ));
        }
    }
    if let Some(alarms) = report["alarms"].as_array()
        && !alarms.is_empty()
    {
        lines.push("警报：".to_string());
        for a in alarms {
            let kind = a["kind"].as_str().unwrap_or("");
            let text = a["text"].as_str().unwrap_or("");
            lines.push(format!("  - [{kind}] {text}"));
        }
    }
}
