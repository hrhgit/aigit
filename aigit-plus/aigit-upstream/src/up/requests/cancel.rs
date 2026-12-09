//! 异步取消状态迁移：`cancel_superseded`、`process_cancel_pending`、`forward_cancels`
//! 与 `finish_canceling`，全部复用 [`find_and_cancel_on_server`]（见 `cancel_rpc.rs`）。

use super::cancel_rpc::{
    CancelServerOutcome, CancelTarget, LATE_LANDED_NOTE, LATE_SHARED_NOTE,
    find_and_cancel_on_server, record_cancel_late,
};
use super::local_target_matches;
use crate::Result;
use crate::link::Link;
use crate::local::Request;
use crate::machine::Machine;
use serde_json::json;

/// 服务器上未命中 `request_id`、又可能仍在路上的 `superseded` 记录保留宽限期（秒），
/// 防止旧连接已派生的 `aigit request` 子进程晚到落库后漏取消。
const SUPERSEDED_KEEP_SECS: i64 = 600;

/// 处理 `superseded` 表里的旧请求：统一走 [`find_and_cancel_on_server`]；
/// 服务器仅在 `landing` 或 `cancel_pending` 时保留待下轮重试、不写假 `cancel_late`（M6/S10）。
pub(super) fn cancel_superseded(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    let now = aigit_plugin_kit::now();
    for item in m.state.superseded()? {
        let target = CancelTarget::from_superseded(&item);
        match find_and_cancel_on_server(m, link, &target)? {
            CancelServerOutcome::Canceled {
                note_superseded: false,
                ..
            } => m.state.clear_superseded(item.id)?,
            CancelServerOutcome::Canceled {
                note_superseded: true,
                ..
            } => {
                if item.created == 0 || now.saturating_sub(item.created) >= SUPERSEDED_KEEP_SECS {
                    m.state.clear_superseded(item.id)?;
                }
            }
            CancelServerOutcome::TooLate {
                server_entry,
                state,
            } if state == "landing" => {
                m.state.set_superseded_server_entry(item.id, server_entry)?;
            }
            CancelServerOutcome::TooLate { server_entry, .. } => {
                record_cancel_late(m, &target, server_entry, LATE_LANDED_NOTE)?;
                m.state.clear_superseded(item.id)?;
            }
            CancelServerOutcome::SharedInLine { server_entry, .. } => {
                record_cancel_late(m, &target, server_entry, LATE_SHARED_NOTE)?;
                m.state.clear_superseded(item.id)?;
            }
            CancelServerOutcome::Refused {
                server_entry,
                reason,
            } => {
                record_cancel_late(
                    m,
                    &target,
                    server_entry,
                    &format!("取消被服务器拒绝：{reason}"),
                )?;
                m.state.clear_superseded(item.id)?;
            }
            CancelServerOutcome::Pending { server_entry, .. } => {
                m.state.set_superseded_server_entry(item.id, server_entry)?;
            }
        }
    }
    Ok(())
}

/// 处理断网/抢锁失败/中断留下的 `cancel_pending` 请求：统一走 [`find_and_cancel_on_server`]。
fn process_cancel_pending(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    for r in m.state.requests(&["cancel_pending"])? {
        let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
        if local["ok"] != true && local["error"] != "not_found" {
            // S9：本机中心暂时不可用（如 busy），跳过留待下轮，绝不当成已结束。
            continue;
        }
        let same_target = local["ok"] == true && local_target_matches(&local, &r);
        if same_target && local["state"].as_str() == Some("landed") {
            m.state
                .move_request(r.entry, &r.version, "cancel_pending", "landed", None, "")?;
            continue;
        }
        let local_still_waiting = same_target
            && matches!(
                local["state"].as_str(),
                Some("waiting" | "queued" | "asking")
            );
        // S8：即使本机已变 `rejected`/`noop`，仍向服务器确认取消，避免服务器条目泄漏后落地。
        let target = CancelTarget::from_request(&r);
        let outcome = find_and_cancel_on_server(m, link, &target)?;
        apply_pending_outcome(m, &r, &target, local_still_waiting, outcome)?;
    }
    Ok(())
}

fn apply_pending_outcome(
    m: &mut Machine,
    r: &Request,
    target: &CancelTarget<'_>,
    local_still_waiting: bool,
    outcome: CancelServerOutcome,
) -> Result<()> {
    match outcome {
        CancelServerOutcome::Canceled {
            server_entry,
            note_superseded,
        } => {
            if note_superseded {
                m.state.note_superseded(
                    r.entry,
                    &r.change,
                    &r.version,
                    &r.reverts,
                    &r.rollback_to,
                    None,
                )?;
            }
            let next = if local_still_waiting {
                "canceling"
            } else {
                "canceled"
            };
            m.state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                next,
                server_entry,
                "服务器已确认取消",
            )?;
        }
        CancelServerOutcome::TooLate {
            server_entry,
            state,
        } if state == "landing" => {
            // M6：服务器仅在 landing，不提前写假 cancel_late，保存 server_entry 下轮再看终态。
            m.state
                .set_server_entry_if_cancel_pending(r.entry, &r.version, Some(server_entry))?;
        }
        CancelServerOutcome::TooLate { server_entry, .. } => {
            record_cancel_late(m, target, server_entry, LATE_LANDED_NOTE)?;
            let next = if local_still_waiting {
                m.server_main = None;
                "settling"
            } else {
                "canceled"
            };
            let why = if local_still_waiting {
                ""
            } else {
                "服务器已落地，本机条目已结束"
            };
            m.state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                next,
                Some(server_entry),
                why,
            )?;
        }
        CancelServerOutcome::SharedInLine { server_entry, .. } => {
            record_cancel_late(m, target, server_entry, LATE_SHARED_NOTE)?;
            let next = if local_still_waiting {
                "sent"
            } else {
                "canceled"
            };
            m.state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                next,
                Some(server_entry),
                "",
            )?;
        }
        CancelServerOutcome::Refused {
            server_entry,
            reason,
        } => {
            record_cancel_late(
                m,
                target,
                server_entry,
                &format!("取消被服务器拒绝：{reason}"),
            )?;
            let next = if local_still_waiting {
                "sent"
            } else {
                "canceled"
            };
            m.state.move_request(
                r.entry,
                &r.version,
                "cancel_pending",
                next,
                Some(server_entry),
                &reason,
            )?;
        }
        CancelServerOutcome::Pending { server_entry, .. } => {
            m.state
                .set_server_entry_if_cancel_pending(r.entry, &r.version, Some(server_entry))?;
        }
    }
    Ok(())
}

/// 统一转发本机已取消、原位换版或被同链前置钩子拒绝（S11）的请求：
/// 先处理 `cancel_pending`，再检查 `new`/`sending`/`sent`，最后清 `superseded`。
pub(super) fn forward_cancels(m: &mut Machine, link: &mut dyn Link) -> Result<()> {
    process_cancel_pending(m, link)?;
    for r in m.state.requests(&["new", "sending", "sent"])? {
        let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
        if local["ok"] != true {
            continue;
        }
        let target_same = local_target_matches(&local, &r);
        let local_state = local["state"].as_str().unwrap_or("");
        let canceled = local_state == "canceled" && target_same;
        let replaced = !target_same;
        let rejected_here = local_state == "rejected" && target_same;
        if !canceled && !replaced && !rejected_here {
            continue;
        }
        if matches!(r.state.as_str(), "sending" | "sent") {
            let target = CancelTarget::from_request(&r);
            let outcome = find_and_cancel_on_server(m, link, &target)?;
            apply_forward_outcome(m, &r, &target, outcome)?;
        }
        let why = if replaced {
            "本机换了新版本"
        } else if rejected_here {
            "本机其他落地前检查已拒绝"
        } else {
            "本机取消了"
        };
        m.state
            .move_request(r.entry, &r.version, &r.state, "canceled", None, why)?;
    }
    cancel_superseded(m, link)?;
    Ok(())
}

fn apply_forward_outcome(
    m: &Machine,
    r: &Request,
    target: &CancelTarget<'_>,
    outcome: CancelServerOutcome,
) -> Result<()> {
    match outcome {
        CancelServerOutcome::Canceled {
            note_superseded: false,
            ..
        } => Ok(()),
        CancelServerOutcome::Canceled {
            note_superseded: true,
            ..
        } => m.state.note_superseded(
            r.entry,
            &r.change,
            &r.version,
            &r.reverts,
            &r.rollback_to,
            None,
        ),
        CancelServerOutcome::TooLate {
            server_entry,
            state,
        } if state == "landing" => m.state.note_superseded(
            r.entry,
            &r.change,
            &r.version,
            &r.reverts,
            &r.rollback_to,
            Some(server_entry),
        ),
        CancelServerOutcome::TooLate { server_entry, .. } => {
            record_cancel_late(m, target, server_entry, LATE_LANDED_NOTE)
        }
        CancelServerOutcome::SharedInLine { server_entry, .. } => {
            record_cancel_late(m, target, server_entry, LATE_SHARED_NOTE)
        }
        CancelServerOutcome::Refused {
            server_entry,
            reason,
        } => record_cancel_late(
            m,
            target,
            server_entry,
            &format!("取消被服务器拒绝：{reason}"),
        ),
        CancelServerOutcome::Pending { server_entry, .. } => m.state.note_superseded(
            r.entry,
            &r.change,
            &r.version,
            &r.reverts,
            &r.rollback_to,
            Some(server_entry),
        ),
    }
}

/// 唯一把 `canceling` 收尾到 `canceled` 的路径：核对本机目标一致后再调 `queue cancel` 放行。
pub(super) fn finish_canceling(m: &Machine) -> Result<()> {
    for r in m.state.requests(&["canceling"])? {
        let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
        if local["ok"] != true {
            if local["error"] == "not_found" {
                m.state.move_request(
                    r.entry,
                    &r.version,
                    "canceling",
                    "canceled",
                    None,
                    "本机队列里已没有这条请求",
                )?;
            }
            continue;
        }
        if !local_target_matches(&local, &r) {
            m.state.move_request(
                r.entry,
                &r.version,
                "canceling",
                "canceled",
                None,
                "本机已换了新版本",
            )?;
            continue;
        }
        let local_state = local["state"].as_str().unwrap_or("");
        if matches!(local_state, "canceled" | "landed" | "rejected" | "noop") {
            m.state.move_request(
                r.entry,
                &r.version,
                "canceling",
                "canceled",
                None,
                "本机请求已结束",
            )?;
            continue;
        }
        let entry = r.entry.to_string();
        let said = m.run.aigit(&["queue", "cancel", &entry, "--json"]);
        let after = said["state"].as_str().unwrap_or("");
        if said["ok"] == true || matches!(after, "canceled" | "landed" | "rejected" | "noop") {
            m.state.move_request(
                r.entry,
                &r.version,
                "canceling",
                "canceled",
                None,
                "服务器取消了",
            )?;
        }
    }
    Ok(())
}
