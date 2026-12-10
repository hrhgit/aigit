//! 阶段 B：对尚未在服务器活跃队列里的本机等待项，核对既有 `denials` 或服务器终态，
//! 缺失的构造落地/撤回/退回主干请求发往服务器；作废均经 [`super::retire_request`] 先在服务器了结。

use super::id::{LocalAsk, ReqKind, lookup_server_entry};
use super::outcome::{EnqueueReply, ServerEntryOutcome, classify_enqueue_reply};
use super::reconcile::{LocalQueue, ReconcileCtx, apply_cancel_outcome};
use super::{
    RetireMode, RetireOutcome, RetireTarget, finish_local_from_denial, retire_request,
    show_on_server,
};
use crate::Result;
use crate::link::Link;
use crate::machine::{Machine, Report};
use crate::up::push_change_for_request;
use serde_json::{Value, json};

const SERVER_AHEAD_DENY: &str =
    "要落地的这一版没有送到服务器，且服务器上已有更新的版本（无法倒序补发），请再请求落地一次";
const MISSING_VERSION_DENY: &str = "要落地的这一版没能送到服务器，请再请求落地一次";
const MISSING_UPTO_DENY: &str = "本机退回请求缺少 upto，为免误退不转发";

/// 经 [`retire_request`] 先在服务器了结后再写内容拒绝并 `retry`；
/// 若服务器回答该请求已落地，则不作废，改走已落地跟主干路径。
#[allow(clippy::too_many_arguments)]
fn retire_rejected(
    m: &Machine,
    link: &mut dyn Link,
    idx: usize,
    ask: &LocalAsk,
    rid: &str,
    reason: String,
    ctx: &mut ReconcileCtx<'_>,
    report: &mut Report,
) -> Result<()> {
    match retire_request(
        m,
        link,
        ctx.machine_id,
        rid,
        RetireTarget::ApplyLocal(ask),
        RetireMode::Reject {
            reason,
            allow_settled_landed: false,
        },
    )? {
        RetireOutcome::Retired => {
            report.results += 1;
        }
        RetireOutcome::TooLate { state, entry, .. } => {
            if state == "landed" {
                ctx.need_follow_main = true;
                let settled = crate::compat::ensure_live_for_landed(link, &entry, Some(rid))?;
                ctx.to_settle.push((idx, settled));
            }
        }
        RetireOutcome::Refused { .. } | RetireOutcome::Pending { .. } => {}
    }
    Ok(())
}

/// 阶段 B：对尚未在服务器活跃队列里的本机等待项，先按请求号查服务器内核；
/// 已存在（通常已到终态）的留待阶段 C 收尾，不存在的发往服务器。
pub(super) fn send_missing_requests(
    m: &Machine,
    link: &mut dyn Link,
    local_queue: &LocalQueue,
    ctx: &mut ReconcileCtx<'_>,
    report: &mut Report,
) -> Result<()> {
    for (idx, ask) in local_queue.waiting.iter().enumerate() {
        if ctx.handled_entries.contains(&ask.entry) {
            continue;
        }
        if let Some(denial) = m.state.denial_for(ctx.machine_id, ask)? {
            // `denials` 里的每一行都已经过服务器了结，阶段 B 只照它补做本机收尾，不再重送（第 22 条）。
            if finish_local_from_denial(m, ask, &denial) {
                report.results += 1;
            }
            continue;
        }
        let new_rid = ask.request_id(ctx.machine_id);
        let old_rid = ask.legacy_request_id(ctx.machine_id);
        if ctx.server_active.contains_key(&new_rid) || ctx.server_active.contains_key(&old_rid) {
            continue;
        }
        if let Some((matched_rid, srv_e)) = lookup_server_entry(link, ctx.machine_id, ask)? {
            queue_outcome_for_settle(link, idx, &matched_rid, srv_e, ctx, None)?;
            continue;
        }
        send_one(m, link, local_queue, idx, &new_rid, ctx, report)?;
    }
    Ok(())
}

/// 与 `outcome::ServerEntryOutcome::from_entry` 用同一判断处理 `entry`/`enqueue`/`revert` 回答。
fn queue_outcome_for_settle(
    link: &mut dyn Link,
    idx: usize,
    rid: &str,
    srv_e: Value,
    ctx: &mut ReconcileCtx<'_>,
    enqueued_count: Option<&mut usize>,
) -> Result<()> {
    match ServerEntryOutcome::from_entry(&srv_e) {
        ServerEntryOutcome::InLine { .. } => {
            if let Some(count) = enqueued_count {
                *count += 1;
            }
        }
        ServerEntryOutcome::Transient { .. } => {}
        outcome => {
            if matches!(
                outcome,
                ServerEntryOutcome::Landed { .. } | ServerEntryOutcome::Noop { .. }
            ) {
                ctx.need_follow_main = true;
            }
            let settled = crate::compat::ensure_live_for_landed(link, &srv_e, Some(rid))?;
            ctx.to_settle.push((idx, settled));
        }
    }
    Ok(())
}

fn send_one(
    m: &Machine,
    link: &mut dyn Link,
    local_queue: &LocalQueue,
    idx: usize,
    rid: &str,
    ctx: &mut ReconcileCtx<'_>,
    report: &mut Report,
) -> Result<()> {
    let ask = &local_queue.waiting[idx];
    let req = match ask.kind {
        ReqKind::Land => {
            match build_land_request(m, link, local_queue, idx, ask, rid, ctx, report)? {
                Some(req) => req,
                None => return Ok(()),
            }
        }
        ReqKind::Revert => match build_revert_request(link, ask, rid, ctx)? {
            Some(req) => req,
            None => return Ok(()),
        },
        ReqKind::Rollback => match build_rollback_request(m, link, idx, ask, rid, ctx, report)? {
            Some(req) => req,
            None => return Ok(()),
        },
    };

    // 发送前复核本机条目仍是同一个 waiting 请求且未被并发取消（防原位换版/取消竞态）。
    if !still_waiting_and_unwanted(m, ask, ctx.machine_id, rid)? {
        if m.state.has_want_cancel(rid)? {
            let res = retire_request(
                m,
                link,
                ctx.machine_id,
                rid,
                RetireTarget::ApplyLocal(ask),
                RetireMode::Cancel,
            )?;
            apply_cancel_outcome(
                m,
                link,
                local_queue,
                Some(idx),
                rid,
                Some(rid),
                &Value::Null,
                res,
                ctx,
                report,
            )?;
        }
        return Ok(());
    }

    let said = link.call(req)?;
    match classify_enqueue_reply(&said, ask.kind)? {
        EnqueueReply::Queued(v) => {
            queue_outcome_for_settle(link, idx, rid, v, ctx, Some(&mut report.enqueued))?;
        }
        EnqueueReply::Transient => {}
        EnqueueReply::AlreadyReverted => {
            ctx.need_follow_main = true;
        }
        EnqueueReply::Withdrawn => {
            let res = retire_request(
                m,
                link,
                ctx.machine_id,
                rid,
                RetireTarget::ApplyLocal(ask),
                RetireMode::Cancel,
            )?;
            apply_cancel_outcome(
                m,
                link,
                local_queue,
                Some(idx),
                rid,
                Some(rid),
                &Value::Null,
                res,
                ctx,
                report,
            )?;
        }
        EnqueueReply::ContentDenied(reason) => {
            retire_rejected(m, link, idx, ask, rid, reason, ctx, report)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_land_request(
    m: &Machine,
    link: &mut dyn Link,
    local_queue: &LocalQueue,
    idx: usize,
    ask: &LocalAsk,
    rid: &str,
    ctx: &mut ReconcileCtx<'_>,
    report: &mut Report,
) -> Result<Option<Value>> {
    let mut srv_shown = show_on_server(link, &ask.change)?;
    if landed_live_on_server(srv_shown.as_ref(), &ask.version) {
        ctx.need_follow_main = true;
        return Ok(None);
    }
    if !version_on_server(srv_shown.as_ref(), &ask.version) {
        if server_ahead_of(m, &ask.change, srv_shown.as_ref(), &ask.version) {
            retire_rejected(
                m,
                link,
                idx,
                ask,
                rid,
                SERVER_AHEAD_DENY.into(),
                ctx,
                report,
            )?;
            return Ok(None);
        }
        if push_change_for_request(
            m,
            link,
            &ask.change,
            srv_shown.as_ref(),
            &local_queue.waiting,
            report,
        )? {
            return Ok(None);
        }
        srv_shown = show_on_server(link, &ask.change)?;
        if landed_live_on_server(srv_shown.as_ref(), &ask.version) {
            ctx.need_follow_main = true;
            return Ok(None);
        }
    }
    if !version_on_server(srv_shown.as_ref(), &ask.version) {
        retire_rejected(
            m,
            link,
            idx,
            ask,
            rid,
            MISSING_VERSION_DENY.into(),
            ctx,
            report,
        )?;
        return Ok(None);
    }
    Ok(Some(json!({
        "op": "enqueue",
        "change": ask.change,
        "version": ask.version,
        "message": ask.message,
        "files": ask.files,
        "request_id": rid,
    })))
}

fn build_revert_request(
    link: &mut dyn Link,
    ask: &LocalAsk,
    rid: &str,
    ctx: &mut ReconcileCtx<'_>,
) -> Result<Option<Value>> {
    if !ask.change.is_empty()
        && let Some(shown) = show_on_server(link, &ask.change)?
        && shown["landed"].as_array().is_some_and(|all| {
            all.iter()
                .any(|l| l["main"] == ask.reverts && !l["reverted"].is_null())
        })
    {
        ctx.need_follow_main = true;
        return Ok(None);
    }
    let mut req = json!({
        "op": "revert",
        "landing": ask.reverts,
        "message": ask.message,
        "request_id": rid,
    });
    if let Some(who) = &ask.who {
        req["who"] = who.clone();
    }
    Ok(Some(req))
}

#[allow(clippy::too_many_arguments)]
fn build_rollback_request(
    m: &Machine,
    link: &mut dyn Link,
    idx: usize,
    ask: &LocalAsk,
    rid: &str,
    ctx: &mut ReconcileCtx<'_>,
    report: &mut Report,
) -> Result<Option<Value>> {
    if ask.upto.is_empty() {
        retire_rejected(
            m,
            link,
            idx,
            ask,
            rid,
            MISSING_UPTO_DENY.into(),
            ctx,
            report,
        )?;
        return Ok(None);
    }
    let mut req = json!({
        "op": "revert",
        "to": ask.to,
        "upto": ask.upto,
        "message": ask.message,
        "request_id": rid,
    });
    if let Some(who) = &ask.who {
        req["who"] = who.clone();
    }
    Ok(Some(req))
}

fn still_waiting_and_unwanted(
    m: &Machine,
    ask: &LocalAsk,
    machine_id: &str,
    rid: &str,
) -> Result<bool> {
    if m.state.has_want_cancel(rid)? {
        return Ok(false);
    }
    let live = m.local_raw(&json!({"op": "entry", "entry": ask.entry}));
    if live["ok"] != true || live["state"].as_str() != Some("waiting") {
        return Ok(false);
    }
    let Ok(live_ask) = LocalAsk::from_json(&live) else {
        return Ok(false);
    };
    Ok(live_ask.request_id(machine_id) == rid)
}

fn landed_live_on_server(shown: Option<&Value>, version: &str) -> bool {
    shown.is_some_and(|s| {
        s["landed"].as_array().is_some_and(|all| {
            all.iter()
                .any(|l| l["version"] == version && l["reverted"].is_null())
        })
    })
}

fn version_on_server(shown: Option<&Value>, version: &str) -> bool {
    shown.is_some_and(|s| {
        s["all_versions"]
            .as_array()
            .is_some_and(|all| all.iter().any(|v| v["commit"] == version))
    })
}

fn server_ahead_of(m: &Machine, change: &str, server_shown: Option<&Value>, version: &str) -> bool {
    let Some(srv_latest) = server_shown.and_then(|s| s["version"]["commit"].as_str()) else {
        return false;
    };
    let local = m.local_raw(&json!({"op": "show", "id": change}));
    if local["ok"] != true {
        return false;
    }
    let commits: Vec<&str> = local["all_versions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["commit"].as_str())
        .collect();
    let srv_idx = commits.iter().position(|c| *c == srv_latest);
    let req_idx = commits.iter().position(|c| *c == version);
    matches!((srv_idx, req_idx), (Some(s), Some(q)) if s > q)
}
