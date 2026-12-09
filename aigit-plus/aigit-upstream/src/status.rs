//! `aigit upstream status`：按明确角色（`client`/`server`/`none`）展示本机服务、两边主干、
//! 警报、还在等的落地请求、信箱与已接入机器。

use crate::config::{Config, alarm_elapsed};
use crate::db::truncate_utf8;
use crate::local::State;
use crate::mail::{MAX_ALARM_RESULT_BYTES, MailBox, MailState, mail_alarm_kind};
use crate::role::{self, Need, Role};
use crate::run::Runner;
use crate::server_state::ServerState;
use crate::{Result, daemon};
use aigit_plugin_kit::git::{Git, MAIN_REF};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Default)]
struct StatusFields {
    requests: Vec<Value>,
    mail: Vec<Value>,
    machines: Vec<Value>,
    machine: Option<String>,
    local_merge_rules: Option<String>,
    upstream_merge_rules: Option<String>,
    last_ok: Option<i64>,
    upstream_main: Option<String>,
}

pub fn collect(git: &Git) -> Result<Value> {
    let cfg = Config::load(git)?;
    collect_with_config(git, &cfg)
}

/// 同 [`collect`]，复用单次读出的配置快照（不再起 `git config`）。
pub fn collect_with_config(git: &Git, cfg: &Config) -> Result<Value> {
    role::check(cfg, Need::Any)?;
    let role_info = &cfg.role;
    let run = Runner::new(&git.common_dir);
    let now = aigit_plugin_kit::now();
    let alarm_after = cfg.alarm_after()?;

    let mut alarms: Vec<Value> = role_info
        .conflicts
        .iter()
        .map(|(kind, text)| json!({"kind": kind, "text": text, "since": now}))
        .collect();

    let f = match role_info.role {
        Role::Client => collect_client_fields(git, &run, role_info.remote.is_some(), &mut alarms)?,
        Role::Server => collect_server_fields(git, &run, alarm_after, &mut alarms)?,
        Role::Standalone => StatusFields {
            machine: read_live_machine_id(&run),
            ..Default::default()
        },
    };

    let running = if role_info.role == Role::Client {
        daemon::running(git)?
    } else {
        None
    };

    Ok(json!({
        "ok": true,
        "role": role_info.role.as_str(),
        "installed": role_info.installed,
        "remote": role_info.remote,
        "running": running,
        "main": run.rev(MAIN_REF)?,
        "upstream_main": f.upstream_main,
        "machine": f.machine,
        "merge_rules": f.local_merge_rules,
        "upstream_merge_rules": f.upstream_merge_rules,
        "last_ok": f.last_ok,
        "warnings": role_info.warnings,
        "alarms": alarms,
        "requests": f.requests,
        "mail": f.mail,
        "machines": f.machines,
        "held": [],
    }))
}

fn collect_client_fields(
    git: &Git,
    run: &Runner,
    has_remote: bool,
    alarms: &mut Vec<Value>,
) -> Result<StatusFields> {
    let mut f = StatusFields::default();
    let st = State::open_readonly(&git.data_dir)?;
    let mut cached_machine = None;
    if let Some(st) = st.as_ref() {
        for (kind, text, since) in st.alarms()? {
            alarms.push(json!({"kind": kind, "text": text, "since": since}));
        }
        collect_local_mail_alarms(st, alarms)?;
        cached_machine = st
            .meta(crate::machine::MACHINE_KEY)?
            .filter(|s| !s.is_empty());
        let (l, u) = collect_merge_rules(st, run, has_remote, alarms)?;
        f.local_merge_rules = l;
        f.upstream_merge_rules = u;
        f.last_ok = st.meta("last_ok")?.and_then(|s| s.parse::<i64>().ok());
    }
    f.machine = cached_machine.or_else(|| read_live_machine_id(run));
    let stuck_kind = stuck_settling_reason(alarms);
    f.requests = collect_client_requests(st.as_ref(), run, f.machine.as_deref(), stuck_kind)?;
    f.upstream_main = if has_remote {
        run.rev(crate::up::UPSTREAM_MAIN)?
    } else {
        None
    };
    Ok(f)
}

fn collect_server_fields(
    git: &Git,
    run: &Runner,
    alarm_after: Duration,
    alarms: &mut Vec<Value>,
) -> Result<StatusFields> {
    let mail = collect_mail_status(git, alarm_after, alarms)?;
    let (machines, cached_srv_machine) = collect_server_status(git, alarm_after, alarms)?;
    let machine = match cached_srv_machine {
        Some(id) => Some(id),
        None => State::open_readonly(&git.data_dir)?
            .and_then(|st| st.meta(crate::machine::MACHINE_KEY).ok().flatten())
            .filter(|s| !s.is_empty())
            .or_else(|| read_live_machine_id(run)),
    };
    Ok(StatusFields {
        mail,
        machines,
        machine,
        ..Default::default()
    })
}

fn read_live_machine_id(run: &Runner) -> Option<String> {
    let info = run.request(&json!({"op": "main"}));
    info["machine"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn stuck_settling_reason(alarms: &[Value]) -> Option<&'static str> {
    crate::alarms::divergence_kinds().find(|&kind| alarms.iter().any(|a| a["kind"] == kind))
}

fn collect_client_requests(
    state: Option<&State>,
    run: &Runner,
    machine_id: Option<&str>,
    stuck_kind: Option<&'static str>,
) -> Result<Vec<Value>> {
    let got = run.request(&json!({"op": "queue", "all": false}));
    if got["ok"] != true {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for e in got["entries"].as_array().into_iter().flatten() {
        if e["state"] != "waiting" || e["detail"]["by"] != crate::NAME {
            continue;
        }
        let Ok(ask) = crate::up::LocalAsk::from_json(e) else {
            continue;
        };
        let (req_state, reason) = match (state, machine_id) {
            (Some(st), Some(mid)) => {
                let rid = ask.request_id(mid);
                if st.has_want_cancel(&rid)? {
                    ("cancel_pending", String::new())
                } else if let Some(why) = st.denial(&rid)? {
                    ("denied", why)
                } else {
                    ("waiting", String::new())
                }
            }
            _ => ("waiting", String::new()),
        };
        let mut obj = json!({
            "entry": ask.entry,
            "kind": ask.kind.as_str(),
            "change": ask.change,
            "version": ask.version,
            "reverts": ask.reverts,
            "to": ask.to,
            "state": req_state,
            "reason": reason,
        });
        if let Some(why) = stuck_kind {
            obj["blocked_by"] = json!(why);
            obj["action"] = json!(
                "本机主干带着服务器已退回或分叉的提交，跟不上主干，该请求暂无法收尾；请运行 aigit upstream reset 对齐服务器主干后再同步"
            );
        }
        out.push(obj);
    }
    Ok(out)
}

fn collect_local_mail_alarms(state: &State, alarms: &mut Vec<Value>) -> Result<()> {
    for m in state.unreported_trouble_mail()? {
        let text = if m.state == MailState::Taken.as_str() {
            format!(
                "本机信件 {} 停在执行中（taken，尚未回报服务器）：本机服务可能曾被中断，下次同步将回报 aborted 而不重跑",
                m.id
            )
        } else {
            let (preview, truncated) = truncate_utf8(&m.result, MAX_ALARM_RESULT_BYTES);
            let suffix = if truncated { "…" } else { "" };
            format!(
                "本机信件 {} 已中断（aborted，尚未回报服务器）：{preview}{suffix}",
                m.id
            )
        };
        alarms.push(json!({
            "kind": format!("local_mail:{}:{}", m.state, m.id),
            "text": text,
            "since": m.updated,
            "mail": m.id,
            "state": m.state,
        }));
    }
    Ok(())
}

fn collect_mail_status(
    git: &Git,
    alarm_after: Duration,
    alarms: &mut Vec<Value>,
) -> Result<Vec<Value>> {
    let Some(mb) = MailBox::open_readonly(&git.data_dir)? else {
        return Ok(vec![]);
    };
    let list = mb.undone()?;
    let now = aigit_plugin_kit::now();
    for m in &list {
        match MailState::parse(&m.state) {
            Some(s @ (MailState::Failed | MailState::Aborted | MailState::DirGone)) => {
                let (preview, truncated) = truncate_utf8(&m.result, MAX_ALARM_RESULT_BYTES);
                let suffix = if truncated {
                    format!("…（完整输出见 aigit upstream mail show {}）", m.id)
                } else {
                    String::new()
                };
                let text = format!(
                    "信 {}（改动 {}，目录 {}）{}：{preview}{suffix}",
                    m.id,
                    aigit_plugin_kit::short_id(&m.change),
                    m.path,
                    s.as_str(),
                );
                alarms.push(json!({
                    "kind": mail_alarm_kind(m.id, &m.state),
                    "text": text,
                    "since": m.created,
                    "dir": m.path,
                    "mail": m.id,
                    "change": m.change,
                    "state": m.state,
                }));
            }
            Some(s @ (MailState::New | MailState::Taken)) => {
                let waited = now.saturating_sub(m.created);
                if m.created > 0 && alarm_elapsed(waited, alarm_after) {
                    let text = if s == MailState::New {
                        format!(
                            "信 {}（给机器 {}，改动 {}，目录 {}）在信箱里停了 {} 秒还没被取走：对方可能离线、停服或换了机器号",
                            m.id,
                            aigit_plugin_kit::short_id(&m.machine),
                            aigit_plugin_kit::short_id(&m.change),
                            m.path,
                            waited
                        )
                    } else {
                        format!(
                            "信 {}（给机器 {}，改动 {}，目录 {}）被取走后停了 {} 秒还没回报：对方可能崩溃后未重连",
                            m.id,
                            aigit_plugin_kit::short_id(&m.machine),
                            aigit_plugin_kit::short_id(&m.change),
                            m.path,
                            waited
                        )
                    };
                    alarms.push(json!({
                        "kind": format!("mail:stale:{}", m.id),
                        "text": text,
                        "since": m.created,
                        "dir": m.path,
                        "mail": m.id,
                        "change": m.change,
                        "machine": m.machine,
                        "state": m.state,
                        "waited": waited,
                    }));
                }
            }
            Some(MailState::Done) => {}
            None => {
                let kind = mail_alarm_kind(m.id, &m.state);
                let text = format!(
                    "信 {}（改动 {}，目录 {}）处于不认识的状态 {:?}：可运行 aigit upstream dismiss {kind} 清除",
                    m.id,
                    aigit_plugin_kit::short_id(&m.change),
                    m.path,
                    m.state,
                );
                alarms.push(json!({
                    "kind": kind,
                    "text": text,
                    "since": m.created,
                    "dir": m.path,
                    "mail": m.id,
                    "change": m.change,
                    "state": m.state,
                }));
            }
        }
    }
    Ok(list.iter().map(|m| m.to_summary_json()).collect())
}

/// 服务器本地只读状态：从已有 `server.db` 读取多机警报（`duplicate_machine:*`、`apart:*`）与已接入机器，
/// 对超过 `alarmAfter` 未同步的机器生成 `machine_offline:<id>` 警报，顺带返回缓存的服务器机器号。
fn collect_server_status(
    git: &Git,
    alarm_after: Duration,
    alarms: &mut Vec<Value>,
) -> Result<(Vec<Value>, Option<String>)> {
    let Some(srv) = ServerState::open_readonly(&git.data_dir)? else {
        return Ok((vec![], None));
    };
    let cached_machine = srv
        .meta(crate::server_state::SERVER_MACHINE_META)?
        .filter(|s| !s.is_empty());
    for (kind, text, since) in srv.alarms()? {
        let mut obj = json!({"kind": kind, "text": text, "since": since});
        if let Some(mid) = kind
            .strip_prefix("duplicate_machine:")
            .or_else(|| kind.strip_prefix("apart:"))
            .or_else(|| kind.strip_prefix("client_apart:"))
        {
            obj["machine"] = json!(mid);
        }
        alarms.push(obj);
    }
    let list = srv.machines()?;
    if list.is_empty() {
        return Ok((vec![], cached_machine));
    }
    let now = aigit_plugin_kit::now();
    let mut out = Vec::with_capacity(list.len());
    for m in list {
        let waited = now.saturating_sub(m.last_seen);
        let offline = m.last_seen > 0 && alarm_elapsed(waited, alarm_after);
        if offline {
            alarms.push(json!({
                "kind": format!("machine_offline:{}", m.machine_id),
                "text": format!(
                    "机器 {}（{}）已 {} 秒未同步：对方可能掉线或停服（若已退役请运行 aigit upstream machine forget {}）",
                    aigit_plugin_kit::short_id(&m.machine_id),
                    m.site,
                    waited,
                    aigit_plugin_kit::short_id(&m.machine_id)
                ),
                "since": m.last_seen,
                "machine": m.machine_id,
                "site": m.site,
                "waited": waited,
            }));
        }
        out.push(json!({
            "machine": m.machine_id,
            "site": m.site,
            "first_seen": m.first_seen,
            "last_seen": m.last_seen,
            "offline": offline,
        }));
    }
    Ok((out, cached_machine))
}

fn collect_merge_rules(
    state: &State,
    run: &Runner,
    has_remote: bool,
    alarms: &mut Vec<Value>,
) -> Result<(Option<String>, Option<String>)> {
    let upstream_merge_rules = state
        .meta(crate::machine::UPSTREAM_MERGE_RULES_KEY)?
        .filter(|s| !s.is_empty());
    let local_merge_rules = if has_remote && upstream_merge_rules.is_some() {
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
    Ok((local_merge_rules, upstream_merge_rules))
}

pub fn render(v: &Value) -> String {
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
    if let Some(machines) = v["machines"].as_array().filter(|m| !m.is_empty()) {
        let offline = machines.iter().filter(|m| m["offline"] == true).count();
        out.push(format!(
            "已接入机器：{} 台（其中掉线 {} 台）",
            machines.len(),
            offline
        ));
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
            mail_state(m["state"].as_str().unwrap_or("")),
            m["result"].as_str().unwrap_or("")
        ));
    }
    out.join("\n")
}

/// 信的状态给人看的说法。
fn mail_state(state: &str) -> &str {
    match MailState::parse(state) {
        Some(MailState::New) => "还没送到",
        Some(MailState::Taken) => "已被取走，等对方回报",
        Some(MailState::Done) => "跑完了",
        Some(MailState::Failed) => "跑失败了",
        Some(MailState::Aborted) => "中断了（跑的时候本机服务被停掉，没有再跑）",
        Some(MailState::DirGone) => "目录没了",
        None => state,
    }
}
