//! 服务器排队条目与取消结果到本机钩子回答/文案的唯一映射层。
//!
//! 落地结果判定、同步取消（`pre_land_cancel`）与异步对账取消/收尾（`reconcile`）全部调用这里：
//! - 只有内容上的拒绝才变成客户端拒绝；环境故障（`detail.infra`、`error`/`missing`）、
//!   `busy`、`stale_session`、断流一律归入 [`ServerEntryOutcome::Transient`] / [`EnqueueReply::Transient`]；
//! - 合单请求带 `if_request` 撤回返回 `withdrawn: true` 时视为本机这一侧取消完成；
//! - 服务器处于 `landing` 或 `landed` 统一视为取消晚了（同步拒绝、异步记 `cancel_late:<rid>` 并按服务器结果收尾）。

use super::id::{LocalAsk, ReqKind, cancel_late_alarm_key};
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
pub(crate) const LANDED_THEN_REVERTED_DENY: &str =
    "服务器已落地但随后被撤回或退回，请同步后按需重新请求";

/// 服务器上某条排队请求对本机来说的归类结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEntryOutcome {
    /// 还在服务器上排队/询问/落地中。
    InLine { server_entry: i64, state: String },
    /// 服务器已落地；`live` 来自服务器内核（`None` 表示旧内核回答缺该字段，不默认按 `true`）。
    Landed {
        server_entry: i64,
        live: Option<bool>,
    },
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
                live: e["live"].as_bool(),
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
    /// 请求号此前已在服务器被撤回，绝不进队；本机应取消对应条目。
    Withdrawn,
    ContentDenied(String),
}

pub(crate) fn classify_enqueue_reply(said: &Value, kind: ReqKind) -> Result<EnqueueReply> {
    match answer(said) {
        Ok(v) => Ok(EnqueueReply::Queued(v.clone())),
        Err((code, _)) if code == "reverted" && kind == ReqKind::Revert => {
            Ok(EnqueueReply::AlreadyReverted)
        }
        Err((code, _)) if code == "withdrawn" => Ok(EnqueueReply::Withdrawn),
        Err((code, msg)) => {
            let code = crate::compat::normalize_legacy_rollback_upto_stale(kind, &code, said);
            match crate::reaction::classify(code) {
                crate::reaction::Reaction::Offline => report_error(said),
                crate::reaction::Reaction::Transient => Ok(EnqueueReply::Transient),
                _ => Ok(EnqueueReply::ContentDenied(enqueue_denial_text(
                    kind, code, &msg,
                ))),
            }
        }
    }
}

/// 向服务器发起条件取消（`op:"cancel"` + `if_request`）的统一结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelResult {
    /// 我这边已经办完（条目已取消、已撤回自己的合单请求、已被顶替、已终结或不存在）。
    Canceled,
    /// 服务器已经在落地或已经落地（`landing`/`landed`），取消晚了；带回答里的条目 JSON。
    TooLate {
        server_entry: i64,
        state: String,
        entry: Value,
    },
    /// 服务器 `pre-land` 拒绝了取消（`cancel_refused`）。
    Refused {
        server_entry: i64,
        reason: String,
        infra: bool,
    },
    /// 服务器 `pre-land` 回答取消待确认（`cancel_pending`），留待下轮重试。
    Pending { server_entry: i64, reason: String },
}

/// 按请求号向服务器发起条件取消（只带 `if_request`、不带 `entry`）：
/// 无论该请求是否排过队，服务器内核都会永久记下撤回，或返回其已落地/已结束/拒绝结果。
pub(crate) fn cancel_rid_on_server(link: &mut dyn Link, rid: &str) -> Result<CancelResult> {
    let said = link.call(json!({
        "op": "cancel",
        "if_request": rid,
    }))?;
    interpret_cancel_reply(&said, 0).map(|(res, _)| res)
}

/// 按本机请求的确定请求号向服务器直接发 `op:"cancel"`（只带 `if_request`、不带 `entry`）：
/// 无论该请求是否已排到，服务器内核都会永久记下撤回；若从未按新号排过（`queued: false`），
/// 再经 `compat` 同法对旧格式请求号发 `cancel {if_request}`。
pub(crate) fn cancel_ask_on_server(
    link: &mut dyn Link,
    machine_id: &str,
    ask: &LocalAsk,
) -> Result<CancelResult> {
    let rid = ask.request_id(machine_id);
    let said = link.call(json!({
        "op": "cancel",
        "if_request": rid,
    }))?;
    let (res, was_queued) = interpret_cancel_reply(&said, 0)?;
    if res == CancelResult::Canceled && !was_queued {
        if let Some(legacy_res) = crate::compat::cancel_legacy_request(link, machine_id, ask)? {
            return Ok(legacy_res);
        }
        return Ok(CancelResult::Canceled);
    }
    Ok(res)
}

fn interpret_cancel_reply(said: &Value, fallback_entry: i64) -> Result<(CancelResult, bool)> {
    let entry_of = |v: &Value| {
        v["entry"]
            .as_i64()
            .or_else(|| v["data"]["entry"].as_i64())
            .unwrap_or(fallback_entry)
    };
    match answer(said) {
        Ok(v) if v["withdrawn"] == true => {
            let was_queued = v["queued"].as_bool().unwrap_or(v["entry"].is_i64());
            Ok((CancelResult::Canceled, was_queued))
        }
        Ok(v) if matches!(v["state"].as_str(), Some("landing" | "landed")) => Ok((
            CancelResult::TooLate {
                server_entry: entry_of(v),
                state: v["state"].as_str().unwrap_or("landed").to_string(),
                entry: v.clone(),
            },
            true,
        )),
        Ok(_) => Ok((CancelResult::Canceled, true)),
        Err((code, _)) if matches!(code.as_str(), "not_found" | "replaced") => {
            Ok((CancelResult::Canceled, true))
        }
        Err((code, msg)) if code == "cancel_refused" => Ok((
            CancelResult::Refused {
                server_entry: entry_of(said),
                reason: msg,
                infra: said["data"]["infra"] == true,
            },
            true,
        )),
        Err((code, msg)) if code == "cancel_pending" => Ok((
            CancelResult::Pending {
                server_entry: entry_of(said),
                reason: msg,
            },
            true,
        )),
        Err(_) => report_error(said),
    }
}

/// 同步取消（`pre_land_cancel`）把 [`RetireOutcome`] 映射成钩子回答（唯一映射点）。
pub(crate) fn retire_hook_decision(kind: ReqKind, res: &super::RetireOutcome) -> Decision {
    match res {
        super::RetireOutcome::Retired => Decision::Allow,
        super::RetireOutcome::TooLate { server_entry, .. } => {
            Decision::Deny(late_cancel_text(kind, Some(*server_entry)))
        }
        super::RetireOutcome::Refused { reason, infra, .. } => {
            if *infra {
                Decision::InfraDeny(reason.clone())
            } else {
                Decision::Deny(reason.clone())
            }
        }
        super::RetireOutcome::Pending { reason } => Decision::pending(reason.clone()),
    }
}

/// 服务器终态条目在本机主干同步后应该如何收尾本机仍 `waiting` 的条目（唯一映射点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettleAction {
    Wait,
    CancelLocal,
    DenyAndRetry(String),
}

pub(crate) fn settle_action(outcome: &ServerEntryOutcome, caught_up: bool) -> SettleAction {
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
        ServerEntryOutcome::Landed {
            live: Some(false), ..
        } if caught_up => SettleAction::DenyAndRetry(LANDED_THEN_REVERTED_DENY.into()),
        ServerEntryOutcome::Landed { .. } => SettleAction::Wait,
    }
}

/// 结合旧服退回兼容（`compat::settle_legacy_rollback_without_upto`）决定本机收尾动作。
pub(crate) fn resolve_settle_action(
    run: &crate::run::Runner,
    kind: ReqKind,
    srv_e: &Value,
    outcome: &ServerEntryOutcome,
    caught_up: bool,
) -> Result<SettleAction> {
    match settle_action(outcome, caught_up) {
        SettleAction::Wait => {
            if let Some(reason) = crate::compat::settle_legacy_rollback_without_upto(
                run, kind, srv_e, outcome, caught_up,
            )? {
                Ok(SettleAction::DenyAndRetry(reason))
            } else {
                Ok(SettleAction::Wait)
            }
        }
        other => Ok(other),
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

fn is_infra_rejection(e: &Value) -> bool {
    e["detail"]["infra"] == true || matches!(e["reason"].as_str(), Some("error" | "missing"))
}

fn enqueue_denial_text(kind: ReqKind, code: &str, msg: &str) -> String {
    let label = match kind {
        ReqKind::Land => "落地",
        ReqKind::Revert => "撤回",
        ReqKind::Rollback => "退回",
    };
    if code == "upto_stale" {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landed_entry_without_live_does_not_default_to_true() {
        let out = ServerEntryOutcome::from_entry(&json!({"entry": 7, "state": "landed"}));
        assert_eq!(
            out,
            ServerEntryOutcome::Landed {
                server_entry: 7,
                live: None,
            }
        );
        assert_eq!(settle_action(&out, true), SettleAction::Wait);
    }

    #[test]
    fn settle_action_uses_same_rules_for_all_request_kinds() {
        let live_true = ServerEntryOutcome::Landed {
            server_entry: 3,
            live: Some(true),
        };
        assert_eq!(settle_action(&live_true, true), SettleAction::Wait);
        assert_eq!(settle_action(&live_true, false), SettleAction::Wait);

        let live_false = ServerEntryOutcome::Landed {
            server_entry: 4,
            live: Some(false),
        };
        assert_eq!(
            settle_action(&live_false, true),
            SettleAction::DenyAndRetry(LANDED_THEN_REVERTED_DENY.into())
        );
        assert_eq!(settle_action(&live_false, false), SettleAction::Wait);
    }

    #[test]
    fn rollback_upto_stale_is_content_denied_while_main_moved_is_transient() {
        let stale = json!({
            "ok": false,
            "error": "upto_stale",
            "message": "主干已经不在 aaaa，在 bbbb",
            "data": {"upto": "aaaa", "main": "bbbb"}
        });
        match classify_enqueue_reply(&stale, ReqKind::Rollback).unwrap() {
            EnqueueReply::ContentDenied(msg) => {
                assert!(msg.contains("upto_stale"), "{msg}");
                assert!(msg.contains("aigit revert --to"), "{msg}");
            }
            other => panic!("upto_stale must be ContentDenied, got {other:?}"),
        }

        // Modern transient `main_moved` (without `data.upto`) must retry next pass for all kinds.
        let transient = json!({
            "ok": false,
            "error": "main_moved",
            "message": "主干一直在动，没并进去，再请求一次"
        });
        for kind in [ReqKind::Land, ReqKind::Revert, ReqKind::Rollback] {
            assert!(
                matches!(
                    classify_enqueue_reply(&transient, kind).unwrap(),
                    EnqueueReply::Transient
                ),
                "{kind:?} main_moved must stay Transient"
            );
        }

        // Legacy server compat: rollback `main_moved` carrying `data.upto` normalizes to ContentDenied.
        let legacy_stale = json!({
            "ok": false,
            "error": "main_moved",
            "message": "主干已经不在 aaaa，在 bbbb",
            "data": {"upto": "aaaa", "main": "bbbb"}
        });
        match classify_enqueue_reply(&legacy_stale, ReqKind::Rollback).unwrap() {
            EnqueueReply::ContentDenied(msg) => {
                assert!(msg.contains("upto_stale"), "{msg}");
                assert!(msg.contains("aigit revert --to"), "{msg}");
            }
            other => panic!("legacy rollback main_moved with data.upto must deny, got {other:?}"),
        }
    }

    #[test]
    fn rejected_main_moved_with_infra_is_transient_and_waits() {
        let entry = json!({
            "entry": 9,
            "state": "rejected",
            "reason": "main_moved",
            "detail": {
                "attempts": 20,
                "message": "主干一直在变，试了多次都没赶上",
                "infra": true,
            }
        });
        let out = ServerEntryOutcome::from_entry(&entry);
        assert_eq!(out, ServerEntryOutcome::Transient { server_entry: 9 });
        assert_eq!(settle_action(&out, true), SettleAction::Wait);
    }
}
