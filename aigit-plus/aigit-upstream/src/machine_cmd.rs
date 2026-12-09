//! 服务器端机器管理命令：`aigit upstream machine ls` 与 `aigit upstream machine forget <前缀>`。
//!
//! 同时提供服务器端机器列表与掉线判断的唯一生成函数 [`collect_machines`]，供 `machine ls` 与
//! `status` 共用；`forget` 一并把该机器未完成的信标为 `aborted`，不再报 `mail:stale`。

use crate::Result;
use crate::config::{Config, alarm_elapsed};
use crate::mail::MailBox;
use crate::role::{self, Need};
use crate::server_state::ServerState;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::time::Duration;

/// 服务器端机器列表与掉线警报的唯一生成入口（`machine ls` 与 `status` 共用，严格只读）。
/// 按需模式（`daemon == false`）的机器只展示 `last_seen`，不判定掉线也不生成 `machine_offline`。
pub(crate) fn collect_machines(
    srv: &ServerState,
    alarm_after: Duration,
    now: i64,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let list = srv.machines()?;
    let mut machines = Vec::with_capacity(list.len());
    let mut offline_alarms = Vec::new();
    for m in list {
        let waited = now.saturating_sub(m.last_seen);
        let offline = m.has_daemon && m.last_seen > 0 && alarm_elapsed(waited, alarm_after);
        if offline {
            offline_alarms.push(json!({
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
        machines.push(json!({
            "machine": m.machine_id,
            "site": m.site,
            "first_seen": m.first_seen,
            "last_seen": m.last_seen,
            "daemon": m.has_daemon,
            "offline": offline,
        }));
    }
    Ok((machines, offline_alarms))
}

/// 列出服务器上已接入的客户端机器（严格只读，M1）。
pub fn ls(git: &Git) -> Result<Value> {
    let cfg = Config::load(git)?;
    ls_with_config(git, &cfg)
}

/// 同 [`ls`]，复用单次读出的配置快照。
pub fn ls_with_config(git: &Git, cfg: &Config) -> Result<Value> {
    role::check(cfg, Need::Any)?;
    let alarm_after = cfg.alarm_after()?;
    let Some(srv) = ServerState::open_readonly(&git.data_dir)? else {
        return Ok(json!({"ok": true, "machines": []}));
    };
    let (list, _) = collect_machines(&srv, alarm_after, aigit_plugin_kit::now())?;
    Ok(json!({"ok": true, "machines": list}))
}

/// 注销一台退役或已重建的客户端机器：清理 `machines`、`machine_old_sites`、`sessions` 与对应的
/// `apart`/`client_apart`/`duplicate_machine` 警报，把该机器未完成的信标成 `aborted`（不再报 `mail:stale`），
/// 并删除 `refs/aigit/upstream/` 下以该机器号为键的全部引用。
pub fn forget(git: &Git, prefix: &str) -> Result<Value> {
    let cfg = Config::load(git)?;
    forget_with_config(git, &cfg, prefix)
}

/// 同 [`forget`]，复用单次读出的配置快照。
pub fn forget_with_config(git: &Git, cfg: &Config, prefix: &str) -> Result<Value> {
    role::check(cfg, Need::Any)?;
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return crate::err("usage", "要写要注销的机器号或前缀：machine forget <机器号>");
    }
    let Some(srv) = ServerState::open_existing(&git.data_dir)? else {
        return crate::err("not_found", format!("服务器上没有已登记的机器：{prefix}"));
    };
    let all = srv.machines()?;
    let matches: Vec<_> = all
        .into_iter()
        .filter(|m| m.machine_id == prefix || m.machine_id.starts_with(prefix))
        .collect();
    let target = match matches.as_slice() {
        [] => return crate::err("not_found", format!("服务器上找不到匹配的机器：{prefix}")),
        [one] => one.clone(),
        many => {
            let ids: Vec<&str> = many.iter().map(|m| m.machine_id.as_str()).collect();
            return crate::err(
                "usage",
                format!(
                    "前缀 {prefix} 匹配到多台机器（{}），请多写几位",
                    ids.join("、")
                ),
            );
        }
    };
    let deleted_refs = delete_machine_refs(git, &target.machine_id)?;

    let mail_db = git.data_dir.join("upstream").join("mail.db");
    let (aborted_mail, pending_mail) = if mail_db.is_file() {
        let mb = MailBox::open(&git.data_dir)?;
        let aborted = mb.abort_for_machine(
            &target.machine_id,
            "目标机器已注销（machine forget），未完成的信已中止",
        )?;
        let pending = mb
            .undone()?
            .into_iter()
            .filter(|m| m.machine == target.machine_id)
            .map(|m| m.id)
            .collect();
        (aborted, pending)
    } else {
        (vec![], vec![])
    };
    srv.forget_machine(&target.machine_id)?;
    Ok(json!({
        "ok": true,
        "forgotten": target.machine_id,
        "site": target.site,
        "aborted_mail": aborted_mail,
        "pending_mail": pending_mail,
        "deleted_refs": deleted_refs,
    }))
}

/// 删除 `refs/aigit/upstream/` 下以 `machine_id` 为键（路径段精确相等）的全部引用。
fn delete_machine_refs(git: &Git, machine_id: &str) -> Result<Vec<String>> {
    let listed = git.ok(&["for-each-ref", "--format=%(refname)", "refs/aigit/upstream"])?;
    let mut deleted = Vec::new();
    for full_ref in listed.lines() {
        let Some(rest) = full_ref.strip_prefix("refs/aigit/upstream/") else {
            continue;
        };
        if rest.split('/').any(|seg| seg == machine_id) {
            git.ok(&["update-ref", "-d", full_ref])?;
            deleted.push(full_ref.to_string());
        }
    }
    Ok(deleted)
}

pub fn render_ls(v: &Value) -> String {
    let list = v["machines"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return "服务器上还没有已接入的机器".to_string();
    }
    list.iter()
        .map(|m| {
            let state = if m["daemon"] == false {
                "按需"
            } else if m["offline"] == true {
                "掉线"
            } else {
                "在线"
            };
            format!(
                "{} [{}] {}（最近同步 {}）",
                m["machine"]
                    .as_str()
                    .map_or("-", aigit_plugin_kit::short_id),
                state,
                m["site"].as_str().unwrap_or(""),
                m["last_seen"].as_i64().unwrap_or(0),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn render_forget(v: &Value) -> String {
    let id = v["forgotten"]
        .as_str()
        .map_or("-", aigit_plugin_kit::short_id);
    let site = v["site"].as_str().unwrap_or("");
    let aborted: Vec<String> = v["aborted_mail"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_i64().map(|x| format!("#{x}")))
        .collect();
    let pending: Vec<String> = v["pending_mail"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_i64().map(|x| format!("#{x}")))
        .collect();
    let refs_n = v["deleted_refs"].as_array().map_or(0, Vec::len);
    let mut parts = vec![format!("已注销机器 {id}（{site}）")];
    if refs_n > 0 {
        parts.push(format!("已删除 {refs_n} 个引用"));
    }
    if !aborted.is_empty() {
        parts.push(format!(
            "已把 {} 封未完成的信标成 aborted（{}），可按需运行 aigit upstream dismiss 清除",
            aborted.len(),
            aborted.join("、")
        ));
    } else if !pending.is_empty() {
        parts.push(format!(
            "该机器在信箱里还有 {} 封未清异常信（{}），可按需 dismiss",
            pending.len(),
            pending.join("、")
        ));
    }
    parts.join("；")
}
