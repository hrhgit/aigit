//! 服务器侧取消查删原语：`pre-land(stage="cancel")`、`process_cancel_pending`、
//! `forward_cancels` 与 `cancel_superseded` 共用的唯一入口 [`find_and_cancel_on_server`]。
//!
//! - 每次向服务器发 `op:"cancel"` 生成唯一 `request_id`（S6 插件侧防护）；
//! - 识别他机同版本合单并返回 [`CancelServerOutcome::SharedInLine`]（S7 / upformal3 #19）；
//! - 区分 `cancel_refused` / `cancel_pending`（S10），缺失 `machine_id` 显式报错（M6）。

use super::{find_server_queue_entry_by_rid, request_id, show_on_server};
use crate::Result;
use crate::link::{Link, answer};
use crate::local::{Request, Superseded};
use crate::machine::Machine;
use crate::up::report_error;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const LATE_LANDED_NOTE: &str =
    "已经落了：以服务器的主干为准，要撤回请在服务器上 aigit revert";
pub(super) const LATE_SHARED_NOTE: &str = "还有别的机器在排同一版，取消不了：以服务器的主干为准";

/// 要到服务器上核对并取消的一条目标（覆盖普通落地、单次撤回、退回主干与 `superseded` 项）。
#[derive(Debug, Clone, Copy)]
pub struct CancelTarget<'a> {
    pub local_entry: i64,
    pub change: &'a str,
    pub version: &'a str,
    pub reverts: &'a str,
    pub rollback_to: &'a str,
    pub server_entry: Option<i64>,
}

impl<'a> CancelTarget<'a> {
    pub fn from_request(r: &'a Request) -> Self {
        Self {
            local_entry: r.entry,
            change: &r.change,
            version: &r.version,
            reverts: &r.reverts,
            rollback_to: &r.rollback_to,
            server_entry: r.server_entry,
        }
    }

    pub fn from_superseded(item: &'a Superseded) -> Self {
        Self {
            local_entry: item.local_entry,
            change: &item.change,
            version: &item.version,
            reverts: &item.reverts,
            rollback_to: &item.rollback_to,
            server_entry: item.server_entry,
        }
    }

    fn is_land(&self) -> bool {
        self.reverts.is_empty() && self.rollback_to.is_empty()
    }
}

/// 向服务器核对并取消一条请求的统一结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelServerOutcome {
    /// 服务器已确认取消、已终结（`rejected`/`noop`/`canceled`）、被新版原位顶替或服务器上不存在。
    /// `note_superseded` 为真表示未拿到 `server_entry` 且服务器上暂未找到（可能仍在途），需宽限期内兜底。
    Canceled {
        server_entry: Option<i64>,
        note_superseded: bool,
    },
    /// 服务器已经在落地或已经落地（`state` 为 `"landing"` 或 `"landed"`），无法取消。
    TooLate { server_entry: i64, state: String },
    /// 同一版本还有别的机器在服务器上排队（合单的 `entry` 属于他机 `request_id`，S7 / upformal3 #19）。
    SharedInLine { server_entry: i64, state: String },
    /// 服务器侧取消钩子明确拒绝（`cancel_refused`，S10）。
    Refused { server_entry: i64, reason: String },
    /// 服务器侧取消暂未定（`cancel_pending`，S10），留待下次同步继续确认。
    Pending { server_entry: i64, reason: String },
}

/// 同步拒绝本机取消（`cancel_refused`）时返回给调用方的原因。
pub fn late_cancel_reason(r: &Request, server_entry: Option<i64>) -> String {
    let which = server_entry.map_or_else(String::new, |se| format!("（服务器请求 {se}）"));
    if r.is_revert() {
        format!("服务器上的撤回请求{which}已经在落地或已经落了，取消不了；以服务器的主干为准")
    } else if r.is_rollback() {
        format!("服务器上的退回主干请求{which}已经在落地或已经落了，取消不了；以服务器的主干为准")
    } else {
        format!(
            "服务器上的落地请求{which}已经在落地或已经落了，取消不了；以服务器的主干为准，要撤回请在服务器上 aigit revert"
        )
    }
}

/// 同一版本在服务器上被合并进别的机器的排队项时，返回给本机的明确拒绝说明（S7 / upformal3 #19）。
pub fn shared_cancel_reason(r: &Request, server_entry: i64) -> String {
    if r.is_revert() {
        format!(
            "服务器上同一撤回还有别的机器在排队（服务器请求 {server_entry}），取消不了；以服务器的主干为准"
        )
    } else if r.is_rollback() {
        format!(
            "服务器上同一退回主干还有别的机器在排队（服务器请求 {server_entry}），取消不了；以服务器的主干为准"
        )
    } else {
        format!(
            "同一版还有别的机器在服务器上排队（服务器请求 {server_entry}），取消不了；以服务器的主干为准"
        )
    }
}

pub(super) fn record_cancel_late(
    m: &Machine,
    target: &CancelTarget<'_>,
    server_entry: i64,
    note: &str,
) -> Result<()> {
    let short = aigit_plugin_kit::short_id;
    let (kind, text) = if !target.reverts.is_empty() {
        let l = short(target.reverts);
        (
            format!("cancel_late:revert@{l}"),
            format!("本机取消了撤回 {l} 的请求，但服务器上的请求 {server_entry} {note}"),
        )
    } else if !target.rollback_to.is_empty() {
        let t = short(target.rollback_to);
        (
            format!("cancel_late:to@{t}"),
            format!("本机取消了退回到 {t} 的请求，但服务器上的请求 {server_entry} {note}"),
        )
    } else {
        let (c, v) = (short(target.change), short(target.version));
        (
            format!("cancel_late:{c}@{v}"),
            format!(
                "本机取消了改动 {c} 这一版 {v} 的落地请求，但服务器上的请求 {server_entry} {note}"
            ),
        )
    };
    m.state.alarm(&kind, &text, aigit_plugin_kit::now())
}

fn server_target_matches(e: &Value, t: &CancelTarget<'_>) -> bool {
    if !t.reverts.is_empty() {
        e["reverts"].as_str() == Some(t.reverts)
    } else if !t.rollback_to.is_empty() {
        e["to"].as_str() == Some(t.rollback_to)
    } else {
        e["change"].as_str() == Some(t.change)
            && e["version"].as_str() == Some(t.version)
            && e["reverts"].is_null()
            && e["to"].is_null()
    }
}

/// 每次发 `op:"cancel"` 生成唯一 `request_id`，避免服务器内核 7 天回答缓存复用旧的 `landing`/`cancel_pending`（S6）。
fn fresh_cancel_rid(entry: i64) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("up/cancel/{entry}/{}-{nanos}-{seq}", std::process::id())
}

fn inspect_server_entry(
    e: &Value,
    entry: i64,
    expected_rid: Option<&str>,
    target: &CancelTarget<'_>,
) -> Option<CancelServerOutcome> {
    let rid_matches = expected_rid.is_none_or(|rid| e["request_id"].as_str() == Some(rid));
    let state = e["state"].as_str().unwrap_or("");
    if !rid_matches {
        if !server_target_matches(e, target) {
            return Some(CancelServerOutcome::Canceled {
                server_entry: None,
                note_superseded: false,
            });
        }
        return Some(match state {
            "canceled" | "rejected" | "noop" => CancelServerOutcome::Canceled {
                server_entry: Some(entry),
                note_superseded: false,
            },
            "landing" | "landed" => CancelServerOutcome::TooLate {
                server_entry: entry,
                state: state.to_string(),
            },
            _ => CancelServerOutcome::SharedInLine {
                server_entry: entry,
                state: state.to_string(),
            },
        });
    }
    match state {
        "canceled" | "rejected" | "noop" => Some(CancelServerOutcome::Canceled {
            server_entry: Some(entry),
            note_superseded: false,
        }),
        "landing" | "landed" => Some(CancelServerOutcome::TooLate {
            server_entry: entry,
            state: state.to_string(),
        }),
        _ => None,
    }
}

fn try_cancel_server_entry(
    link: &mut dyn Link,
    entry: i64,
    expected_rid: Option<&str>,
    target: &CancelTarget<'_>,
) -> Result<CancelServerOutcome> {
    let said = link.call(json!({"op": "entry", "entry": entry}))?;
    match answer(&said) {
        Ok(e) => {
            if let Some(done) = inspect_server_entry(e, entry, expected_rid, target) {
                return Ok(done);
            }
        }
        Err((code, _)) if code == "not_found" => {
            return Ok(CancelServerOutcome::Canceled {
                server_entry: Some(entry),
                note_superseded: false,
            });
        }
        Err(_) => return report_error(&said),
    }

    let req = json!({"op": "cancel", "entry": entry, "request_id": fresh_cancel_rid(entry)});
    let said = link.call(req)?;
    match answer(&said) {
        Ok(v) if matches!(v["state"].as_str(), Some("landing" | "landed")) => {
            Ok(CancelServerOutcome::TooLate {
                server_entry: entry,
                state: v["state"].as_str().unwrap_or("landed").to_string(),
            })
        }
        Ok(_) => Ok(CancelServerOutcome::Canceled {
            server_entry: Some(entry),
            note_superseded: false,
        }),
        Err((code, _)) if code == "not_found" => Ok(CancelServerOutcome::Canceled {
            server_entry: Some(entry),
            note_superseded: false,
        }),
        Err((code, msg)) if code == "cancel_refused" => Ok(CancelServerOutcome::Refused {
            server_entry: entry,
            reason: msg,
        }),
        Err((code, msg)) if code == "cancel_pending" => Ok(CancelServerOutcome::Pending {
            server_entry: entry,
            reason: msg,
        }),
        Err(_) => report_error(&said),
    }
}

fn find_active_shared_entry(
    link: &mut dyn Link,
    target: &CancelTarget<'_>,
) -> Result<Option<(i64, String)>> {
    let said = link.call(json!({"op": "queue", "all": false}))?;
    let got = crate::machine::checked(said)?;
    let found = got["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|e| server_target_matches(e, target))
        .and_then(|e| {
            let se = e["entry"].as_i64()?;
            let st = e["state"].as_str().unwrap_or("queued").to_string();
            Some((se, st))
        });
    Ok(found)
}

/// 唯一入口：到服务器上查找并取消目标请求。
pub fn find_and_cancel_on_server(
    m: &Machine,
    link: &mut dyn Link,
    target: &CancelTarget<'_>,
) -> Result<CancelServerOutcome> {
    let id = m.machine_id()?.unwrap_or_default();
    if id.is_empty() {
        return crate::err("aigit", "拿不到本机机器号，无法到服务器核对并取消请求");
    }
    let expected_rid = (target.local_entry > 0).then(|| {
        request_id(
            &id,
            target.local_entry,
            target.version,
            target.reverts,
            target.rollback_to,
        )
    });
    if let Some(se) = target.server_entry {
        return try_cancel_server_entry(link, se, expected_rid.as_deref(), target);
    }
    let Some(rid) = expected_rid else {
        // 过渡兼容（2027-03-01 后可删）：旧库 superseded 无 local_entry 且无 server_entry 时绝不盲猜误杀。
        return Ok(CancelServerOutcome::Canceled {
            server_entry: None,
            note_superseded: false,
        });
    };
    let found = if target.is_land() {
        match show_on_server(link, target.change)? {
            Some(shown) if shown["queue"]["request_id"].as_str() == Some(rid.as_str()) => {
                shown["queue"]["entry"].as_i64()
            }
            Some(shown) if !shown["queue"].is_null() => find_server_queue_entry_by_rid(link, &rid)?,
            _ => None,
        }
    } else {
        find_server_queue_entry_by_rid(link, &rid)?
    };
    if let Some(se) = found {
        return try_cancel_server_entry(link, se, Some(&rid), target);
    }
    if let Some((se, state)) = find_active_shared_entry(link, target)? {
        return Ok(if state == "landing" {
            CancelServerOutcome::TooLate {
                server_entry: se,
                state,
            }
        } else {
            CancelServerOutcome::SharedInLine {
                server_entry: se,
                state,
            }
        });
    }
    Ok(CancelServerOutcome::Canceled {
        server_entry: None,
        note_superseded: true,
    })
}

/// 兼容旧名：`cancel_request_on_server` 直接转发给 [`find_and_cancel_on_server`]。
pub fn cancel_request_on_server(
    m: &Machine,
    link: &mut dyn Link,
    r: &Request,
) -> Result<CancelServerOutcome> {
    find_and_cancel_on_server(m, link, &CancelTarget::from_request(r))
}
