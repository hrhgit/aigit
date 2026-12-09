//! 排队请求的种类、确定请求号与按前缀/请求号查服务器内核。
//!
//! 每条排队请求（落地、撤回、退回）的请求号统一为：
//! `up/<机器号>/<本机条目号>/<种类>/<版本或目标>`，
//! 同一台机器的所有排队请求共享前缀 `up/<机器号>/`，方便服务器按前缀一次列出。
//! 查服务器时同时兼容旧版请求号格式（集中在 `crate::compat`）。

use crate::Result;
use crate::link::{Link, answer};
use crate::up::report_error;
use serde_json::{Value, json};
use std::collections::HashSet;

/// 排队请求种类，与内核 `queue.kind` 字段一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReqKind {
    Land,
    Revert,
    Rollback,
}

impl ReqKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            ReqKind::Land => "land",
            ReqKind::Revert => "revert",
            ReqKind::Rollback => "rollback",
        }
    }

    /// 优先读内核给的 `"kind"` 字段；仅缺省时按 `"reverts"`/`"to"` 回退识别。
    pub fn from_json(v: &Value) -> Self {
        match v["kind"].as_str() {
            Some("revert") => ReqKind::Revert,
            Some("rollback") => ReqKind::Rollback,
            Some("land") => ReqKind::Land,
            _ if v["reverts"].as_str().is_some_and(|s| !s.is_empty()) => ReqKind::Revert,
            _ if v["to"].as_str().is_some_and(|s| !s.is_empty()) => ReqKind::Rollback,
            _ => ReqKind::Land,
        }
    }
}

/// 一条本机排队请求（从本机内核 `queue`/`entry` 或 `pre-land` 输入解析，字段名与内核一致）。
#[derive(Debug, Clone)]
pub struct LocalAsk {
    pub entry: i64,
    pub kind: ReqKind,
    pub change: String,
    pub version: String,
    pub reverts: String,
    pub to: String,
    pub upto: String,
    pub message: String,
    pub files: i64,
    pub who: Option<Value>,
}

impl LocalAsk {
    /// 从本机内核 `entry`/`queue` 单项或 `pre-land` 标准输入 JSON 解析。
    pub fn from_json(v: &Value) -> Result<Self> {
        let Some(entry) = v["entry"].as_i64() else {
            return crate::err("usage", "排队请求里没有 entry");
        };
        let kind = ReqKind::from_json(v);
        let change = v["change"]
            .as_str()
            .or_else(|| v["change"]["id"].as_str())
            .unwrap_or("")
            .to_string();
        let version = v["version"].as_str().unwrap_or("").to_string();
        let reverts = v["reverts"].as_str().unwrap_or("").to_string();
        let to = v["to"].as_str().unwrap_or("").to_string();
        let upto = v["upto"].as_str().unwrap_or("").to_string();
        let message = v["message"].as_str().unwrap_or("").to_string();
        let files = v["files"].as_i64().unwrap_or(0);
        let who = v.get("who").filter(|w| w.is_object()).cloned();
        let target = match kind {
            ReqKind::Land => version.as_str(),
            ReqKind::Revert => reverts.as_str(),
            ReqKind::Rollback => to.as_str(),
        };
        if target.is_empty() || (kind == ReqKind::Land && change.is_empty()) {
            return crate::err("usage", "排队请求缺少目标版本、撤回落地或退回提交");
        }
        Ok(Self {
            entry,
            kind,
            change,
            version,
            reverts,
            to,
            upto,
            message,
            files,
            who,
        })
    }

    pub fn target(&self) -> &str {
        match self.kind {
            ReqKind::Land => &self.version,
            ReqKind::Revert => &self.reverts,
            ReqKind::Rollback => &self.to,
        }
    }

    /// 现行确定请求号：`up/<机器号>/<本机条目号>/<种类>/<版本或目标>`。
    pub fn request_id(&self, machine_id: &str) -> String {
        format!(
            "up/{machine_id}/{}/{}/{}",
            self.entry,
            self.kind.as_str(),
            self.target()
        )
    }

    /// 过渡兼容旧格式请求号（见 `crate::compat::legacy_request_id`）。
    pub fn legacy_request_id(&self, machine_id: &str) -> String {
        crate::compat::legacy_request_id(machine_id, self.entry, self.kind, self.target())
    }
}

/// 本机发出排队请求的统一前缀。
pub fn machine_prefix(machine_id: &str) -> String {
    format!("up/{machine_id}/")
}

/// `cancel_late` 警报键：直接由请求号算出来。
pub fn cancel_late_alarm_key(rid: &str) -> String {
    format!("cancel_late:{rid}")
}

/// 从 `cancel_late:<rid>` 的 `<rid>` 解析普通落地请求的 `(本机条目号, 版本提交号)`；
/// 同时支持新格式 `up/<机器>/<号>/land/<版本>` 与旧格式 `up/<机器>/<号>/<版本>`。
pub fn parse_land_request_id(rid: &str) -> Option<(i64, &str)> {
    let rest = rid.strip_prefix("up/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [m, e, "land", ver] if !m.is_empty() && !ver.is_empty() => Some((e.parse().ok()?, ver)),
        [m, e, ver] if !m.is_empty() && !ver.is_empty() && *m != "rev" && *m != "rb" => {
            Some((e.parse().ok()?, ver))
        }
        _ => None,
    }
}

/// 从请求号推断种类（仅用于服务器队列条目缺失时的文案归类）。
pub fn kind_from_request_id(rid: &str) -> ReqKind {
    if rid.starts_with("up/rev/") {
        return ReqKind::Revert;
    }
    if rid.starts_with("up/rb/") {
        return ReqKind::Rollback;
    }
    let parts: Vec<&str> = rid.split('/').collect();
    match parts.get(3).copied() {
        Some("revert") => ReqKind::Revert,
        Some("rollback") => ReqKind::Rollback,
        _ => ReqKind::Land,
    }
}

/// 按精确请求号查服务器内核条目：先查新格式，未命中时再查 `compat` 里的旧格式。
pub(crate) fn lookup_server_entry(
    link: &mut dyn Link,
    machine_id: &str,
    ask: &LocalAsk,
) -> Result<Option<(String, Value)>> {
    let new_rid = ask.request_id(machine_id);
    if let Some(entry) = query_entry_by_rid(link, &new_rid)? {
        return Ok(Some((new_rid, entry)));
    }
    let old_rid = ask.legacy_request_id(machine_id);
    if old_rid != new_rid
        && let Some(entry) = query_entry_by_rid(link, &old_rid)?
    {
        return Ok(Some((old_rid, entry)));
    }
    Ok(None)
}

pub(crate) fn query_entry_by_rid(link: &mut dyn Link, rid: &str) -> Result<Option<Value>> {
    let said = link.call(json!({"op": "entry", "request_id": rid}))?;
    match answer(&said) {
        Ok(_) => Ok(Some(said)),
        Err((code, _)) if code == "not_found" => Ok(None),
        Err(_) => report_error(&said),
    }
}

/// 按本机前缀一次列出服务器上这台机器发过去、还没结束的排队请求（含旧前缀兼容）。
/// 返回 `(匹配的 request_id, 服务器条目 JSON)` 列表。
pub(crate) fn list_server_active(
    link: &mut dyn Link,
    machine_id: &str,
) -> Result<Vec<(String, Value)>> {
    let mut prefixes = vec![machine_prefix(machine_id)];
    prefixes.extend(crate::compat::legacy_extra_request_prefixes(machine_id));
    let mut out = vec![];
    let mut seen = HashSet::new();
    for prefix in &prefixes {
        let said = link.call(json!({
            "op": "queue",
            "all": false,
            "request_prefix": prefix,
        }))?;
        let got = crate::machine::checked(said)?;
        for e in got["entries"].as_array().into_iter().flatten() {
            let Some(rid) = e["request_id"].as_str() else {
                continue;
            };
            if !rid.starts_with(prefix.as_str()) {
                continue;
            }
            if seen.insert(rid.to_string()) {
                out.push((rid.to_string(), e.clone()));
            }
        }
    }
    Ok(out)
}
