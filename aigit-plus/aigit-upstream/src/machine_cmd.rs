//! 服务器端机器管理命令：`aigit upstream machine ls` 与 `aigit upstream machine forget <前缀>`。
//!
//! 解决退役/重建客户端导致服务器 `machine_offline:<id>` 与 `apart:<id>` 永久滞留的问题（M8）。

use crate::Result;
use crate::config::{Config, alarm_elapsed};
use crate::mail::MailBox;
use crate::role::{self, Need};
use crate::server_state::ServerState;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};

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
    let now = aigit_plugin_kit::now();
    let list: Vec<Value> = srv
        .machines()?
        .into_iter()
        .map(|m| {
            let waited = now.saturating_sub(m.last_seen);
            let offline = m.last_seen > 0 && alarm_elapsed(waited, alarm_after);
            json!({
                "machine": m.machine_id,
                "site": m.site,
                "first_seen": m.first_seen,
                "last_seen": m.last_seen,
                "offline": offline,
            })
        })
        .collect();
    Ok(json!({"ok": true, "machines": list}))
}

/// 注销一台退役或已重建的客户端机器：清理 `machines`、`sessions` 与对应的 `apart`/`duplicate_machine` 警报，
/// 并回报该机器在信箱中仍未完成/未清除的信件号（不静默丢弃审计记录）。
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
    srv.forget_machine(&target.machine_id)?;

    let pending_mail: Vec<i64> = match MailBox::open_readonly(&git.data_dir)? {
        Some(mb) => mb
            .undone()?
            .into_iter()
            .filter(|m| m.machine == target.machine_id)
            .map(|m| m.id)
            .collect(),
        None => vec![],
    };
    Ok(json!({
        "ok": true,
        "forgotten": target.machine_id,
        "site": target.site,
        "pending_mail": pending_mail,
    }))
}

pub fn render_ls(v: &Value) -> String {
    let list = v["machines"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return "服务器上还没有已接入的机器".to_string();
    }
    list.iter()
        .map(|m| {
            let state = if m["offline"] == true {
                "掉线"
            } else {
                "在线"
            };
            format!(
                "{} [{}] {}",
                m["machine"]
                    .as_str()
                    .map_or("-", aigit_plugin_kit::short_id),
                state,
                m["site"].as_str().unwrap_or("")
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
    let pending: Vec<String> = v["pending_mail"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_i64().map(|x| format!("#{x}")))
        .collect();
    if pending.is_empty() {
        format!("已注销机器 {id}（{site}）")
    } else {
        format!(
            "已注销机器 {id}（{site}）；该机器在信箱里还有 {} 封未清未完的信（{}），请按需排查",
            pending.len(),
            pending.join("、")
        )
    }
}
