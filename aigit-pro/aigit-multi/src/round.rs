//! 一轮：按次序协调 问/指纹 -> 拉（主干、本机现状单、对端现状单）-> 主干 -> 本机改动 ->
//! 三步推 -> 别的机器的改动 -> 每日清扫。

pub use crate::round_outcome::{RoundOpts, RoundOutcome};

use crate::config::Config;
use crate::identity::{self, SelfManifestState, SelfSync};
use crate::own::{self, OwnPlan};
use crate::peer_sync::{self, PeerSyncOutcome};
use crate::refs;
use crate::remote::{self, FetchSpec, RemoteRefs};
use crate::round_push::{self, Step5Outcome, fail_remote, record_and_err};
use crate::state::{PeerError, RoundFingerprint, State};
use crate::sweep;
use crate::theirs::{self, TheirsResult};
use crate::trunk::{self, Relation};
use crate::{CenterConn, MainInfo, Repo, Result, now};
use serde_json::Value;
use std::collections::BTreeSet;
use std::time::Instant;

/// 过期检查间隔（秒）：每小时一次。
pub const EXPIRE_CHECK_INTERVAL_SECS: i64 = 3600;
/// 远端孤儿引用清扫间隔（秒）：每天一次。
pub const SWEEP_INTERVAL_SECS: i64 = 86_400;

struct RoundCtx<'a> {
    repo: &'a Repo,
    cfg: &'a Config,
    remote_name: &'a str,
    main_info: &'a MainInfo,
    remote_refs: &'a RemoteRefs,
    fingerprint: RoundFingerprint,
    started_at: i64,
    started: Instant,
}

/// 执行完整的一轮同步；任何可恢复或阻断错误都写入 `state.json` 后向上返回。
pub fn run_one(
    repo: &Repo,
    cfg: &Config,
    center: &mut CenterConn,
    opts: RoundOpts,
) -> Result<RoundOutcome> {
    let remote_name = cfg.require_remote()?;
    let started = Instant::now();
    let started_at = now();
    let mut st = State::read(&repo.state_path())?.unwrap_or_default();

    let main_info = center.main_info(false)?;

    // 1. 问远端（只问共有主干和现状单）。
    let remote_refs = match remote::ask(repo, remote_name, &main_info.branch) {
        Ok(r) => r,
        Err(e) => return fail_remote(repo, remote_name, &mut st, started_at, started, e),
    };

    let fingerprint = RoundFingerprint {
        last_event: main_info.last_event,
        main: main_info.main.clone(),
        merge_rules: main_info.merge_rules.clone(),
        machine_name: cfg.effective_machine_name(&main_info.machine),
        remote: remote_name.to_string(),
        versions: cfg.versions,
        keep_days: cfg.keep_days,
        remote_main: remote_refs.main.clone(),
        remote_machines: remote_refs.machines.clone(),
    };

    let ctx = RoundCtx {
        repo,
        cfg,
        remote_name,
        main_info: &main_info,
        remote_refs: &remote_refs,
        fingerprint,
        started_at,
        started,
    };

    if !opts.force_full && can_skip_idle(&ctx, &st) {
        return finish_idle(&ctx, &mut st);
    }
    run_active_steps(&ctx, center, opts, &mut st)
}

fn can_skip_idle(ctx: &RoundCtx<'_>, st: &State) -> bool {
    if st.fingerprint.as_ref() != Some(&ctx.fingerprint) {
        return false;
    }
    let Some(last_r) = &st.last_round else {
        return false;
    };
    if !last_r.ok || last_r.remote != ctx.remote_name || !last_r.peer_errors.is_empty() {
        return false;
    }
    if st.push_deferred {
        return false;
    }
    if ctx.cfg.versions {
        if ctx.cfg.keep_days > 0
            && st
                .last_expire_check_at
                .is_none_or(|t| ctx.started_at.saturating_sub(t) >= EXPIRE_CHECK_INTERVAL_SECS)
        {
            return false;
        }
        if st
            .last_sweep_at
            .is_none_or(|t| ctx.started_at.saturating_sub(t) >= SWEEP_INTERVAL_SECS)
        {
            return false;
        }
    }
    true
}

fn finish_idle(ctx: &RoundCtx<'_>, st: &mut State) -> Result<RoundOutcome> {
    let ms = ctx.started.elapsed().as_millis() as u64;
    // 空转的轮不动 last_expire_check_at、last_sweep_at 与 fingerprint。
    st.record_ok(ctx.remote_name, ctx.started_at, ms, Vec::new());
    st.write(&ctx.repo.state_path())?;
    Ok(RoundOutcome {
        noop: true,
        remote_machines: ctx.remote_refs.machines.len(),
        ms,
        start_event: ctx.main_info.last_event,
        ..RoundOutcome::default()
    })
}

fn run_active_steps(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    opts: RoundOpts,
    st: &mut State,
) -> Result<RoundOutcome> {
    // 2. 拉共有主干、本机现状单和对端现状单（拉入 seen 校验后才收下）。
    let (shared_main, self_sync, peer_sync) = step2_fetch(ctx, st)?;

    // 3. 主干这一步（改写检查、落后快进、分叉合并或抢输让路）。
    let self_manifest = self_sync.as_ref().and_then(|s| match &s.state {
        SelfManifestState::Own(m) => Some(m),
        _ => None,
    });
    let machine_name = ctx.cfg.effective_machine_name(&ctx.main_info.machine);
    let trunk_step = trunk::prepare_step(
        ctx.repo,
        center,
        ctx.remote_name,
        ctx.main_info,
        &machine_name,
        shared_main.as_deref(),
        st,
        self_manifest,
    )?;
    if let Some((kind, text)) = &trunk_step.alarm {
        st.set_trunk_alarm(ctx.remote_name, kind, text.clone(), ctx.started_at);
    } else {
        st.clear_trunk_alarm(ctx.remote_name);
    }
    let mut cur_main = trunk_step.local_main.clone();
    let mut synced_shared = trunk_step.synced_shared.clone();
    if let Some(ss) = &synced_shared {
        st.set_synced_shared(ctx.remote_name, ss.clone());
    }

    // 4. 本机的改动（versions 开着才做）。
    let (own_plan, open_cache) = step4_own(
        ctx,
        center,
        &cur_main,
        shared_main.as_deref(),
        synced_shared.as_deref(),
        self_sync.as_ref(),
        opts,
        st,
    )?;

    // 5. 三步推（加 -> 换单 -> 删；遵守 pushInterval；合并提交推成后再 advance）。
    let prev_push_attempt = st.last_push_attempt_at;
    let push_res = round_push::execute(
        ctx.repo,
        ctx.cfg,
        ctx.remote_name,
        center,
        ctx.main_info,
        &cur_main,
        trunk_step.push,
        &own_plan,
        st,
        opts.respect_push_interval,
        ctx.started_at,
        ctx.started,
    )?;
    let attempted_push = st.last_push_attempt_at != prev_push_attempt;
    if let Some(m) = &push_res.new_local_main {
        cur_main = m.clone();
    }
    if let Some(ss) = &push_res.new_synced_shared {
        synced_shared = Some(ss.clone());
    }
    if let Some(ss) = &synced_shared {
        st.set_synced_shared(ctx.remote_name, ss.clone());
    }
    let final_rel = push_res.updated_relation.unwrap_or(trunk_step.relation);
    let trunk_needs_retry = trunk_step.needs_retry || push_res.trunk_needs_retry;

    if ctx.cfg.versions && !push_res.deferred {
        st.last_expire_check_at = Some(ctx.started_at);
    }

    // 6. 别的机器的改动（versions 开着才做；按机器隔离，单台出错记警报不挡别的）。
    let theirs_open = (!push_res.advanced_main).then_some(open_cache).flatten();
    let theirs_res = step6_theirs(ctx, center, &cur_main, theirs_open, &peer_sync, st)?;

    // 7. 每日孤儿引用清扫（versions 开着、本轮没延推、到点或 state.json 丢失时执行）。
    let swept_refs = step7_sweep(ctx, center, &own_plan, &push_res, st)?;

    finish_round(
        ctx,
        final_rel,
        trunk_step.advanced_main || push_res.advanced_main,
        trunk_step.yielded,
        trunk_needs_retry,
        &push_res,
        attempted_push,
        peer_sync.peer_errors,
        theirs_res,
        swept_refs,
        st,
    )
}

fn step2_fetch(
    ctx: &RoundCtx<'_>,
    st: &mut State,
) -> Result<(Option<String>, Option<SelfSync>, PeerSyncOutcome)> {
    let shared_ref = refs::local_shared_main_ref(ctx.remote_name, &ctx.main_info.branch);
    if let Some(rm) = &ctx.remote_refs.main {
        let local_shared = ctx.repo.read_ref(&shared_ref)?;
        let need = local_shared.as_deref() != Some(rm.as_str()) || !ctx.repo.has_commit(rm)?;
        if need
            && let Err(e) = remote::fetch(
                ctx.repo,
                ctx.remote_name,
                &[FetchSpec {
                    remote_ref: refs::remote_main_ref(&ctx.main_info.branch),
                    local_ref: shared_ref.clone(),
                }],
            )
        {
            return fail_remote(
                ctx.repo,
                ctx.remote_name,
                st,
                ctx.started_at,
                ctx.started,
                e,
            );
        }
    } else {
        ctx.repo.delete_ref(&shared_ref)?;
    }
    let shared_main = if ctx.remote_refs.main.is_some() {
        ctx.repo.read_ref(&shared_ref)?
    } else {
        None
    };

    if !ctx.cfg.versions {
        return Ok((shared_main, None, PeerSyncOutcome::default()));
    }

    let self_site = ctx.repo.site();
    let self_remote_oid = ctx
        .remote_refs
        .machines
        .get(&ctx.main_info.machine)
        .map(String::as_str);
    let self_sync = match identity::sync_self_manifest(
        ctx.repo,
        ctx.remote_name,
        &ctx.main_info.machine,
        &self_site,
        self_remote_oid,
    ) {
        Ok(s) => s,
        Err(e) => {
            return fail_remote(
                ctx.repo,
                ctx.remote_name,
                st,
                ctx.started_at,
                ctx.started,
                e,
            );
        }
    };

    let peer_sync = match peer_sync::sync_peers(
        ctx.repo,
        ctx.remote_name,
        &ctx.main_info.machine,
        ctx.remote_refs,
    ) {
        Ok(p) => p,
        Err(e) => {
            return fail_remote(
                ctx.repo,
                ctx.remote_name,
                st,
                ctx.started_at,
                ctx.started,
                e,
            );
        }
    };

    Ok((shared_main, Some(self_sync), peer_sync))
}

#[allow(clippy::too_many_arguments)]
fn step4_own(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    local_main: &str,
    shared_main: Option<&str>,
    synced_shared: Option<&str>,
    self_sync: Option<&SelfSync>,
    opts: RoundOpts,
    st: &mut State,
) -> Result<(OwnPlan, Option<Vec<Value>>)> {
    let Some(self_sync) = self_sync else {
        return Ok((OwnPlan::default(), None));
    };
    let (_, _, open) = center.open_changes(&["dir"], false)?;
    let plan = own::plan(
        ctx.repo,
        ctx.cfg,
        ctx.remote_name,
        center,
        ctx.main_info,
        local_main,
        &open,
        shared_main,
        synced_shared,
        self_sync,
        opts.allow_rejoin,
        opts.allow_moved,
        ctx.started_at,
    )?;
    if let Some((code, msg)) = &plan.blocked {
        return record_and_err(
            ctx.repo,
            ctx.remote_name,
            st,
            ctx.started_at,
            ctx.started,
            code,
            msg.clone(),
        );
    }
    Ok((plan, Some(open)))
}

fn step6_theirs(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    local_main: &str,
    open_cache: Option<Vec<Value>>,
    peer_sync: &PeerSyncOutcome,
    st: &mut State,
) -> Result<TheirsResult> {
    if !ctx.cfg.versions {
        return Ok(TheirsResult::default());
    }
    let open = match open_cache {
        Some(v) => v,
        None => center.open_changes(&["dir"], false)?.2,
    };
    let targets = select_theirs_targets(
        &ctx.main_info.machine,
        local_main,
        ctx.remote_refs,
        peer_sync,
        st,
    );
    match theirs::apply(
        ctx.repo,
        ctx.remote_name,
        center,
        &ctx.main_info.machine,
        local_main,
        &open,
        &targets,
        &peer_sync.accepted,
    ) {
        Ok(r) => Ok(r),
        Err(e) => fail_remote(
            ctx.repo,
            ctx.remote_name,
            st,
            ctx.started_at,
            ctx.started,
            e,
        ),
    }
}

fn select_theirs_targets(
    self_machine: &str,
    local_main: &str,
    remote_refs: &RemoteRefs,
    peer_sync: &PeerSyncOutcome,
    st: &State,
) -> Vec<(String, String)> {
    let mut targets = Vec::new();
    for m in remote_refs.machines.keys() {
        if m == self_machine {
            continue;
        }
        // 只用已收下的现状单，绝不直接读未校验的远端单子。
        let Some(acc_oid) = peer_sync.accepted.get(m) else {
            continue;
        };
        let need_apply = match st.applied.get(m) {
            None => true,
            Some(prev) if prev.oid != *acc_oid => true,
            Some(prev) if !prev.complete && prev.main != local_main => true,
            Some(_) => false,
        };
        if need_apply {
            targets.push((m.clone(), acc_oid.clone()));
        }
    }
    targets
}

fn step7_sweep(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    own_plan: &OwnPlan,
    push_res: &Step5Outcome,
    st: &mut State,
) -> Result<usize> {
    if !ctx.cfg.versions || push_res.deferred {
        return Ok(0);
    }
    let sweep_due = st
        .last_sweep_at
        .is_none_or(|t| ctx.started_at.saturating_sub(t) >= SWEEP_INTERVAL_SECS);
    if !sweep_due {
        return Ok(0);
    }
    match sweep::sweep_machine(
        ctx.repo,
        ctx.remote_name,
        center,
        &ctx.main_info.machine,
        &ctx.main_info.machine,
        &own_plan.current_remote_refs,
    ) {
        Ok(sw) => {
            st.last_sweep_at = Some(ctx.started_at);
            Ok(sw.deleted)
        }
        Err(e) => fail_remote(
            ctx.repo,
            ctx.remote_name,
            st,
            ctx.started_at,
            ctx.started,
            e,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_round(
    ctx: &RoundCtx<'_>,
    rel: Relation,
    advanced_main: bool,
    yielded: bool,
    trunk_needs_retry: bool,
    push_res: &Step5Outcome,
    attempted_push: bool,
    mut peer_errors: Vec<PeerError>,
    theirs_res: TheirsResult,
    swept_refs: usize,
    st: &mut State,
) -> Result<RoundOutcome> {
    let present: BTreeSet<&String> = ctx.remote_refs.machines.keys().collect();
    st.applied.retain(|m, _| present.contains(m));
    for (m, update) in theirs_res.applied_updates {
        match update {
            Some(ap) => {
                st.applied.insert(m, ap);
            }
            None => {
                st.applied.remove(&m);
            }
        }
    }
    peer_errors.extend(theirs_res.peer_errors);

    // 只有这一轮完整做完（无延推、无对端报错、主干无待续步）才把开头算的指纹记下。
    if !push_res.deferred && peer_errors.is_empty() && !trunk_needs_retry {
        st.fingerprint = Some(ctx.fingerprint.clone());
    } else {
        st.fingerprint = None;
    }

    let ms = ctx.started.elapsed().as_millis() as u64;
    st.record_ok(ctx.remote_name, ctx.started_at, ms, peer_errors);
    st.write(&ctx.repo.state_path())?;

    Ok(RoundOutcome {
        noop: false,
        pushed_main: push_res.pushed_main,
        advanced_main,
        merged_main: push_res.merged_main,
        yielded,
        pushed_manifest: push_res.pushed_manifest,
        pushed_versions: push_res.pushed_versions,
        deleted_refs: push_res.deleted_refs,
        push_deferred: push_res.deferred,
        trunk_relation: Some(rel),
        remote_machines: ctx.remote_refs.machines.len(),
        received: theirs_res.published.len(),
        closed: theirs_res.closed.len(),
        waiting: theirs_res.waiting,
        swept_refs,
        ms,
        start_event: ctx.main_info.last_event,
        attempted_push,
    })
}
