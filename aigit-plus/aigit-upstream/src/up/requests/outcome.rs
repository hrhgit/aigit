//! 服务器排队条目与取消结果到本机钩子回答/文案的唯一映射层。
//!
//! 落地结果判定、同步取消（`pre_land_cancel`）与异步对账取消/收尾（`reconcile`）全部调用这里：
//! - 只有内容上的拒绝才变成客户端拒绝；环境故障（`detail.infra`、`error`/`missing`）、
//!   `busy`、`stale_session`、断流一律归入 [`ServerEntryOutcome::Transient`] / [`EnqueueReply::Transient`]；
//! - 合单请求带 `if_request` 撤回返回 `withdrawn: true` 时视为本机这一侧取消完成；
//! - 服务器处于 `landing` 或 `landed` 统一视为取消晚了（同步拒绝、异步记 `cancel_late:<rid>` 并按服务器结果收尾）。

use super::id::{ReqKind, cancel_late_alarm_key};
use crate::Result;
use crate::land::Decision;
use crate::link::{Link, answer};
use crate::machine::Machine;
use crate::up::report_error;
use serde_json::{Value, json};

pub(crate) const LATE_LANDED_NOTE: &str =
    "已经在落地或已经落了：以服务器的主干为准，要撤回请在服务器上 aigit revert";
pub(crate) const NOOP_AFTER_MAIN_MOVED_DENY: &str =
    "服务器判定这次落地没有改动（noop），主干随后又有变化；请同步后按需重新请求";
pub(crate) const ROLLBACK_DONE_DENY: &str =
    "服务器已经完成了这次退回主干（主干随后又有新变化），本机不再重复退回";
pub(crate) const LANDED_THEN_REVERTED_DENY: &str =
    "服务器已落地但随后被撤回或退回，请同步后按需重新请求";

/// 服务器上某条排队请求对本机来说的归类结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEntryOutcome {
    /// 还在服务器上排队/询问/落地中。
    InLine { server_entry: i64, state: String },
    /// 服务器已落地；`live` 来自服务器内核 `op:"entry"`，表示主干上该落地目前仍生效。
    Landed { server_entry: i64, live: bool },
    /// 服务器判定无改动（`noop`）。
    Noop { server_entry: i64 },
    /// 已在服务器取消、被本机撤回（`withdrawn`）或已被新版原位顶替（`replaced`）。
    CanceledOrWithdrawn { server_entry: i64 },
    /// 服务器因内容原因拒绝（冲突、规则/业务 hook 拒绝等），本机应照抄原因拒绝。
    ContentDenied { server_entry: i64, reason: String },
    /// 服务器侧环境故障（`detail.infra`、`reason: "error"|"missing"`），不变成客户端拒绝。
    Transient { server_entry: i64 },
}

impl ServerEntryOutcome {
    pub fn from_entry(e: &Value) -> Self {
        let server_entry = e["entry"].as_i64().unwrap_or(0);
        if e["withdrawn"] == true || e["replaced"] == true {
            return Self::CanceledOrWithdrawn { server_entry };
        }
        match e["state"].as_str().unwrap_or("") {
            "landed" => Self::Landed {
                server_entry,
                live: e["live"].as_bool().unwrap_or(true),
            },
            "noop" => Self::Noop { server_entry },
            "canceled" => Self::CanceledOrWithdrawn { server_entry },
            "rejected" => {
                if is_infra_rejection(e) {
                    Self::Transient { server_entry }
                } else {
                    Self::ContentDenied {
                        server_entry,
                        reason: denial_text(e),
                    }
                }
            }
            other => Self::InLine {
                server_entry,
                state: other.to_string(),
            },
        }
    }
}

/// 归类 `op:"enqueue"` / `op:"revert"` 的直接回答：瞬时/基础设施错误留待下轮重试。
#[derive(Debug, Clone)]
pub enum EnqueueReply {
    Queued(Value),
    Transient,
    AlreadyReverted,
    ContentDenied(String),
}

pub(crate) fn classify_enqueue_reply(said: &Value, kind: ReqKind) -> Result<EnqueueReply> {
    match answer(said) {
        Ok(v) => Ok(EnqueueReply::Queued(v.clone())),
        Err((code, _)) if code == "offline" => report_error(said),
        Err((code, _)) if is_transient_rpc_error(&code) => Ok(EnqueueReply::Transient),
        Err((code, _)) if code == "reverted" && kind == ReqKind::Revert => {
            Ok(EnqueueReply::AlreadyReverted)
        }
        Err((code, msg)) => Ok(EnqueueReply::ContentDenied(enqueue_denial_text(
            kind, &code, &msg,
        ))),
    }
}

/// 向服务器发起条件取消（`op:"cancel"` + `if_request`）的统一结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelResult {
    /// 我这边已经办完（条目已取消、已撤回自己的合单请求、已被顶替、已终结或不存在）。
    Canceled,
    /// 服务器已经在落地或已经落地（`landing`/`landed`），取消晚了。
    TooLate { server_entry: i64, state: String },
    /// 服务器 `pre-land` 拒绝了取消（`cancel_refused`）。
    Refused {
        server_entry: i64,
        reason: String,
        infra: bool,
    },
    /// 服务器 `pre-land` 回答取消待确认（`cancel_pending`），留待下轮重试。
    Pending { server_entry: i64, reason: String },
}

/// 对服务器上已查到的条目执行一次条件取消（带 `if_request`，不带随机 `request_id`）。
pub(crate) fn cancel_on_server(
    link: &mut dyn Link,
    matched_rid: &str,
    entry_json: &Value,
) -> Result<CancelResult> {
    let outcome = ServerEntryOutcome::from_entry(entry_json);
    let server_entry = match outcome {
        ServerEntryOutcome::CanceledOrWithdrawn { .. }
        | ServerEntryOutcome::Noop { .. }
        | ServerEntryOutcome::ContentDenied { .. }
        | ServerEntryOutcome::Transient { .. } => return Ok(CancelResult::Canceled),
        ServerEntryOutcome::Landed { server_entry, .. } => {
            return Ok(CancelResult::TooLate {
                server_entry,
                state: "landed".into(),
            });
        }
        ServerEntryOutcome::InLine {
            server_entry,
            state,
        } if state == "landing" => {
            return Ok(CancelResult::TooLate {
                server_entry,
                state,
            });
        }
        ServerEntryOutcome::InLine { server_entry, .. } => server_entry,
    };

    let said = link.call(json!({
        "op": "cancel",
        "entry": server_entry,
        "if_request": matched_rid,
    }))?;
    match answer(&said) {
        Ok(v) if v["withdrawn"] == true => Ok(CancelResult::Canceled),
        Ok(v) if matches!(v["state"].as_str(), Some("landing" | "landed")) => {
            Ok(CancelResult::TooLate {
                server_entry,
                state: v["state"].as_str().unwrap_or("landed").to_string(),
            })
        }
        Ok(_) => Ok(CancelResult::Canceled),
        Err((code, _)) if matches!(code.as_str(), "not_found" | "replaced") => {
            Ok(CancelResult::Canceled)
        }
        Err((code, msg)) if code == "cancel_refused" => Ok(CancelResult::Refused {
            server_entry,
            reason: msg,
            infra: said["data"]["infra"] == true,
        }),
        Err((code, msg)) if code == "cancel_pending" => Ok(CancelResult::Pending {
            server_entry,
            reason: msg,
        }),
        Err(_) => report_error(&said),
    }
}

/// 同步取消（`pre_land_cancel`）把 [`CancelResult`] 映射成钩子回答（唯一映射点）。
pub(crate) fn cancel_hook_decision(kind: ReqKind, res: &CancelResult) -> Decision {
    match res {
        CancelResult::Canceled => Decision::Allow,
        CancelResult::TooLate { server_entry, .. } => {
            Decision::Deny(late_cancel_text(kind, Some(*server_entry)))
        }
        CancelResult::Refused { reason, infra, .. } => {
            if *infra {
                Decision::InfraDeny(reason.clone())
            } else {
                Decision::Deny(reason.clone())
            }
        }
        CancelResult::Pending { reason, .. } => Decision::pending(reason.clone()),
    }
}

/// 服务器终态条目在本机主干同步后应该如何收尾本机仍 `waiting` 的条目（唯一映射点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettleAction {
    Wait,
    CancelLocal,
    DenyAndRetry(String),
}

pub(crate) fn settle_action(
    kind: ReqKind,
    outcome: &ServerEntryOutcome,
    caught_up: bool,
) -> SettleAction {
    match outcome {
        ServerEntryOutcome::InLine { .. } | ServerEntryOutcome::Transient { .. } => {
            SettleAction::Wait
        }
        ServerEntryOutcome::CanceledOrWithdrawn { .. } => SettleAction::CancelLocal,
        ServerEntryOutcome::ContentDenied { reason, .. } => {
            SettleAction::DenyAndRetry(reason.clone())
        }
        ServerEntryOutcome::Noop { .. } => {
            SettleAction::DenyAndRetry(NOOP_AFTER_MAIN_MOVED_DENY.into())
        }
        ServerEntryOutcome::Landed { live: true, .. } => {
            if caught_up && kind == ReqKind::Rollback {
                SettleAction::DenyAndRetry(ROLLBACK_DONE_DENY.into())
            } else {
                SettleAction::Wait
            }
        }
        ServerEntryOutcome::Landed { live: false, .. } => {
            if caught_up {
                let why = if kind == ReqKind::Rollback {
                    ROLLBACK_DONE_DENY
                } else {
                    LANDED_THEN_REVERTED_DENY
                };
                SettleAction::DenyAndRetry(why.into())
            } else {
                SettleAction::Wait
            }
        }
    }
}

/// 同步拒绝本机取消时给人看的话。
pub fn late_cancel_text(kind: ReqKind, server_entry: Option<i64>) -> String {
    let which = server_entry.map_or_else(String::new, |se| format!("（服务器请求 {se}）"));
    match kind {
        ReqKind::Revert => {
            format!("服务器上的撤回请求{which}已经在落地或已经落了，取消不了；以服务器的主干为准")
        }
        ReqKind::Rollback => {
            format!(
                "服务器上的退回主干请求{which}已经在落地或已经落了，取消不了；以服务器的主干为准"
            )
        }
        ReqKind::Land => format!(
            "服务器上的落地请求{which}已经在落地或已经落了，取消不了；以服务器的主干为准，要撤回请在服务器上 aigit revert"
        ),
    }
}

/// 异步取消晚了（或被服务器拒绝）时记录 `cancel_late:<rid>` 警报。
pub(crate) fn record_cancel_late(
    m: &Machine,
    rid: &str,
    kind: ReqKind,
    change: &str,
    target: &str,
    server_entry: i64,
    note: &str,
) -> Result<()> {
    let short = aigit_plugin_kit::short_id;
    let text = match kind {
        ReqKind::Revert => {
            let l = short(target);
            format!("本机取消了撤回 {l} 的请求，但服务器上的请求 {server_entry} {note}")
        }
        ReqKind::Rollback => {
            let t = short(target);
            format!("本机取消了退回到 {t} 的请求，但服务器上的请求 {server_entry} {note}")
        }
        ReqKind::Land => {
            let (c, v) = (short(change), short(target));
            format!(
                "本机取消了改动 {c} 这一版 {v} 的落地请求，但服务器上的请求 {server_entry} {note}"
            )
        }
    };
    m.state
        .alarm(&cancel_late_alarm_key(rid), &text, aigit_plugin_kit::now())
}

pub(crate) fn is_transient_rpc_error(code: &str) -> bool {
    matches!(code, "busy" | "stale_session" | "aigit" | "timeout")
}

fn is_infra_rejection(e: &Value) -> bool {
    e["detail"]["infra"] == true || matches!(e["reason"].as_str(), Some("error" | "missing"))
}

fn enqueue_denial_text(kind: ReqKind, code: &str, msg: &str) -> String {
    let label = match kind {
        ReqKind::Land => "落地",
        ReqKind::Revert => "撤回",
        ReqKind::Rollback => "退回",
    };
    if code == "main_moved" {
        format!(
            "服务器主干已前进（{code}），不转发{label}：{msg}；请先同步再重新运行 aigit revert --to"
        )
    } else {
        format!("服务器不收这个{label}请求（{code}）：{msg}")
    }
}

fn denial_text(e: &Value) -> String {
    let detail = &e["detail"];
    if let Some(msg) = detail["message"].as_str().filter(|s| !s.is_empty()) {
        return msg.to_string();
    }
    let reason = e["reason"].as_str().unwrap_or("");
    match detail {
        Value::Null => format!("服务器没有落地：{reason}"),
        d => format!("服务器没有落地：{reason} {d}"),
    }
}
