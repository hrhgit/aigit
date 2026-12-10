//! 清除一次性警报：`aigit upstream dismiss <kind>|--all`，以及同步时按主干
//! `revert` 记录自动清掉对应的 `cancel_late:<改动>@<版本>`。
//!
//! 只允许清一次性警报：`cancel_late:*`（删本机 `alarms` 行）与服务器上的异常/未知态信
//! `mail:<failed|aborted|dir_gone|unknown>:<id>`（记 `dismissed` 保留审计记录，`status` 跳过）。
//! 状态型警报和状态为 `new` 的信一律显式拒绝并说明原因。

use crate::Result;
use crate::alarms::{self, Store as AlarmStore};
use crate::config::Config;
use crate::link::Link;
use crate::local::State;
use crate::machine::Machine;
use crate::mail::MailBox;
use crate::role::{self, Need};
use crate::server_state::ServerState;
use crate::up::ReqKind;
use crate::up::outcome::ServerEntryOutcome;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};

/// 清除单条一次性警报（`kind` 直接取 `status --json` 的 `alarms[].kind`）。
pub fn dismiss_one(git: &Git, kind: &str) -> Result<Value> {
    let cfg = Config::load(git)?;
    dismiss_one_with_config(git, &cfg, kind)
}

/// 同 [`dismiss_one`]，复用单次读出的配置快照。
pub fn dismiss_one_with_config(git: &Git, cfg: &Config, kind: &str) -> Result<Value> {
    role::check(cfg, Need::Any)?;
    let Some(spec) = alarms::lookup(kind) else {
        return crate::err(
            "cannot_dismiss",
            format!(
                "不能清除 {kind}：只能清除一次性警报（{}）",
                alarms::dismissible_summary()
            ),
        );
    };
    if !spec.dismissible() {
        return crate::err(
            "cannot_dismiss",
            format!("不能清除状态型警报 {kind}：{}", spec.help),
        );
    }
    match spec.store {
        AlarmStore::ClientDb => {
            if let Some(st) = State::open_existing(&git.data_dir)?
                && st.delete_alarm(kind)?
            {
                return Ok(json!({"ok": true, "dismissed": [kind]}));
            }
            crate::err("not_found", format!("没有这条警报：{kind}"))
        }
        AlarmStore::ServerDb => {
            if let Some(srv) = ServerState::open_existing(&git.data_dir)?
                && srv.delete_alarm(kind)?
            {
                return Ok(json!({"ok": true, "dismissed": [kind]}));
            }
            crate::err("not_found", format!("没有这条警报：{kind}"))
        }
        AlarmStore::MailDb => dismiss_mail(git, kind),
        AlarmStore::Computed => crate::err(
            "cannot_dismiss",
            format!("不能清除状态型警报 {kind}：{}", spec.help),
        ),
    }
}

fn dismiss_mail(git: &Git, kind: &str) -> Result<Value> {
    let rest = kind.strip_prefix("mail:").unwrap_or("");
    let Some((state_name, id_str)) = rest.split_once(':') else {
        return crate::err(
            "usage",
            format!(
                "信箱警报格式不对：{kind}（应为 {}）",
                alarms::dismissible_mail_display()
            ),
        );
    };
    let Ok(id) = id_str.parse::<i64>() else {
        return crate::err(
            "usage",
            format!(
                "信箱警报里的信件号不是整数：{kind}（应为 {}）",
                alarms::dismissible_mail_display()
            ),
        );
    };
    let Some(mb) = MailBox::open_existing(&git.data_dir)? else {
        return crate::err(
            "not_found",
            format!("当前仓库没有信箱记录，找不到 {kind}（信箱警报请在服务器仓库执行 dismiss）"),
        );
    };
    let cleared = mb.dismiss(id, state_name)?;
    Ok(json!({"ok": true, "dismissed": [cleared]}))
}

/// 清除当前仓库所有可清的一次性警报（`cancel_late:*` 与异常 `mail:*`）；
/// 状态型警报和状态为 `new` 的信保持不动。
pub fn dismiss_all(git: &Git) -> Result<Value> {
    let cfg = Config::load(git)?;
    dismiss_all_with_config(git, &cfg)
}

/// 同 [`dismiss_all`]，复用单次读出的配置快照。
pub fn dismiss_all_with_config(git: &Git, cfg: &Config) -> Result<Value> {
    role::check(cfg, Need::Any)?;
    let mut dismissed = vec![];
    if let Some(st) = State::open_existing(&git.data_dir)? {
        dismissed.extend(st.dismiss_one_shot_all()?);
    }
    if let Some(srv) = ServerState::open_existing(&git.data_dir)? {
        dismissed.extend(srv.dismiss_one_shot_all()?);
    }
    if let Some(mb) = MailBox::open_existing(&git.data_dir)? {
        dismissed.extend(mb.dismiss_all()?);
    }
    Ok(json!({"ok": true, "dismissed": dismissed}))
}

pub fn render(v: &Value) -> String {
    let list: Vec<&str> = v["dismissed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if list.is_empty() {
        "没有可清除的一次性警报".to_string()
    } else {
        format!("已清除 {} 条警报：{}", list.len(), list.join("、"))
    }
}

/// 同步时自动清除已经了结的 `cancel_late:<rid>` 警报（覆盖落地、撤回、退回主干三种请求，
/// 同时兼容旧格式 `cancel_late:<改动前8位>@<版本前8位>`）：
/// - 请求在服务器未落地即结束（`canceled`/`rejected`/`noop`/`withdrawn`/`replaced`）：清掉；
/// - 请求已落地但主干上已失效（`live == false`，如落地被撤回、撤回/退回被主干退回）：清掉；
/// - 撤回请求虽已落地，但被撤回的改动随后又重新落回主干：清掉；
/// - 仍在排队或效果仍在主干上生效的保留。
pub fn clear_reverted_cancel_late(m: &Machine, link: &mut dyn Link) -> Result<()> {
    for (kind, _, _) in m.state.alarms()? {
        let Some(rest) = kind.strip_prefix("cancel_late:") else {
            continue;
        };
        if let Some(parsed) = crate::up::parse_request_id(rest) {
            if is_cancel_late_resolved(m, link, rest, parsed)? {
                m.state.clear_alarm(&kind)?;
            }
            continue;
        }
        if let Some((c_short, v_short)) = crate::compat::parse_legacy_cancel_late_alarm(rest)
            && is_version_reverted(m, c_short, v_short, true)
        {
            m.state.clear_alarm(&kind)?;
        }
    }
    Ok(())
}

fn is_cancel_late_resolved(
    m: &Machine,
    link: &mut dyn Link,
    rid: &str,
    parsed: crate::up::id::ParsedRequestId<'_>,
) -> Result<bool> {
    if let Some(srv_e) = crate::up::id::query_entry_by_rid(link, rid)? {
        return Ok(match ServerEntryOutcome::from_entry(&srv_e) {
            ServerEntryOutcome::CanceledOrWithdrawn { .. }
            | ServerEntryOutcome::ContentDenied { .. }
            | ServerEntryOutcome::Noop { .. }
            | ServerEntryOutcome::Landed {
                live: Some(false), ..
            } => true,
            ServerEntryOutcome::Landed {
                live: Some(true), ..
            } => parsed.kind == ReqKind::Revert && is_reverted_change_relanded(m, &srv_e),
            ServerEntryOutcome::Landed { live: None, .. } => {
                parsed.kind == ReqKind::Land
                    && is_land_reverted_locally(m, parsed.entry, parsed.target)
            }
            ServerEntryOutcome::InLine { .. } | ServerEntryOutcome::Transient { .. } => false,
        });
    }
    Ok(parsed.kind == ReqKind::Land && is_land_reverted_locally(m, parsed.entry, parsed.target))
}

fn is_land_reverted_locally(m: &Machine, entry_id: i64, version: &str) -> bool {
    let entry = m.local_raw(&json!({"op": "entry", "entry": entry_id}));
    let Some(change) = entry["change"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    is_version_reverted(m, change, version, false)
}

fn is_reverted_change_relanded(m: &Machine, srv_entry: &Value) -> bool {
    let Some(change) = srv_entry["change"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let shown = m.local_raw(&json!({"op": "show", "id": change}));
    if shown["ok"] != true {
        return false;
    }
    shown["landed"]
        .as_array()
        .is_some_and(|all| all.iter().any(|l| l["reverted"].is_null()))
}

fn is_version_reverted(m: &Machine, change: &str, version: &str, short_match: bool) -> bool {
    let shown = m.local_raw(&json!({"op": "show", "id": change}));
    if shown["ok"] != true {
        return false;
    }
    let landed = shown["landed"].as_array().cloned().unwrap_or_default();
    let matching: Vec<&Value> = landed
        .iter()
        .filter(|l| {
            l["version"].as_str().is_some_and(|ver| {
                if short_match {
                    aigit_plugin_kit::short_id(ver) == version
                } else {
                    ver == version
                }
            })
        })
        .collect();
    !matching.is_empty() && matching.iter().all(|l| !l["reverted"].is_null())
}
