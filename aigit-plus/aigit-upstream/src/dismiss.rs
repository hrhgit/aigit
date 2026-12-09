//! 清除一次性警报：`aigit upstream dismiss <kind>|--all`，以及同步时按主干
//! `revert` 记录自动清掉对应的 `cancel_late:<改动>@<版本>`。
//!
//! 只允许清一次性警报：`cancel_late:*`（删本机 `alarms` 行）与服务器上的异常信
//! `mail:<failed|aborted|dir_gone>:<id>`（记 `dismissed` 保留审计记录，`status` 跳过）。
//! 状态型警报和状态为 `new` 的信一律显式拒绝并说明原因。

use crate::Result;
use crate::local::State;
use crate::machine::Machine;
use crate::mail::{MailBox, MailState};
use crate::server_state::ServerState;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};

/// 状态型警报不可手动清除时的说明。
fn state_alarm_reason(kind: &str) -> Option<&'static str> {
    match kind {
        "offline" => Some("连上服务器并同步成功后会自动清除"),
        "not_installed" => {
            Some("运行 aigit upstream install 设上 aigit.landHere false 并登记插件后会自动清除")
        }
        "lands_here_disabled" => Some(
            "清除服务器上的 aigit.landHere false（或运行 aigit upstream uninstall）后会自动清除",
        ),
        "role_conflict" => {
            Some("按警报说明补齐配置或运行 aigit upstream uninstall 解决角色冲突后会自动清除")
        }
        "rewound" => Some("运行 aigit upstream reset 把本机主干对齐到服务器主干后会自动清除"),
        "main_conflict" => {
            Some("解决主干冲突或运行 aigit upstream reset 对齐到服务器主干后会自动清除")
        }
        "apart" => Some("本机主干和服务器主干对齐并同步后会自动清除"),
        "protocol" => Some("两端协议版本一致并重连后会自动清除"),
        "config" => Some("修好 aigit-upstream 配置后会自动清除"),
        "sync" => Some("下一次同步成功后会自动清除"),
        "merge_rules_mismatch" => Some("对齐本机与服务器的合并规则后会自动清除"),
        "duplicate_machine" => Some(
            "各自删掉重复仓库的 .git/aigit/ 并重新 git clone / aigit init 重建中心后会自动清除",
        ),
        k if k.starts_with("apart:") => Some(
            "该机器对齐主干并同步后会自动清除；若机器已退役或重建，请在服务器运行 aigit upstream machine forget <机器号>",
        ),
        k if k.starts_with("machine_offline:") => Some(
            "该机器重新连上服务器并同步后会自动清除；若机器已退役或重建，请在服务器运行 aigit upstream machine forget <机器号>",
        ),
        k if k.starts_with("send:") => Some("该改动成功送到服务器或关闭后会自动清除"),
        k if k.starts_with("server_closed:") => {
            Some("本机关掉该改动（或服务器重开并成功发送）后会自动清除")
        }
        k if k.starts_with("local_mail:") => Some("同步把中断状态回报给服务器后会自动清除"),
        k if k.starts_with("mail:stale:") => {
            Some("该信仍处于等待对方取走/回报的状态，对方同步跑完或回报异常后会自动清除")
        }
        _ => None,
    }
}

/// 清除单条一次性警报（`kind` 直接取 `status --json` 的 `alarms[].kind`）。
pub fn dismiss_one(git: &Git, kind: &str) -> Result<Value> {
    if let Some(why) = state_alarm_reason(kind) {
        return crate::err(
            "cannot_dismiss",
            format!("不能清除状态型警报 {kind}：{why}"),
        );
    }
    if kind.starts_with("cancel_late:")
        || matches!(kind, "server_changed" | "mailbox_reset" | "machine_changed")
    {
        if git.data_dir.join("upstream").join("state.db").is_file()
            && State::open(&git.data_dir)?.delete_alarm(kind)?
        {
            return Ok(json!({"ok": true, "dismissed": [kind]}));
        }
        return crate::err("not_found", format!("没有这条警报：{kind}"));
    }
    if kind.starts_with("duplicate_machine:") {
        if let Some(srv) = ServerState::open_existing(&git.data_dir)?
            && srv.delete_alarm(kind)?
        {
            return Ok(json!({"ok": true, "dismissed": [kind]}));
        }
        return crate::err("not_found", format!("没有这条警报：{kind}"));
    }
    if let Some(rest) = kind.strip_prefix("mail:") {
        let Some((state_name, id_str)) = rest.split_once(':') else {
            return crate::err(
                "usage",
                format!("信箱警报格式不对：{kind}（应为 mail:<failed|aborted|dir_gone>:<号>）"),
            );
        };
        let Ok(id) = id_str.parse::<i64>() else {
            return crate::err(
                "usage",
                format!(
                    "信箱警报里的信件号不是整数：{kind}（应为 mail:<failed|aborted|dir_gone>:<号>）"
                ),
            );
        };
        match MailState::parse(state_name) {
            Some(s) if s.is_active() => {
                return crate::err(
                    "cannot_dismiss",
                    format!(
                        "信 {id} 还在等待本机执行或回报（{state_name}），不能清除：等对方跑完回报，或排查对方为什么没连上"
                    ),
                );
            }
            Some(MailState::Done) => {
                return crate::err(
                    "cannot_dismiss",
                    format!("信 {id} 已经正常跑完，不是警报，无需清除"),
                );
            }
            Some(_) => {}
            None if state_name == "unknown" => {}
            None => {
                return crate::err(
                    "usage",
                    format!(
                        "不认识的信箱警报状态：{kind}（支持 {} 或 unknown）",
                        MailState::TROUBLE_NAMES.join("、")
                    ),
                );
            }
        }
        let mail_db = git.data_dir.join("upstream").join("mail.db");
        if !mail_db.is_file() {
            return crate::err(
                "not_found",
                format!(
                    "当前仓库没有信箱记录，找不到 {kind}（信箱警报请在服务器仓库执行 dismiss）"
                ),
            );
        }
        let cleared = MailBox::open(&git.data_dir)?.dismiss(id, state_name)?;
        return Ok(json!({"ok": true, "dismissed": [cleared]}));
    }
    crate::err(
        "cannot_dismiss",
        format!(
            "不能清除 {kind}：只能清除一次性警报（cancel_late:* 或 mail:<failed|aborted|dir_gone>:<号>）"
        ),
    )
}

/// 清除当前仓库所有可清的一次性警报（`cancel_late:*` 与异常 `mail:*`）；
/// 状态型警报和状态为 `new` 的信保持不动。
pub fn dismiss_all(git: &Git) -> Result<Value> {
    let mut dismissed = if git.data_dir.join("upstream").join("state.db").is_file() {
        State::open(&git.data_dir)?.dismiss_one_shot_all()?
    } else {
        vec![]
    };
    if let Some(srv) = ServerState::open_existing(&git.data_dir)? {
        dismissed.extend(srv.dismiss_one_shot_all()?);
    }
    if git.data_dir.join("upstream").join("mail.db").is_file() {
        dismissed.extend(MailBox::open(&git.data_dir)?.dismiss_all()?);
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

/// 同步时自动清除主干上已经 `revert` 掉的改动对应的 `cancel_late:<改动>@<版本>` 警报。
pub fn clear_reverted_cancel_late(m: &Machine) -> Result<()> {
    for (kind, _, _) in m.state.alarms()? {
        let Some(rest) = kind.strip_prefix("cancel_late:") else {
            continue;
        };
        let Some((c_short, v_short)) = rest.split_once('@') else {
            continue;
        };
        if matches!(c_short, "revert" | "to") || c_short.is_empty() || v_short.is_empty() {
            continue;
        }
        let shown = m.run.request(&json!({"op": "show", "id": c_short}));
        if shown["ok"] != true {
            continue;
        }
        let landed = shown["landed"].as_array().cloned().unwrap_or_default();
        let matching: Vec<&Value> = landed
            .iter()
            .filter(|l| {
                l["version"]
                    .as_str()
                    .is_some_and(|ver| aigit_plugin_kit::short_id(ver) == v_short)
            })
            .collect();
        if !matching.is_empty() && matching.iter().all(|l| !l["reverted"].is_null()) {
            m.state.clear_alarm(&kind)?;
        }
    }
    Ok(())
}
