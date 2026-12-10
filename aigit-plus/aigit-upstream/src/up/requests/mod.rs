//! 排队请求（落地、撤回、退回主干）的无状态对账模块。
//!
//! 客户端不再维护影子请求表（`requests`/`superseded`），每轮同步只比对本机活跃队列与
//! 服务器活跃队列，按确定请求号 `up/<机器号>/<本机条目号>/<种类>/<目标>` 补齐取消、发送与收尾。
//!
//! **统一作废规则**：本机作废一个请求号（取消、拒绝、清掉 `want_cancel`）之前，一律经
//! [`retire_request`] 先向服务器发 `cancel {if_request: <请求号>}` 了结；只有服务器确认已撤回
//! 或已结束（未落地），才在一笔事务里清 `want_cancel` 并写 `denials`，随后在本机收尾。

pub mod id;
pub mod outcome;
mod reconcile;
mod send;

pub use id::{LocalAsk, ReqKind, cancel_late_alarm_key, kind_from_request_id, parse_request_id};
pub use reconcile::{LocalQueue, read_local_queue, reconcile_requests};

use super::report_error;
use crate::Result;
use crate::link::{Link, answer};
use crate::local::Denial;
use crate::machine::Machine;
use outcome::{CancelResult, ServerEntryOutcome, SettleAction};
use serde_json::{Value, json};

/// 本机作废一条请求的方式：取消，或带理由拒绝。
#[derive(Debug, Clone)]
pub(crate) enum RetireMode {
    Cancel,
    Reject {
        reason: String,
        /// 阶段 C 已在 `follow_main` 后确认本机主干追平服务器（`caught_up == true`）：
        /// 服务器回答 `state == "landed"` 且按 `resolve_settle_action` 仍需拒收（已撤回
        /// `live == false`，或旧服退回提交缺 `Aigit-Rollback-Upto` 经 `compat` 兜底）时，
        /// 视同已了结并写 `denials` 收尾本机条目。
        allow_settled_landed: bool,
    },
}

/// 本机作废请求的目标形态。
pub(crate) enum RetireTarget<'a> {
    /// 同步对账路径：服务器了结后写 `denials` 并经本机长连接发 `cancel`/`retry`。
    ApplyLocal(&'a LocalAsk),
    /// `pre-land(stage="cancel")` 钩子内：服务器了结后写 `denials`，由钩子返 `Allow` 交内核收尾。
    HookOnly(&'a LocalAsk),
    /// 本机活跃队列已无对应条目（孤立服务器条目或孤立 `want_cancel`）：服务器了结后只清 `want_cancel`。
    Orphan,
}

/// [`retire_request`] 的返回结果：只有 [`RetireOutcome::Retired`] 表示服务器已了结且本机已作废。
#[derive(Debug, Clone)]
pub(crate) enum RetireOutcome {
    Retired,
    TooLate {
        server_entry: i64,
        state: String,
        entry: Value,
    },
    Refused {
        server_entry: i64,
        reason: String,
        infra: bool,
    },
    Pending {
        reason: String,
    },
}

/// 唯一办理本机请求号作废的入口（替代旧的 `cancel_local_entry` 与 `deny_and_retry_local`）：
/// 1. 不分送出过没有，先向服务器发 `cancel {if_request: <rid>}`（未排过且带 `ask` 时经 `compat` 同法问旧号）；
/// 2. 服务器连不上或出错直接返 `Err`，什么都不作废；
/// 3. 服务器答 `cancel_pending` 什么都不作废，留待下轮；
/// 4. 服务器答已撤回或已结束（未落地）：在一笔事务里删 `want_cancel` 并写 `denials`，
///    `ApplyLocal` 随后经本机长连接发 `cancel` 或 `retry`；
/// 5. 服务器答已在落地或已落地（`TooLate`）：不作废（仅阶段 C 已追平主干的 `allow_settled_landed` 例外），
///    若是取消路径则清掉过期的 `want_cancel` 并把条目交回调用方按已落地路径跟主干。
pub(crate) fn retire_request(
    m: &Machine,
    link: &mut dyn Link,
    machine_id: &str,
    rid: &str,
    target: RetireTarget<'_>,
    mode: RetireMode,
) -> Result<RetireOutcome> {
    let ask_opt = match target {
        RetireTarget::ApplyLocal(a) | RetireTarget::HookOnly(a) => Some(a),
        RetireTarget::Orphan => None,
    };
    let legacy_rid = ask_opt.map(|a| a.legacy_request_id(machine_id));
    let cancel_res = match ask_opt {
        Some(ask) => outcome::cancel_ask_on_server(link, machine_id, ask)?,
        None => outcome::cancel_rid_on_server(link, rid)?,
    };

    let (denial, allow_settled_landed) = match &mode {
        RetireMode::Cancel => (Denial::Canceled, false),
        RetireMode::Reject {
            reason,
            allow_settled_landed,
        } => (Denial::Rejected(reason.clone()), *allow_settled_landed),
    };

    match cancel_res {
        CancelResult::Canceled => {
            commit_local_retire(m, rid, legacy_rid.as_deref(), target, &denial)
        }
        CancelResult::TooLate {
            server_entry,
            state,
            entry,
        } => {
            if allow_settled_landed
                && state == "landed"
                && let Some(ask) = ask_opt
            {
                let settled = crate::compat::ensure_live_for_landed(link, &entry, Some(rid))?;
                let out = ServerEntryOutcome::from_entry(&settled);
                if let SettleAction::DenyAndRetry(why) =
                    outcome::resolve_settle_action(&m.run, ask.kind, &settled, &out, true)?
                {
                    return commit_local_retire(
                        m,
                        rid,
                        legacy_rid.as_deref(),
                        target,
                        &Denial::Rejected(why),
                    );
                }
            }
            if matches!(mode, RetireMode::Cancel) {
                m.state.record_settled(rid, legacy_rid.as_deref(), None)?;
            }
            Ok(RetireOutcome::TooLate {
                server_entry,
                state,
                entry,
            })
        }
        CancelResult::Refused {
            server_entry,
            reason,
            infra,
        } => {
            if matches!(mode, RetireMode::Cancel) {
                m.state.record_settled(rid, legacy_rid.as_deref(), None)?;
            }
            Ok(RetireOutcome::Refused {
                server_entry,
                reason,
                infra,
            })
        }
        CancelResult::Pending { reason, .. } => Ok(RetireOutcome::Pending { reason }),
    }
}

fn commit_local_retire(
    m: &Machine,
    rid: &str,
    legacy_rid: Option<&str>,
    target: RetireTarget<'_>,
    denial: &Denial,
) -> Result<RetireOutcome> {
    match target {
        RetireTarget::Orphan => {
            m.state.record_settled(rid, legacy_rid, None)?;
            Ok(RetireOutcome::Retired)
        }
        RetireTarget::HookOnly(_) => {
            m.state.record_settled(rid, legacy_rid, Some(denial))?;
            Ok(RetireOutcome::Retired)
        }
        RetireTarget::ApplyLocal(ask) => {
            m.state.record_settled(rid, legacy_rid, Some(denial))?;
            let _ = finish_local_from_denial(m, ask, denial);
            Ok(RetireOutcome::Retired)
        }
    }
}

/// 照已落盘的 `denials` 行（服务器已经了结）经本机长连接补发 `cancel` 或 `retry` 收尾。
pub(crate) fn finish_local_from_denial(m: &Machine, ask: &LocalAsk, denial: &Denial) -> bool {
    match denial {
        Denial::Canceled => {
            let said = m.local_raw(&json!({"op": "cancel", "entry": ask.entry}));
            let state = said["state"].as_str().unwrap_or("");
            said["ok"] == true || matches!(state, "canceled" | "landed" | "rejected" | "noop")
        }
        Denial::Rejected(_) => {
            let said = m.local_raw(&json!({"op": "retry", "entry": ask.entry}));
            said["ok"] == true
                && (said["retried"] == true
                    || matches!(
                        said["state"].as_str(),
                        Some("queued" | "asking" | "landed" | "canceled" | "rejected" | "noop")
                    ))
        }
    }
}

/// 服务器上的 `show`；服务器上还没有这个改动时是 `None`。
pub(super) fn show_on_server(link: &mut dyn Link, change: &str) -> Result<Option<Value>> {
    let said = link.call(json!({"op": "show", "id": change}))?;
    match answer(&said) {
        Ok(_) => Ok(Some(said)),
        Err((code, _)) if code == "not_found" => Ok(None),
        Err(_) => report_error(&said),
    }
}
