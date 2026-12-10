//! `aigit upstream status`：按明确角色（`client`/`server`/`none`）展示本机服务、两边主干、
//! 警报、还在等的落地请求、信箱与已接入机器；服务器端另汇总各机活跃队列与信箱各状态封数。

mod render;

pub use render::render;

use crate::config::{Config, alarm_elapsed};
use crate::db::truncate_utf8;
use crate::local::{Denial, DivergenceKind, State};
use crate::mail::{MAX_ALARM_RESULT_BYTES, MailBox, MailState, mail_alarm_kind};
use crate::role::{self, Need, Role};
use crate::run::Runner;
use crate::server_state::ServerState;
use crate::{Result, daemon};
use aigit_plugin_kit::center::Stream;
use aigit_plugin_kit::git::Git;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Default)]
struct StatusFields {
    requests: Vec<Value>,
    queue: Vec<Value>,
    mail: Vec<Value>,
    mail_counts: Map<String, Value>,
    machines: Vec<Value>,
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
    // 主干、机器号与本机合并规则指纹统一经同一条 `aigit request --stream` 现取（不另起 git rev-parse）。
    let mut stream: Option<Stream> = None;
    let main_info = Stream::ask_reopen(&mut stream, &json!({"op": "main"}), || {
        run.aigit_command(&["request", "--stream"])
    });
    let live_main = main_info["main"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from);
    let live_machine = main_info["machine"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from);
    let live_merge_rules = main_info["merge_rules"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut alarms: Vec<Value> = role_info
        .conflicts
        .iter()
        .map(|(kind, text)| json!({"kind": kind, "text": text, "since": now}))
        .collect();

    let f = match role_info.role {
        Role::Client => collect_client_fields(
            git,
            &run,
            &mut stream,
            role_info.remote.is_some(),
            live_machine.as_deref(),
            live_merge_rules.as_deref(),
            &mut alarms,
        )?,
        Role::Server => collect_server_fields(
            git,
            &run,
            &mut stream,
            main_info["ok"] == true,
            alarm_after,
            now,
            &mut alarms,
        )?,
        Role::Standalone => StatusFields::default(),
    };
    drop(stream);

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
        "main": live_main,
        "upstream_main": f.upstream_main,
        "machine": live_machine,
        "merge_rules": f.local_merge_rules,
        "upstream_merge_rules": f.upstream_merge_rules,
        "last_ok": f.last_ok,
        "warnings": role_info.warnings,
        "alarms": alarms,
        "requests": f.requests,
        "queue": f.queue,
        "mail": f.mail,
        "mail_counts": Value::Object(f.mail_counts),
        "machines": f.machines,
        "held": [],
    }))
}

fn collect_client_fields(
    git: &Git,
    run: &Runner,
    stream: &mut Option<Stream>,
    has_remote: bool,
    live_machine: Option<&str>,
    live_merge_rules: Option<&str>,
    alarms: &mut Vec<Value>,
) -> Result<StatusFields> {
    let mut f = StatusFields::default();
    let st = State::open_readonly(&git.data_dir)?;
    if let Some(st) = st.as_ref() {
        for (kind, text, since) in st.alarms()? {
            alarms.push(json!({"kind": kind, "text": text, "since": since}));
        }
        collect_local_mail_alarms(st, alarms)?;
        let (l, u) = collect_merge_rules(st, live_merge_rules, alarms)?;
        f.local_merge_rules = l;
        f.upstream_merge_rules = u;
        f.last_ok = st.meta("last_ok")?.and_then(|s| s.parse::<i64>().ok());
    }
    let stuck_kind = st
        .as_ref()
        .and_then(|s| s.divergence().ok().flatten())
        .map(DivergenceKind::as_str);
    f.requests = collect_client_requests(st.as_ref(), run, stream, live_machine, stuck_kind)?;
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
    stream: &mut Option<Stream>,
    center_ok: bool,
    alarm_after: Duration,
    now: i64,
    alarms: &mut Vec<Value>,
) -> Result<StatusFields> {
    let (mail, mail_counts) = collect_mail_status(git, alarm_after, now, alarms)?;
    let machines = collect_server_status(git, alarm_after, now, alarms)?;
    let queue = if center_ok {
        collect_server_queue(run, stream, &machines)?
    } else {
        vec![]
    };
    Ok(StatusFields {
        queue,
        mail,
        mail_counts,
        machines,
        ..Default::default()
    })
}

fn collect_server_queue(
    run: &Runner,
    stream: &mut Option<Stream>,
    machines: &[Value],
) -> Result<Vec<Value>> {
    let registered_order: Vec<&str> = machines
        .iter()
        .filter_map(|m| m["machine"].as_str().filter(|s| !s.is_empty()))
        .collect();
    let rows = crate::up::id::list_active_requests(
        |req| {
            crate::machine::checked(Stream::ask_reopen(stream, &req, || {
                run.aigit_command(&["request", "--stream"])
            }))
        },
        None,
    )?;
    if rows.is_empty() {
        return Ok(vec![]);
    }
    let mut by_machine: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (mid, _, e) in rows {
        by_machine.entry(mid).or_default().push(e);
    }
    let mut out = vec![];
    for mid in registered_order {
        if let Some(entries) = by_machine.remove(mid) {
            for mut item in entries {
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("machine".into(), json!(mid));
                    obj.insert("registered".into(), json!(true));
                }
                out.push(item);
            }
        }
    }
    for (mid, entries) in by_machine {
        for mut item in entries {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("machine".into(), json!(mid));
                obj.insert("registered".into(), json!(false));
            }
            out.push(item);
        }
    }
    Ok(out)
}

fn collect_client_requests(
    state: Option<&State>,
    run: &Runner,
    stream: &mut Option<Stream>,
    machine_id: Option<&str>,
    stuck_kind: Option<&'static str>,
) -> Result<Vec<Value>> {
    let got = Stream::ask_reopen(stream, &json!({"op": "queue", "all": false}), || {
        run.aigit_command(&["request", "--stream"])
    });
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
                } else {
                    match st.denial_for(mid, &ask)? {
                        Some(Denial::Rejected(why)) => ("denied", why),
                        Some(Denial::Canceled) => ("canceling", String::new()),
                        None => ("waiting", String::new()),
                    }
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
    for m in state.unreported_mail(None)? {
        let parsed = MailState::parse(&m.state);
        let state_tag = parsed.map_or("unknown", MailState::as_str);
        let label = MailState::label_of(&m.state);
        let (preview, truncated) = truncate_utf8(&m.result, MAX_ALARM_RESULT_BYTES);
        let detail = if preview.is_empty() {
            String::new()
        } else if truncated {
            format!("：{preview}…")
        } else {
            format!("：{preview}")
        };
        let text = match parsed {
            Some(s) if s.is_trouble() => format!(
                "本机信件 {} 出了问题（{label}，{}，尚未回报服务器）{detail}",
                m.id,
                s.as_str()
            ),
            None => format!(
                "本机信件 {} 出了问题（未知状态 {:?}，尚未回报服务器）{detail}",
                m.id, m.state
            ),
            Some(s) => format!(
                "本机信件 {} 等着回报服务器（{label}，{}）{detail}",
                m.id,
                s.as_str()
            ),
        };
        let mut alarm = json!({
            "kind": format!("local_mail:{state_tag}:{}", m.id),
            "text": text,
            "since": m.updated,
            "id": m.id,
            "state": m.state,
        });
        crate::compat::add_legacy_mail_id_field(&mut alarm, m.id);
        alarms.push(alarm);
    }
    Ok(())
}

fn empty_mail_counts() -> Map<String, Value> {
    let mut map = Map::new();
    for name in MailState::ALL_NAMES {
        map.insert((*name).to_string(), json!(0));
    }
    map
}

fn collect_mail_status(
    git: &Git,
    alarm_after: Duration,
    now: i64,
    alarms: &mut Vec<Value>,
) -> Result<(Vec<Value>, Map<String, Value>)> {
    let mut counts = empty_mail_counts();
    let Some(mb) = MailBox::open_readonly(&git.data_dir)? else {
        return Ok((vec![], counts));
    };
    for (state, n) in mb.state_counts()? {
        counts.insert(state, json!(n));
    }
    let list = mb.undone()?;
    for m in &list {
        let short_m = aigit_plugin_kit::short_id(&m.machine);
        let short_c = aigit_plugin_kit::short_id(&m.change);
        match MailState::parse(&m.state) {
            Some(s @ (MailState::Failed | MailState::Aborted | MailState::DirGone)) => {
                let (preview, truncated) = truncate_utf8(&m.result, MAX_ALARM_RESULT_BYTES);
                let suffix = if truncated {
                    format!("…（完整输出见 aigit upstream mail show {}）", m.id)
                } else {
                    String::new()
                };
                let text = format!(
                    "信 {}（改动 {short_c}，机器 {short_m} 的目录 {}）{}：{preview}{suffix}",
                    m.id,
                    m.path,
                    s.as_str(),
                );
                let mut alarm = json!({
                    "kind": mail_alarm_kind(m.id, &m.state),
                    "text": text,
                    "since": m.created,
                    "machine": m.machine,
                    "path": m.path,
                    "id": m.id,
                    "change": m.change,
                    "state": m.state,
                });
                crate::compat::add_legacy_mail_id_field(&mut alarm, m.id);
                alarms.push(alarm);
            }
            Some(s @ (MailState::New | MailState::Taken)) => {
                let waited = now.saturating_sub(m.created);
                if m.created > 0 && alarm_elapsed(waited, alarm_after) {
                    let text = if s == MailState::New {
                        format!(
                            "信 {}（改动 {short_c}，机器 {short_m} 的目录 {}）在信箱里停了 {} 秒还没被取走：对方可能离线、停服或换了机器号",
                            m.id, m.path, waited
                        )
                    } else {
                        format!(
                            "信 {}（改动 {short_c}，机器 {short_m} 的目录 {}）被取走后停了 {} 秒还没回报：对方可能崩溃后未重连",
                            m.id, m.path, waited
                        )
                    };
                    let mut alarm = json!({
                        "kind": format!("mail:stale:{}", m.id),
                        "text": text,
                        "since": m.created,
                        "machine": m.machine,
                        "path": m.path,
                        "id": m.id,
                        "change": m.change,
                        "state": m.state,
                        "waited": waited,
                    });
                    crate::compat::add_legacy_mail_id_field(&mut alarm, m.id);
                    alarms.push(alarm);
                }
            }
            Some(MailState::Done) => {}
            None => {
                let kind = mail_alarm_kind(m.id, &m.state);
                let text = format!(
                    "信 {}（改动 {short_c}，机器 {short_m} 的目录 {}）处于不认识的状态 {:?}：可运行 aigit upstream dismiss {kind} 清除",
                    m.id, m.path, m.state,
                );
                let mut alarm = json!({
                    "kind": kind,
                    "text": text,
                    "since": m.created,
                    "machine": m.machine,
                    "path": m.path,
                    "id": m.id,
                    "change": m.change,
                    "state": m.state,
                });
                crate::compat::add_legacy_mail_id_field(&mut alarm, m.id);
                alarms.push(alarm);
            }
        }
    }
    Ok((list.iter().map(|m| m.to_summary_json()).collect(), counts))
}

/// 服务器本地只读状态：从已有 `server.db` 读取多机警报（`duplicate_machine:*`、`apart:*`、`client_apart:*`）
/// 并与 `machine_cmd::collect_machines` 共用同一份机器列表生成与掉线判断。
fn collect_server_status(
    git: &Git,
    alarm_after: Duration,
    now: i64,
    alarms: &mut Vec<Value>,
) -> Result<Vec<Value>> {
    let Some(srv) = ServerState::open_readonly(&git.data_dir)? else {
        return Ok(vec![]);
    };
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
    let (machines, offline_alarms) = crate::machine_cmd::collect_machines(&srv, alarm_after, now)?;
    alarms.extend(offline_alarms);
    Ok(machines)
}

/// 严格只读的合并规则比对：与同步共用 `crate::machine::compare_merge_rules`，绝不写库。
fn collect_merge_rules(
    state: &State,
    live_local: Option<&str>,
    alarms: &mut Vec<Value>,
) -> Result<(Option<String>, Option<String>)> {
    let upstream_merge_rules = state
        .meta(crate::machine::UPSTREAM_MERGE_RULES_KEY)?
        .filter(|s| !s.is_empty());
    let local_merge_rules = live_local.map(String::from).or(state
        .meta(crate::machine::MERGE_RULES_KEY)?
        .filter(|s| !s.is_empty()));
    match crate::machine::compare_merge_rules(
        local_merge_rules.as_deref(),
        upstream_merge_rules.as_deref(),
    ) {
        crate::machine::MergeRulesCheck::Unknown => {}
        crate::machine::MergeRulesCheck::Matched => {
            alarms.retain(|a| a["kind"] != "merge_rules_mismatch");
        }
        crate::machine::MergeRulesCheck::Mismatch(text) => {
            if !alarms.iter().any(|a| a["kind"] == "merge_rules_mismatch") {
                alarms.push(json!({
                    "kind": "merge_rules_mismatch",
                    "text": text,
                    "since": aigit_plugin_kit::now(),
                }));
            }
        }
    }
    Ok((local_merge_rules, upstream_merge_rules))
}
