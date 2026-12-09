//! `aigit upstream status` 给人看的文字排版（客户端与服务器全局视图）。

use crate::mail::MailState;
use serde_json::Value;

pub fn render(v: &Value) -> String {
    render_at(v, aigit_plugin_kit::now())
}

fn render_at(v: &Value, now: i64) -> String {
    let mut out = vec![];
    let role = v["role"].as_str().unwrap_or("");
    let short = |k: &str| {
        v[k].as_str()
            .map_or("-", aigit_plugin_kit::short_id)
            .to_string()
    };
    match role {
        "server" => {
            if v["installed"] == true {
                out.push("角色：服务器（已登记到 aigit.status）".to_string());
            } else {
                out.push("角色：服务器（未登记到 aigit.status）".to_string());
            }
            out.push(format!("服务器主干 {}", short("main")));
            render_server_machines(v, now, &mut out);
            render_server_queue(v, now, &mut out);
            render_mail_counts(v, &mut out);
        }
        "client" => {
            match v["remote"].as_str() {
                Some(r) => out.push(format!("上游：远端 {r}")),
                None => out.push("角色：客户端（缺少 aigit-upstream.remote 配置）".to_string()),
            }
            match v["running"].as_u64() {
                Some(pid) => out.push(format!("本机服务在跑（进程 {pid}）")),
                None => out.push("本机服务没在跑".to_string()),
            }
            out.push(format!(
                "本机主干 {}，服务器主干（上次拉到的）{}",
                short("main"),
                short("upstream_main")
            ));
        }
        _ => {
            out.push("没有配上游（aigit-upstream.remote），只在本机".to_string());
            out.push(format!("本机主干 {}", short("main")));
        }
    }
    for w in v["warnings"].as_array().into_iter().flatten() {
        if let Some(text) = w.as_str() {
            out.push(format!("警告：{text}"));
        }
    }
    for a in v["alarms"].as_array().into_iter().flatten() {
        out.push(format!("警报：{}", a["text"].as_str().unwrap_or("")));
    }
    for r in v["requests"].as_array().into_iter().flatten() {
        let state = match r["state"].as_str() {
            Some("waiting") => "在服务器上排队",
            Some("cancel_pending") => "等待服务器确认取消",
            Some("canceling") => "服务器已取消，正在取消",
            Some("denied") => "服务器没落，等本机退回",
            _ => "在服务器上排队",
        };
        if let Some(why) = r["blocked_by"].as_str() {
            let action = r["action"]
                .as_str()
                .unwrap_or("请运行 aigit upstream reset 对齐服务器主干后再同步");
            out.push(format!(
                "落地请求 {}：{state}（受 {why} 阻塞：{action}）",
                r["entry"]
            ));
        } else {
            out.push(format!("落地请求 {}：{state}", r["entry"]));
        }
    }
    for m in v["mail"].as_array().into_iter().flatten() {
        out.push(format!(
            "信 {} 给机器 {} 的目录 {}：{} {}",
            m["id"],
            m["machine"]
                .as_str()
                .map_or("-", aigit_plugin_kit::short_id),
            m["dir"].as_str().unwrap_or(""),
            MailState::label_of(m["state"].as_str().unwrap_or("")),
            m["result"].as_str().unwrap_or("")
        ));
    }
    out.join("\n")
}

fn render_server_machines(v: &Value, now: i64, out: &mut Vec<String>) {
    let machines = v["machines"].as_array().map_or(&[][..], Vec::as_slice);
    if machines.is_empty() {
        out.push("已接入机器：0 台".to_string());
        return;
    }
    let offline = machines.iter().filter(|m| m["offline"] == true).count();
    out.push(format!(
        "已接入机器：{} 台（其中掉线 {offline} 台）：",
        machines.len()
    ));
    for m in machines {
        let id = m["machine"]
            .as_str()
            .map_or("-", aigit_plugin_kit::short_id);
        let site = m["site"].as_str().unwrap_or("");
        let last_seen = m["last_seen"].as_i64().unwrap_or(0);
        let synced = if last_seen > 0 {
            format!("{}前同步", how_long(now.saturating_sub(last_seen)))
        } else {
            "从未同步".to_string()
        };
        let mode = if m["daemon"] == false {
            "按需"
        } else {
            "常驻"
        };
        let conn = if m["offline"] == true {
            "掉线"
        } else if m["daemon"] == false {
            "未掉线"
        } else {
            "在线"
        };
        out.push(format!("  {id}  {site}  {synced}  {mode}  {conn}"));
    }
}

fn render_server_queue(v: &Value, now: i64, out: &mut Vec<String>) {
    let queue = v["queue"].as_array().map_or(&[][..], Vec::as_slice);
    if queue.is_empty() {
        out.push("服务器队列：空".to_string());
        return;
    }
    let registered_ids: std::collections::HashSet<&str> = v["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["machine"].as_str())
        .collect();
    out.push(format!("服务器队列（{} 条）：", queue.len()));
    for e in queue {
        let raw_machine = e["machine"].as_str().unwrap_or("");
        let short_m = if raw_machine.is_empty() {
            "-"
        } else {
            aigit_plugin_kit::short_id(raw_machine)
        };
        let unregistered = e["registered"] == false
            || (e.get("registered").is_none()
                && !raw_machine.is_empty()
                && !registered_ids.contains(raw_machine));
        let machine = if unregistered {
            format!("{short_m}（已注销）")
        } else {
            short_m.to_string()
        };
        let entry = e["entry"].as_i64().unwrap_or(0);
        let kind = queue_kind(e["kind"].as_str().unwrap_or(""));
        let target = crate::up::LocalAsk::target_of(e);
        let ver = if target.is_empty() {
            "-"
        } else {
            aigit_plugin_kit::short_id(target)
        };
        let state = queue_state(e["state"].as_str().unwrap_or(""));
        let enqueued = e["enqueued"].as_i64().unwrap_or(0);
        let waited = if enqueued > 0 {
            format!("  排了 {}", how_long(now.saturating_sub(enqueued)))
        } else {
            String::new()
        };
        out.push(format!(
            "  {machine}  第 {entry} 号  {kind}  {ver}  {state}{waited}"
        ));
    }
}

fn render_mail_counts(v: &Value, out: &mut Vec<String>) {
    let Some(counts) = v["mail_counts"].as_object() else {
        return;
    };
    let total: i64 = counts.values().filter_map(Value::as_i64).sum();
    if total == 0 {
        out.push("信箱：空".to_string());
        return;
    }
    let mut parts: Vec<String> = MailState::ALL
        .iter()
        .map(|s| {
            format!(
                "{} {}",
                s.label(),
                counts.get(s.as_str()).and_then(Value::as_i64).unwrap_or(0)
            )
        })
        .collect();
    for (k, val) in counts {
        if MailState::parse(k).is_none() {
            let n = val.as_i64().unwrap_or(0);
            if n > 0 {
                parts.push(format!("未知({k}) {n}"));
            }
        }
    }
    out.push(format!("信箱：共 {total} 封（{}）", parts.join("、")));
}

fn queue_kind(kind: &str) -> &str {
    match kind {
        "land" => "落地",
        "revert" => "撤回",
        "rollback" => "退回",
        other => other,
    }
}

fn queue_state(state: &str) -> &str {
    match state {
        "queued" => "排队中",
        "asking" => "在问 hook",
        "landing" => "正在落地",
        "waiting" => "hook 说还要等",
        other => other,
    }
}

fn how_long(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        s if s < 60 => format!("{s} 秒"),
        s if s < 3600 => format!("{} 分钟", s / 60),
        s if s < 86_400 => match s % 3600 / 60 {
            0 => format!("{} 小时", s / 3600),
            m => format!("{} 小时 {m} 分钟", s / 3600),
        },
        s => match s % 86_400 / 3600 {
            0 => format!("{} 天", s / 86_400),
            h => format!("{} 天 {h} 小时", s / 86_400),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn how_long_formats_seconds_minutes_hours_days() {
        assert_eq!(how_long(0), "0 秒");
        assert_eq!(how_long(45), "45 秒");
        assert_eq!(how_long(125), "2 分钟");
        assert_eq!(how_long(7200), "2 小时");
        assert_eq!(how_long(3660), "1 小时 1 分钟");
        assert_eq!(how_long(86_400 * 3), "3 天");
        assert_eq!(how_long(86_400 * 2 + 3600 * 5), "2 天 5 小时");
    }

    #[test]
    fn render_at_prints_server_machines_queue_and_mail_counts() {
        let now = 2_000_000;
        let v = json!({
            "role": "server",
            "installed": true,
            "main": "1234567890abcdef",
            "machines": [
                {"machine": "aaaa1111bbbb2222", "site": "h1:/repo", "last_seen": now - 15, "daemon": true, "offline": false},
                {"machine": "cccc3333dddd4444", "site": "h2:/repo", "last_seen": now - 600, "daemon": true, "offline": true},
                {"machine": "eeee5555ffff6666", "site": "h3:/repo", "last_seen": now - 3600, "daemon": false, "offline": false},
            ],
            "queue": [
                {"machine": "aaaa1111bbbb2222", "entry": 7, "kind": "land", "version": "999988887777", "state": "queued", "enqueued": now - 30},
                {"machine": "cccc3333dddd4444", "entry": 8, "kind": "revert", "reverts": "111122223333", "state": "waiting", "enqueued": now - 180},
                {"machine": "eeee5555ffff6666", "entry": 9, "kind": "rollback", "to": "444455556666", "state": "asking", "enqueued": now - 7200},
            ],
            "mail_counts": {"new": 2, "taken": 1, "done": 5, "failed": 1, "aborted": 0, "dir_gone": 0},
            "warnings": [],
            "alarms": [],
            "requests": [],
            "mail": [],
        });
        let text = render_at(&v, now);
        assert!(
            text.contains("已接入机器：3 台（其中掉线 1 台）："),
            "{text}"
        );
        assert!(
            text.contains("  aaaa1111  h1:/repo  15 秒前同步  常驻  在线"),
            "{text}"
        );
        assert!(
            text.contains("  cccc3333  h2:/repo  10 分钟前同步  常驻  掉线"),
            "{text}"
        );
        assert!(
            text.contains("  eeee5555  h3:/repo  1 小时前同步  按需  未掉线"),
            "{text}"
        );
        assert!(text.contains("服务器队列（3 条）："), "{text}");
        assert!(
            text.contains("  aaaa1111  第 7 号  落地  99998888  排队中  排了 30 秒"),
            "{text}"
        );
        assert!(
            text.contains("  cccc3333  第 8 号  撤回  11112222  hook 说还要等  排了 3 分钟"),
            "{text}"
        );
        assert!(
            text.contains("  eeee5555  第 9 号  退回  44445555  在问 hook  排了 2 小时"),
            "{text}"
        );
        assert!(
            text.contains("信箱：共 9 封（待领 2、已取 1、完成 5、失败 1、中断 0、目录没了 0）"),
            "{text}"
        );
    }

    #[test]
    fn render_at_marks_unregistered_machine_and_matches_local_ask_target() {
        let now = 2_000_000;
        let v = json!({
            "role": "server",
            "installed": true,
            "main": "1234567890abcdef",
            "machines": [],
            "queue": [
                {"machine": "aaaa1111bbbb2222", "registered": false, "entry": 7, "kind": "revert", "reverts": null, "version": "deadbeef1234", "state": "queued", "enqueued": now - 10},
            ],
            "mail_counts": {},
            "warnings": [],
            "alarms": [],
            "requests": [],
            "mail": [],
        });
        let text = render_at(&v, now);
        assert!(text.contains("aaaa1111（已注销）"), "{text}");
        assert!(
            !text.contains("deadbeef"),
            "revert 目标只认 reverts，不得回退到 version：{text}"
        );
    }
}
