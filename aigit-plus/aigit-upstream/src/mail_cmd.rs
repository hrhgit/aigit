//! 服务器信箱查看命令：`aigit upstream mail show <号>` 与 `aigit upstream mail ls`。
//!
//! 严格只读：信箱库还不存在时不建库；`show` 不论是否 `done` 或被 `dismiss` 都返回完整终态，
//! 让放信的插件（如 `aigit-test`）能分清“已跑完的信”和“被人清除警报的失败信”。

use crate::Result;
use crate::config::Config;
use crate::mail::{MailBox, MailFilter, MailState};
use crate::role::{self, Need};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};

/// `aigit upstream mail show <号>`：按信件号返回完整终态与 `dismissed`（含完整 `stdin`/`result`）。
pub fn show(git: &Git, id: i64) -> Result<Value> {
    let cfg = Config::load(git)?;
    show_with_config(git, &cfg, id)
}

/// 同 [`show`]，复用单次读出的配置快照。
pub fn show_with_config(git: &Git, cfg: &Config, id: i64) -> Result<Value> {
    role::check(cfg, Need::Any)?;
    let Some(mb) = MailBox::open_readonly(&git.data_dir)? else {
        return crate::err("not_found", format!("信箱里没有第 {id} 封信"));
    };
    let Some(mail) = mb.show(id)? else {
        return crate::err("not_found", format!("信箱里没有第 {id} 封信"));
    };
    let mut v = mail.to_full_json();
    let box_id = mb.box_id_opt()?;
    if let Some(obj) = v.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("mail_box".into(), json!(box_id));
    }
    Ok(v)
}

/// `aigit upstream mail ls`：列出信箱里的信（摘要视图：省略完整 `stdin`、截断过长 `result`）。
pub fn ls(git: &Git, filter: &MailFilter) -> Result<Value> {
    let cfg = Config::load(git)?;
    ls_with_config(git, &cfg, filter)
}

/// 同 [`ls`]，复用单次读出的配置快照。
pub fn ls_with_config(git: &Git, cfg: &Config, filter: &MailFilter) -> Result<Value> {
    role::check(cfg, Need::Any)?;
    if let Some(st) = &filter.state
        && MailState::parse(st).is_none()
    {
        return crate::err(
            "usage",
            format!(
                "不认识的信件状态：{st}（支持：{}）",
                MailState::ALL_NAMES.join("、")
            ),
        );
    }
    let Some(mb) = MailBox::open_readonly(&git.data_dir)? else {
        return Ok(json!({"ok": true, "mail_box": Value::Null, "mail": []}));
    };
    let list: Vec<Value> = mb
        .list(filter)?
        .iter()
        .map(|m| m.to_summary_json())
        .collect();
    let box_id = mb.box_id_opt()?;
    Ok(json!({"ok": true, "mail_box": box_id, "mail": list}))
}

pub fn render_show(v: &Value) -> String {
    let id = v["id"].as_i64().unwrap_or(0);
    let machine = v["machine"]
        .as_str()
        .map_or("-", aigit_plugin_kit::short_id);
    let change = v["change"].as_str().map_or("-", aigit_plugin_kit::short_id);
    let dir = v["dir"].as_str().unwrap_or("");
    let state = v["state"].as_str().unwrap_or("");
    let dismissed = match v["dismissed"].as_i64() {
        Some(t) => format!("（警报已清除于 {t}）"),
        None => String::new(),
    };
    let args: Vec<&str> = v["args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut lines = vec![
        format!("信 {id}：{}{dismissed}", MailState::label_of(state)),
        format!("目标：机器 {machine}，改动 {change}，目录 {dir}"),
        format!("命令：aigit {}", args.join(" ")),
    ];
    if let Some(stdin) = v["stdin"].as_str() {
        lines.push(format!("标准输入：{} 字节", stdin.len()));
    }
    let res = v["result"].as_str().unwrap_or("").trim();
    if !res.is_empty() {
        lines.push(format!("结果：{res}"));
    }
    lines.join("\n")
}

pub fn render_ls(v: &Value) -> String {
    let list = v["mail"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return "信箱里没有符合条件的信".to_string();
    }
    list.iter()
        .map(|m| {
            let dismissed = if m["dismissed"].is_i64() {
                " [已清除]"
            } else {
                ""
            };
            format!(
                "#{} [{}]{dismissed} 机器 {} 改动 {} 目录 {} {}",
                m["id"],
                MailState::label_of(m["state"].as_str().unwrap_or("")),
                m["machine"]
                    .as_str()
                    .map_or("-", aigit_plugin_kit::short_id),
                m["change"].as_str().map_or("-", aigit_plugin_kit::short_id),
                m["dir"].as_str().unwrap_or(""),
                m["result"]
                    .as_str()
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
