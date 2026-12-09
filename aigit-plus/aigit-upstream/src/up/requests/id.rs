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

    /// 从原始队列条目 JSON 取这类请求的目标提交号（`land`→`version`、`revert`→`reverts`、`rollback`→`to`）。
    pub fn target_in(self, v: &Value) -> &str {
        match self {
            ReqKind::Land => v["version"].as_str().unwrap_or(""),
            ReqKind::Revert => v["reverts"].as_str().unwrap_or(""),
            ReqKind::Rollback => v["to"].as_str().unwrap_or(""),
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
        let target = kind.target_in(v);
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

    /// 按与 [`LocalAsk::target`] 同一规则从原始队列条目 JSON 取目标提交号。
    pub fn target_of(v: &Value) -> &str {
        ReqKind::from_json(v).target_in(v)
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

/// 全部多机排队请求共用的请求号前缀（现行 `up/<机器>/…` 与旧 `up/rev/`、`up/rb/` 均落在此前缀下）。
pub const UPSTREAM_REQUEST_PREFIX: &str = "up/";

/// 从请求号解析出的多机排队请求标识（现行与 `compat` 旧格式统一为同一结构）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedRequestId<'a> {
    pub machine: &'a str,
    pub entry: i64,
    pub kind: ReqKind,
    pub target: &'a str,
}

/// 解析现行请求号 `up/<机器>/<本机号>/<种类>/<目标>`；未命中时委托 `compat` 认旧格式。
pub fn parse_request_id(rid: &str) -> Option<ParsedRequestId<'_>> {
    let rest = rid.strip_prefix(UPSTREAM_REQUEST_PREFIX)?;
    let parts: Vec<&str> = rest.split('/').collect();
    if let [machine, entry, kind, target] = parts.as_slice()
        && !machine.is_empty()
        && !target.is_empty()
        && let Ok(entry) = entry.parse::<i64>()
        && let Some(kind) = match *kind {
            "land" => Some(ReqKind::Land),
            "revert" => Some(ReqKind::Revert),
            "rollback" => Some(ReqKind::Rollback),
            _ => None,
        }
    {
        return Some(ParsedRequestId {
            machine,
            entry,
            kind,
            target,
        });
    }
    crate::compat::parse_legacy_request_id(rid)
}

/// `cancel_late` 警报键：直接由请求号算出来。
pub fn cancel_late_alarm_key(rid: &str) -> String {
    format!("cancel_late:{rid}")
}

/// 从 `cancel_late:<rid>` 的 `<rid>` 解析普通落地请求的 `(本机条目号, 版本提交号)`。
pub fn parse_land_request_id(rid: &str) -> Option<(i64, &str)> {
    let p = parse_request_id(rid)?;
    (p.kind == ReqKind::Land).then_some((p.entry, p.target))
}

/// 从请求号推断种类（仅用于服务器队列条目缺失时的文案归类）。
pub fn kind_from_request_id(rid: &str) -> ReqKind {
    parse_request_id(rid).map_or(ReqKind::Land, |p| p.kind)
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

/// 唯一列在排多机请求的函数：发一次 `op:"queue"`（`request_prefix: "up/"`），
/// 回来后按请求号解析归属机器并去重；`only_machine` 非空时只保留该机器的条目。
/// 返回 `(机器号, request_id, 条目 JSON)` 列表。
pub(crate) fn list_active_requests<F>(
    mut ask: F,
    only_machine: Option<&str>,
) -> Result<Vec<(String, String, Value)>>
where
    F: FnMut(Value) -> Result<Value>,
{
    let got = ask(json!({
        "op": "queue",
        "all": false,
        "request_prefix": UPSTREAM_REQUEST_PREFIX,
    }))?;
    let mut out = vec![];
    let mut seen = HashSet::new();
    for e in got["entries"].as_array().into_iter().flatten() {
        let Some(rid) = e["request_id"].as_str() else {
            continue;
        };
        let Some(parsed) = parse_request_id(rid) else {
            continue;
        };
        if let Some(mid) = only_machine
            && parsed.machine != mid
        {
            continue;
        }
        if seen.insert(rid.to_string()) {
            out.push((parsed.machine.to_string(), rid.to_string(), e.clone()));
        }
    }
    Ok(out)
}

/// 客户端列服务器上属于本机、还没结束的排队请求（共用 [`list_active_requests`]）。
pub(crate) fn list_server_active(
    link: &mut dyn Link,
    machine_id: &str,
) -> Result<Vec<(String, Value)>> {
    let rows = list_active_requests(
        |req| crate::machine::checked(link.call(req)?),
        Some(machine_id),
    )?;
    Ok(rows.into_iter().map(|(_, rid, e)| (rid, e)).collect())
}
