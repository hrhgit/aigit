//! 每轮同步的排队请求对账：
//! 1. 读本机活跃队列（`op:"queue", all:false`）；
//! 2. 按机器前缀读服务器活跃队列（`op:"queue", all:false, request_prefix`）；
//! 3. 阶段 A：取消服务器上孤立（本机已不在队）或记在 `want_cancel` 里的请求；
//! 4. 阶段 B：核对缺席服务器的本机等待请求——服务器已有终态的记待收尾，没见过的发过去；
//! 5. 阶段 C：跟上服务器主干（`follow_main`），按统一结果映射收尾本机条目，清理临时交接表。

use super::id::{LocalAsk, ReqKind, kind_from_request_id, list_server_active, lookup_server_entry};
use super::outcome::{
    CancelResult, EnqueueReply, LATE_LANDED_NOTE, ServerEntryOutcome, SettleAction,
    cancel_ask_on_server, cancel_on_server, classify_enqueue_reply, record_cancel_late,
    settle_action,
};
use super::{cancel_local_entry, deny_and_retry_local, show_on_server};
use crate::Result;
use crate::link::Link;
use crate::local::Denial;
use crate::machine::{Machine, Report};
use crate::up::push_change_for_request;
use aigit_plugin_kit::git::MAIN_REF;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const SERVER_AHEAD_DENY: &str =
    "要落地的这一版没有送到服务器，且服务器上已有更新的版本（无法倒序补发），请再请求落地一次";
const MISSING_VERSION_DENY: &str = "要落地的这一版没能送到服务器，请再请求落地一次";
const MISSING_UPTO_DENY: &str = "本机退回请求缺少 upto，为免误退不转发";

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

struct ReconcileCtx<'a> {
    machine_id: &'a str,
    waiting_by_rid: HashMap<String, usize>,
    server_active: HashMap<String, Value>,
    handled_entries: HashSet<i64>,
    to_settle: Vec<(usize, Value)>,
    need_follow_main: bool,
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
    settle_finished(m, local_queue, &ctx, report)?;
    m.state.prune_denials(&local_queue.in_line_rids)?;
    Ok(())
}

/// 阶段 A：取消服务器上孤立（本机已不在队）或本机记了 `want_cancel` 的请求。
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
        let res = cancel_on_server(link, srv_rid, srv_e)?;
        apply_async_cancel(
            m,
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
                m.state.clear_want_cancel(wc_rid)?;
            }
            continue;
        };
        let ask = &local_queue.waiting[idx];
        let new_rid = ask.request_id(ctx.machine_id);
        let (res, reply_entry) = cancel_ask_on_server(link, ctx.machine_id, ask)?;
        let srv_e = match (&res, reply_entry) {
            (CancelResult::TooLate { state, .. }, fallback) if state == "landed" => {
                // `cancel` 不带 `live`，补查一次 `entry` 让阶段 C 精确判断主干是否仍有效。
                lookup_server_entry(link, ctx.machine_id, ask)?
                    .map(|(_, e)| e)
                    .or(fallback)
                    .unwrap_or(Value::Null)
            }
            (_, Some(e)) => e,
            (_, None) => Value::Null,
        };
        apply_async_cancel(
            m,
            local_queue,
            Some(idx),
            wc_rid,
            Some(&new_rid),
            &srv_e,
            res,
            ctx,
            report,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_async_cancel(
    m: &Machine,
    local_queue: &LocalQueue,
    local_idx: Option<usize>,
    matched_rid: &str,
    canonical_rid: Option<&str>,
    srv_e: &Value,
    res: CancelResult,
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
        .unwrap_or_else(|| match kind {
            ReqKind::Revert => srv_e["reverts"].as_str().unwrap_or(""),
            ReqKind::Rollback => srv_e["to"].as_str().unwrap_or(""),
            ReqKind::Land => srv_e["version"].as_str().unwrap_or(""),
        });
    let clear_wanted = || -> Result<()> {
        if let Some(c) = canonical_rid {
            m.state.clear_want_cancel(c)?;
        }
        Ok(())
    };
    match res {
        CancelResult::Canceled => {
            clear_wanted()?;
            if let Some(idx) = local_idx {
                let ask = &local_queue.waiting[idx];
                cancel_local_entry(m, ask.entry, alarm_rid)?;
                ctx.handled_entries.insert(ask.entry);
                report.results += 1;
            }
        }
        CancelResult::TooLate {
            server_entry,
            state,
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
            clear_wanted()?;
            if state == "landed" {
                ctx.need_follow_main = true;
                if let Some(idx) = local_idx {
                    ctx.handled_entries.insert(local_queue.waiting[idx].entry);
                    ctx.to_settle.push((idx, srv_e.clone()));
                }
            } else if let Some(idx) = local_idx {
                ctx.handled_entries.insert(local_queue.waiting[idx].entry);
            }
        }
        CancelResult::Refused {
            server_entry,
            reason,
            ..
        } => {
            let note = format!("取消被服务器拒绝：{reason}");
            record_cancel_late(m, alarm_rid, kind, change, target, server_entry, &note)?;
            clear_wanted()?;
            if let Some(idx) = local_idx {
                ctx.handled_entries.insert(local_queue.waiting[idx].entry);
            }
        }
        CancelResult::Pending { .. } => {
            if let Some(idx) = local_idx {
                ctx.handled_entries.insert(local_queue.waiting[idx].entry);
            }
        }
    }
    Ok(())
}

/// 阶段 B：对尚未在服务器活跃队列里的本机等待项，先按请求号查服务器内核；
/// 已存在（通常已到终态）的留待阶段 C 收尾，不存在的发往服务器。
fn send_missing_requests(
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
            // 已有拒绝或取消确认记录：不再重送（第 22 条）；若本机仍在 waiting，顺手补一次收尾。
            match denial {
                Denial::Rejected(_) => {
                    let said = m.local_raw(&json!({"op": "retry", "entry": ask.entry}));
                    if said["ok"] == true && said["retried"] == true {
                        report.results += 1;
                    }
                }
                Denial::Canceled => {
                    let rid = ask.request_id(ctx.machine_id);
                    if cancel_local_entry(m, ask.entry, &rid)? {
                        report.results += 1;
                    }
                }
            }
            continue;
        }
        let new_rid = ask.request_id(ctx.machine_id);
        let old_rid = ask.legacy_request_id(ctx.machine_id);
        if ctx.server_active.contains_key(&new_rid) || ctx.server_active.contains_key(&old_rid) {
            continue;
        }
        if let Some((_, srv_e)) = lookup_server_entry(link, ctx.machine_id, ask)? {
            if matches!(srv_e["state"].as_str(), Some("landed" | "noop")) {
                ctx.need_follow_main = true;
            }
            ctx.to_settle.push((idx, srv_e));
            continue;
        }
        send_one(m, link, local_queue, idx, &new_rid, ctx, report)?;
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
        ReqKind::Land => match build_land_request(m, link, local_queue, ask, rid, ctx, report)? {
            Some(req) => req,
            None => return Ok(()),
        },
        ReqKind::Revert => match build_revert_request(link, ask, rid, ctx)? {
            Some(req) => req,
            None => return Ok(()),
        },
        ReqKind::Rollback => match build_rollback_request(m, ask, rid, report)? {
            Some(req) => req,
            None => return Ok(()),
        },
    };

    // 发送前复核本机条目仍是同一个 waiting 请求且未被并发取消（防原位换版/取消竞态）。
    if !still_waiting_and_unwanted(m, ask, ctx.machine_id, rid)? {
        if m.state.has_want_cancel(rid)? {
            m.state.clear_want_cancel(rid)?;
            cancel_local_entry(m, ask.entry, rid)?;
            report.results += 1;
        }
        return Ok(());
    }

    let said = link.call(req)?;
    match classify_enqueue_reply(&said, ask.kind)? {
        EnqueueReply::Queued(v) => {
            report.enqueued += 1;
            if matches!(
                v["state"].as_str(),
                Some("landed" | "noop" | "canceled" | "rejected")
            ) {
                if matches!(v["state"].as_str(), Some("landed" | "noop")) {
                    ctx.need_follow_main = true;
                }
                ctx.to_settle.push((idx, v));
            }
        }
        EnqueueReply::Transient => {}
        EnqueueReply::AlreadyReverted => {
            ctx.need_follow_main = true;
        }
        EnqueueReply::Withdrawn => {
            m.state.clear_want_cancel(rid)?;
            cancel_local_entry(m, ask.entry, rid)?;
            report.results += 1;
        }
        EnqueueReply::ContentDenied(reason) => {
            deny_and_retry_local(m, ask, rid, &reason)?;
            report.results += 1;
        }
    }
    Ok(())
}

fn build_land_request(
    m: &Machine,
    link: &mut dyn Link,
    local_queue: &LocalQueue,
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
            deny_and_retry_local(m, ask, rid, SERVER_AHEAD_DENY)?;
            report.results += 1;
            return Ok(None);
        }
        push_change_for_request(
            m,
            link,
            &ask.change,
            srv_shown.as_ref(),
            &local_queue.waiting,
        )?;
        srv_shown = show_on_server(link, &ask.change)?;
        if landed_live_on_server(srv_shown.as_ref(), &ask.version) {
            ctx.need_follow_main = true;
            return Ok(None);
        }
    }
    if !version_on_server(srv_shown.as_ref(), &ask.version) {
        deny_and_retry_local(m, ask, rid, MISSING_VERSION_DENY)?;
        report.results += 1;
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

fn build_rollback_request(
    m: &Machine,
    ask: &LocalAsk,
    rid: &str,
    report: &mut Report,
) -> Result<Option<Value>> {
    if ask.upto.is_empty() {
        deny_and_retry_local(m, ask, rid, MISSING_UPTO_DENY)?;
        report.results += 1;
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

/// 阶段 C：在 `follow_main` 之后，按统一结果映射收尾仍留在队列里的本机条目。
fn settle_finished(
    m: &Machine,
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
        match settle_action(ask.kind, &outcome, caught_up) {
            SettleAction::Wait => {}
            SettleAction::CancelLocal => {
                cancel_local_entry(m, ask.entry, &rid)?;
                report.results += 1;
            }
            SettleAction::DenyAndRetry(reason) => {
                deny_and_retry_local(m, ask, &rid, &reason)?;
                report.results += 1;
            }
        }
    }
    Ok(())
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
