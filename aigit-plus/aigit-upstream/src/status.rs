//! `aigit upstream status`：本机服务在不在、两边的主干、警报、还在等的落地请求；
//! 在服务器上另有信箱里没送到的信（`dir_gone`、跑失败的、还没取的）。

use crate::local::State;
use crate::mail::MailBox;
use crate::run::Runner;
use crate::{Result, daemon};
use aigit_plugin_kit::git::{Git, MAIN_REF};
use serde_json::{Value, json};

pub fn collect(git: &Git) -> Result<Value> {
    let remote = git
        .config("aigit-upstream.remote")?
        .filter(|r| !r.trim().is_empty());
    let state = State::open(&git.data_dir)?;
    let run = Runner::new(&git.common_dir);
    let mut alarms: Vec<Value> = state
        .alarms()?
        .into_iter()
        .map(|(kind, text, since)| json!({"kind": kind, "text": text, "since": since}))
        .collect();
    let requests: Vec<Value> = state
        .requests(&[
            "new",
            "sending",
            "sent",
            "settling",
            "noop",
            "canceling",
            "denied",
        ])?
        .into_iter()
        .map(|r| {
            json!({"entry": r.entry, "change": r.change, "version": r.version, "state": r.state,
                "server_entry": r.server_entry, "reason": r.reason})
        })
        .collect();
    let mail = if git.data_dir.join("upstream").join("mail.db").is_file() {
        let list = MailBox::open(&git.data_dir)?.undone()?;
        for m in &list {
            if matches!(m.state.as_str(), "failed" | "aborted" | "dir_gone") {
                let text = format!(
                    "信 {}（改动 {}，目录 {}）{}：{}",
                    m.id,
                    aigit_plugin_kit::short_id(&m.change),
                    m.path,
                    m.state,
                    m.result
                );
                alarms.push(json!({
                    "kind": format!("mail:{}:{}", m.state, m.id),
                    "text": text,
                    "since": m.created,
                    "dir": m.path,
                    "mail": m.id,
                    "change": m.change,
                    "state": m.state,
                }));
            }
        }
        list.iter().map(|m| m.to_json()).collect()
    } else {
        vec![]
    };
    let machine = crate::machine::resolve_machine_id(&state, &run)?;
    let upstream_merge_rules = state
        .meta(crate::machine::UPSTREAM_MERGE_RULES_KEY)?
        .filter(|s| !s.is_empty());
    let local_merge_rules = if remote.is_some() && upstream_merge_rules.is_some() {
        let info = run.request(&json!({"op": "main"}));
        info["merge_rules"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or(state
                .meta(crate::machine::MERGE_RULES_KEY)?
                .filter(|s| !s.is_empty()))
    } else {
        state
            .meta(crate::machine::MERGE_RULES_KEY)?
            .filter(|s| !s.is_empty())
    };
    if let (Some(local), Some(server)) = (&local_merge_rules, &upstream_merge_rules) {
        if local == server {
            alarms.retain(|a| a["kind"] != "merge_rules_mismatch");
        } else if !alarms.iter().any(|a| a["kind"] == "merge_rules_mismatch") {
            alarms.push(json!({
                "kind": "merge_rules_mismatch",
                "text": crate::machine::merge_rules_mismatch_text(local, server),
                "since": aigit_plugin_kit::now(),
            }));
        }
    }
    Ok(json!({
        "ok": true,
        "remote": remote,
        "running": daemon::running(git)?,
        "main": run.rev(MAIN_REF)?,
        "upstream_main": run.rev(crate::up::UPSTREAM_MAIN)?,
        "machine": machine,
        "merge_rules": local_merge_rules,
        "upstream_merge_rules": upstream_merge_rules,
        "last_ok": state.meta("last_ok")?.and_then(|s| s.parse::<i64>().ok()),
        "alarms": alarms,
        "requests": requests,
        "mail": mail,
        "held": [],
    }))
}

pub fn render(v: &Value) -> String {
    let mut out = vec![];
    match v["remote"].as_str() {
        Some(r) => out.push(format!("上游：远端 {r}")),
        None => out.push("没有配上游（aigit-upstream.remote），只在本机".to_string()),
    }
    match v["running"].as_u64() {
        Some(pid) => out.push(format!("本机服务在跑（进程 {pid}）")),
        None => out.push("本机服务没在跑".to_string()),
    }
    let short = |k: &str| {
        v[k].as_str()
            .map_or("-", aigit_plugin_kit::short_id)
            .to_string()
    };
    out.push(format!(
        "本机主干 {}，服务器主干（上次拉到的）{}",
        short("main"),
        short("upstream_main")
    ));
    for a in v["alarms"].as_array().into_iter().flatten() {
        out.push(format!("警报：{}", a["text"].as_str().unwrap_or("")));
    }
    for r in v["requests"].as_array().into_iter().flatten() {
        let state = match r["state"].as_str() {
            Some("new") => "还没送上去",
            Some("sending") => "送过、还没收到服务器的回答",
            Some("sent") => "在服务器上排队",
            Some("settling") => "服务器已落，等本机收尾",
            Some("noop") => "服务器判定没有改动，等本机结束",
            Some("canceling") => "服务器已取消，等本机取消",
            _ => "服务器没落，等本机退回",
        };
        out.push(format!("落地请求 {}：{state}", r["entry"]));
    }
    for m in v["mail"].as_array().into_iter().flatten() {
        out.push(format!(
            "信 {} 给机器 {} 的目录 {}：{} {}",
            m["id"],
            m["machine"]
                .as_str()
                .map_or("-", aigit_plugin_kit::short_id),
            m["dir"].as_str().unwrap_or(""),
            mail_state(m["state"].as_str().unwrap_or("")),
            m["result"].as_str().unwrap_or("")
        ));
    }
    out.join("\n")
}

/// 信的状态给人看的说法。
fn mail_state(state: &str) -> &str {
    match state {
        "new" => "还没送到",
        "taken" => "已被取走，等对方回报",
        "failed" => "跑失败了",
        "aborted" => "中断了（跑的时候本机服务被停掉，没有再跑）",
        "dir_gone" => "目录没了",
        other => other,
    }
}
