//! 每轮同步的排队请求对账总控与阶段 A / 阶段 C（阶段 B 补发在 `send.rs`）：
//! 1. 读本机活跃队列（`op:"queue", all:false`）；
//! 2. 按机器前缀读服务器活跃队列（`op:"queue", all:false, request_prefix`）；
//! 3. 阶段 A：取消服务器上孤立（本机已不在队）或记在 `want_cancel` 里的请求；
//! 4. 阶段 B（`send.rs`）：核对缺席服务器的本机等待请求——服务器已有终态的记待收尾，没见过的发过去；
//! 5. 阶段 C：跟上服务器主干（`follow_main`），按统一结果映射收尾本机条目，清理临时交接表。

use super::id::{LocalAsk, kind_from_request_id, list_server_active};
use super::outcome::{
    LATE_LANDED_NOTE, ServerEntryOutcome, SettleAction, record_cancel_late, resolve_settle_action,
};
use super::send::send_missing_requests;
use super::{RetireMode, RetireOutcome, RetireTarget, retire_request};
use crate::Result;
use crate::link::Link;
use crate::machine::{Machine, Report};
use aigit_plugin_kit::git::MAIN_REF;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// 本机活跃队列快照（一次 `op:"queue", all:false` 读出，供版本同步与请求对账共用）。
pub struct LocalQueue {
    pub waiting: Vec<LocalAsk>,
    /// 本机仍在排队（`IN_LINE`）的全部条目的新旧请求号集合，用于防止误删活跃项或过早清 `denials`。
    pub in_line_rids: HashSet<String>,
}

/// 读一次本机活跃队列，拆出等本插件的 `waiting` 项和全体活跃条目的请求号集合。
pub fn read_local_queue(m: &Machine, machine_id: &str) -> Result<LocalQueue> {
    let got = m.local(json!({"op": "queue", "all": false}))?;
    let mut waiting = vec![];
    let mut in_line_rids = HashSet::new();
    for e in got["entries"].as_array().into_iter().flatten() {
        let Ok(ask) = LocalAsk::from_json(e) else {
            continue;
        };
        if !machine_id.is_empty() {
            in_line_rids.insert(ask.request_id(machine_id));
            in_line_rids.insert(ask.legacy_request_id(machine_id));
        }
        if e["state"] == "waiting" && e["detail"]["by"] == crate::NAME {
            waiting.push(ask);
        }
    }
    Ok(LocalQueue {
        waiting,
        in_line_rids,
    })
}

pub(super) struct ReconcileCtx<'a> {
    pub(super) machine_id: &'a str,
    pub(super) waiting_by_rid: HashMap<String, usize>,
    pub(super) server_active: HashMap<String, Value>,
    pub(super) handled_entries: HashSet<i64>,
    pub(super) to_settle: Vec<(usize, Value)>,
    pub(super) need_follow_main: bool,
}

/// 一轮完整的排队请求对账（含 `down::follow_main` 穿插在发请求与收尾之间）。
pub fn reconcile_requests(
    m: &mut Machine,
    link: &mut dyn Link,
    machine_id: &str,
    local_queue: &LocalQueue,
    report: &mut Report,
) -> Result<()> {
    if machine_id.is_empty() {
        report.main_moved |= crate::down::follow_main(m, link)?;
        return Ok(());
    }
    let active_list = list_server_active(link, machine_id)?;
    let mut waiting_by_rid = HashMap::new();
    for (idx, ask) in local_queue.waiting.iter().enumerate() {
        waiting_by_rid.insert(ask.request_id(machine_id), idx);
        waiting_by_rid.insert(ask.legacy_request_id(machine_id), idx);
    }
    let server_active: HashMap<String, Value> = active_list.iter().cloned().collect();
    let mut ctx = ReconcileCtx {
        machine_id,
        waiting_by_rid,
        server_active,
        handled_entries: HashSet::new(),
        to_settle: vec![],
        need_follow_main: false,
    };

    cancel_orphans_and_wanted(m, link, local_queue, &active_list, &mut ctx, report)?;
    send_missing_requests(m, link, local_queue, &mut ctx, report)?;

    if ctx.need_follow_main {
        m.server_main = None;
    }
    report.main_moved |= crate::down::follow_main(m, link)?;
    settle_finished(m, link, local_queue, &ctx, report)?;
    m.state.prune_denials(&local_queue.in_line_rids)?;
    Ok(())
}

/// 阶段 A：取消服务器上孤立（本机已不在队）或本机记了 `want_cancel` 的请求。
/// 所有作废均经 [`retire_request`] 先向服务器发 `cancel {if_request}` 了结。
fn cancel_orphans_and_wanted(
    m: &Machine,
    link: &mut dyn Link,
    local_queue: &LocalQueue,
    active_list: &[(String, Value)],
    ctx: &mut ReconcileCtx<'_>,
    report: &mut Report,
) -> Result<()> {
    let wanted: HashSet<String> = m.state.want_cancels()?.into_iter().collect();
    let mut processed_wanted = HashSet::new();

    for (srv_rid, srv_e) in active_list {
        let local_idx = ctx.waiting_by_rid.get(srv_rid).copied();
        let canonical_rid = local_idx.map(|i| local_queue.waiting[i].request_id(ctx.machine_id));
        let is_wanted = canonical_rid.as_deref().is_some_and(|r| wanted.contains(r));
        let is_orphan = !local_queue.in_line_rids.contains(srv_rid);
        if !is_wanted && !is_orphan {
            continue;
        }
        if let Some(ref c) = canonical_rid {
            processed_wanted.insert(c.clone());
        }
        let target = match local_idx {
            Some(i) => RetireTarget::ApplyLocal(&local_queue.waiting[i]),
            None => RetireTarget::Orphan,
        };
        let rid = canonical_rid.as_deref().unwrap_or(srv_rid);
        let res = retire_request(m, link, ctx.machine_id, rid, target, RetireMode::Cancel)?;
        apply_cancel_outcome(
            m,
            link,
            local_queue,
            local_idx,
            srv_rid,
            canonical_rid.as_deref(),
            srv_e,
            res,
            ctx,
            report,
        )?;
    }

    for wc_rid in &wanted {
        if processed_wanted.contains(wc_rid) {
            continue;
        }
        let Some(&idx) = ctx.waiting_by_rid.get(wc_rid) else {
            if !local_queue.in_line_rids.contains(wc_rid) {
                let res = retire_request(
                    m,
                    link,
                    ctx.machine_id,
                    wc_rid,
                    RetireTarget::Orphan,
                    RetireMode::Cancel,
                )?;
                apply_cancel_outcome(
                    m,
                    link,
                    local_queue,
                    None,
                    wc_rid,
                    None,
                    &Value::Null,
                    res,
                    ctx,
                    report,
                )?;
            }
            continue;
        };
        let ask = &local_queue.waiting[idx];
        let new_rid = ask.request_id(ctx.machine_id);
        let res = retire_request(
            m,
            link,
            ctx.machine_id,
            &new_rid,
            RetireTarget::ApplyLocal(ask),
            RetireMode::Cancel,
        )?;
        apply_cancel_outcome(
            m,
            link,
            local_queue,
            Some(idx),
            wc_rid,
            Some(&new_rid),
            &Value::Null,
            res,
            ctx,
            report,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_cancel_outcome(
    m: &Machine,
    link: &mut dyn Link,
    local_queue: &LocalQueue,
    local_idx: Option<usize>,
    matched_rid: &str,
    canonical_rid: Option<&str>,
    srv_e: &Value,
    res: RetireOutcome,
    ctx: &mut ReconcileCtx<'_>,
    report: &mut Report,
) -> Result<()> {
    let alarm_rid = canonical_rid.unwrap_or(matched_rid);
    let kind = local_idx
        .map(|i| local_queue.waiting[i].kind)
        .unwrap_or_else(|| kind_from_request_id(alarm_rid));
    let change = local_idx
        .map(|i| local_queue.waiting[i].change.as_str())
        .or_else(|| srv_e["change"].as_str())
        .unwrap_or("");
    let target = local_idx
        .map(|i| local_queue.waiting[i].target())
        .unwrap_or_else(|| kind.target_in(srv_e));
    match res {
        RetireOutcome::Retired => {
            if let Some(idx) = local_idx {
                ctx.handled_entries.insert(local_queue.waiting[idx].entry);
                report.results += 1;
            }
        }
        RetireOutcome::TooLate {
            server_entry,
            state,
            entry,
        } => {
            record_cancel_late(
                m,
                alarm_rid,
                kind,
                change,
                target,
                server_entry,
                LATE_LANDED_NOTE,
            )?;
            if state == "landed" {
                ctx.need_follow_main = true;
                if let Some(idx) = local_idx {
                    let settled =
                        crate::compat::ensure_live_for_landed(link, &entry, Some(matched_rid))?;
                    ctx.handled_entries.insert(local_queue.waiting[idx].entry);
                    ctx.to_settle.push((idx, settled));
                }
            } else if let Some(idx) = local_idx {
                ctx.handled_entries.insert(local_queue.waiting[idx].entry);
            }
        }
        RetireOutcome::Refused {
            server_entry,
            reason,
            ..
        } => {
            let note = format!("取消被服务器拒绝：{reason}");
            record_cancel_late(m, alarm_rid, kind, change, target, server_entry, &note)?;
            if let Some(idx) = local_idx {
                ctx.handled_entries.insert(local_queue.waiting[idx].entry);
            }
        }
        RetireOutcome::Pending { .. } => {
            if let Some(idx) = local_idx {
                ctx.handled_entries.insert(local_queue.waiting[idx].entry);
            }
        }
    }
    Ok(())
}

/// 阶段 C：在 `follow_main` 之后，按统一结果映射经 [`retire_request`] 收尾仍留在队列里的本机条目。
fn settle_finished(
    m: &Machine,
    link: &mut dyn Link,
    local_queue: &LocalQueue,
    ctx: &ReconcileCtx<'_>,
    report: &mut Report,
) -> Result<()> {
    if ctx.to_settle.is_empty() {
        return Ok(());
    }
    let caught_up = match (m.run.rev(MAIN_REF)?, m.run.rev(crate::up::UPSTREAM_MAIN)?) {
        (Some(loc), Some(srv)) => loc == srv || m.run.is_ancestor(&srv, &loc)?,
        _ => false,
    };
    for (idx, srv_e) in &ctx.to_settle {
        let ask = &local_queue.waiting[*idx];
        let rid = ask.request_id(ctx.machine_id);
        let local = m.local_raw(&json!({"op": "entry", "entry": ask.entry}));
        if local["ok"] != true {
            continue;
        }
        let Ok(live_ask) = LocalAsk::from_json(&local) else {
            continue;
        };
        if live_ask.request_id(ctx.machine_id) != rid {
            continue;
        }
        if matches!(
            local["state"].as_str(),
            Some("landed" | "canceled" | "rejected" | "noop")
        ) {
            report.results += 1;
            continue;
        }
        let outcome = ServerEntryOutcome::from_entry(srv_e);
        match resolve_settle_action(&m.run, ask.kind, srv_e, &outcome, caught_up)? {
            SettleAction::Wait => {}
            SettleAction::CancelLocal => {
                let res = retire_request(
                    m,
                    link,
                    ctx.machine_id,
                    &rid,
                    RetireTarget::ApplyLocal(ask),
                    RetireMode::Cancel,
                )?;
                if matches!(res, RetireOutcome::Retired) {
                    report.results += 1;
                }
            }
            SettleAction::DenyAndRetry(reason) => {
                let res = retire_request(
                    m,
                    link,
                    ctx.machine_id,
                    &rid,
                    RetireTarget::ApplyLocal(ask),
                    RetireMode::Reject {
                        reason,
                        allow_settled_landed: caught_up,
                    },
                )?;
                if matches!(res, RetireOutcome::Retired) {
                    report.results += 1;
                }
            }
        }
    }
    Ok(())
}
