//! 一轮：按次序协调 问/指纹 -> 拉（主干、本机现状单、对端现状单）-> 主干 -> 本机改动 ->
//! 三步推 -> 别的机器的改动 -> 每日清扫。

pub use crate::round_outcome::{RoundOpts, RoundOutcome};

use crate::config::Config;
use crate::identity::{SelfManifestState, SelfSync};
use crate::own::{self, OwnPlan};
use crate::peer_sync::PeerSyncOutcome;
use crate::refs;
use crate::remote::{self, RemoteRefs};
use crate::round_fetch;
use crate::round_outcome::count_remote_machines;
use crate::round_push::{self, Step5Outcome, fail_remote, record_and_err};
use crate::state::{PeerError, RoundFingerprint, State};
use crate::sweep;
use crate::theirs::{self, TheirsResult};
use crate::trunk::{self, Relation};
use crate::{CenterConn, Error, MainInfo, Repo, Result, now};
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
    run_one_with_refs(repo, cfg, center, opts, None)
}

/// 执行一轮同步，允许调用方（如 `install`）传入刚问到的远端引用快照，避免重复 `ls-remote`。
pub fn run_one_with_refs(
    repo: &Repo,
    cfg: &Config,
    center: &mut CenterConn,
    opts: RoundOpts,
    prefetched_refs: Option<RemoteRefs>,
) -> Result<RoundOutcome> {
    let remote_name = cfg.require_remote()?;
    let started = Instant::now();
    let started_at = now();
    let mut st = State::read(&repo.state_path())?.unwrap_or_default();
    st.round_started_at = Some(started_at);
    // 尽力先把本轮开始时间落盘，让卡在一轮里时 status 看得出来；写盘失败不掩盖主流程。
    let _ = st.write(&repo.state_path());

    let res = run_one_body(
        repo,
        cfg,
        remote_name,
        center,
        opts,
        prefetched_refs,
        started_at,
        started,
        &mut st,
    );
    match res {
        Err(e) if e.code == "aigit" => {
            let ms = started.elapsed().as_millis() as u64;
            st.record_error(remote_name, started_at, ms, "center", e.message.clone());
            let _ = st.write(&repo.state_path());
            Err(Error::new("center", e.message))
        }
        other => {
            if st.round_started_at.is_some() {
                st.round_started_at = None;
                let _ = st.write(&repo.state_path());
            }
            other
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_one_body(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    center: &mut CenterConn,
    opts: RoundOpts,
    prefetched_refs: Option<RemoteRefs>,
    started_at: i64,
    started: Instant,
    st: &mut State,
) -> Result<RoundOutcome> {
    let main_info = center.main_info(false)?;

    // 1. 问远端（只问共有主干和现状单；若调用方刚问过则直接复用）。
    let remote_refs = match prefetched_refs {
        Some(r) => r,
        None => match remote::ask(
            repo,
            remote_name,
            &main_info.branch,
            cfg.remote_timeout_duration(),
        ) {
            Ok(r) => r,
            Err(e) => return fail_remote(repo, remote_name, st, started_at, started, e),
        },
    };

    let fingerprint = RoundFingerprint {
        last_event: main_info.last_event,
        branch: main_info.branch.clone(),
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

    if !opts.force_full && can_skip_idle(&ctx, st) {
        return finish_idle(&ctx, st);
    }
    run_active_steps(&ctx, center, opts, st)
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
    let shared_ref = refs::local_shared_main_ref(ctx.remote_name, &ctx.main_info.branch);
    let shared_main = ctx.repo.read_ref(&shared_ref)?;
    let synced_shared = st.synced_shared_for(ctx.remote_name).map(str::to_string);
    // 空转的轮不动 last_expire_check_at、last_sweep_at 与 fingerprint，同步记下主干快照。
    st.record_ok_with_snapshot(
        ctx.remote_name,
        ctx.started_at,
        ms,
        Vec::new(),
        shared_main,
        synced_shared,
    );
    st.write(&ctx.repo.state_path())?;
    let (active_machines, forgotten_machines) =
        count_remote_machines(ctx.repo, ctx.remote_name, ctx.cfg.versions)?;
    Ok(RoundOutcome {
        noop: true,
        remote_machines: active_machines,
        active_machines,
        forgotten_machines,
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
    // 2. 拉共有主干、本机现状单和对端现状单（合并成一次 fetch，拉入 seen 校验后才收下）。
    let (shared_main, self_sync, peer_sync) = round_fetch::run(
        ctx.repo,
        ctx.cfg,
        ctx.remote_name,
        ctx.main_info,
        ctx.remote_refs,
        opts.reuse_fetched_peers,
        ctx.started_at,
        ctx.started,
        st,
    )?;

    // 3. 主干这一步（改写检查、落后快进、分叉合并或抢输让路）。
    let trunk_step = step3_trunk(ctx, center, shared_main.as_deref(), self_sync.as_ref(), st)?;
    let mut cur_main = trunk_step.local_main.clone();
    let mut synced_shared = trunk_step.synced_shared.clone();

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

fn step3_trunk(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    shared_main: Option<&str>,
    self_sync: Option<&SelfSync>,
    st: &mut State,
) -> Result<trunk::TrunkStep> {
    let self_manifest = self_sync.and_then(|s| match &s.state {
        SelfManifestState::Own(m) => Some(m.as_ref()),
        _ => None,
    });
    let machine_name = ctx.cfg.effective_machine_name(&ctx.main_info.machine);
    let trunk_step = trunk::prepare_step(
        ctx.repo,
        center,
        ctx.remote_name,
        ctx.main_info,
        &machine_name,
        shared_main,
        st,
        self_manifest,
    )?;
    if let Some((kind, text)) = &trunk_step.alarm {
        st.set_trunk_alarm(ctx.remote_name, kind, text.clone(), ctx.started_at);
    } else {
        st.clear_trunk_alarm(ctx.remote_name);
    }
    if let Some(ss) = &trunk_step.synced_shared {
        st.set_synced_shared(ctx.remote_name, ss.clone());
    }
    Ok(trunk_step)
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
        ctx.cfg.remote_timeout_duration(),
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
        ctx.cfg.remote_timeout_duration(),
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
    let shared_ref = refs::local_shared_main_ref(ctx.remote_name, &ctx.main_info.branch);
    let shared_main = ctx.repo.read_ref(&shared_ref)?;
    let synced_shared = st.synced_shared_for(ctx.remote_name).map(str::to_string);
    st.record_ok_with_snapshot(
        ctx.remote_name,
        ctx.started_at,
        ms,
        peer_errors,
        shared_main,
        synced_shared,
    );
    st.write(&ctx.repo.state_path())?;
    let (active_machines, forgotten_machines) =
        count_remote_machines(ctx.repo, ctx.remote_name, ctx.cfg.versions)?;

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
        remote_machines: active_machines,
        active_machines,
        forgotten_machines,
        received: theirs_res.published.len(),
        closed: theirs_res.closed.len(),
        waiting: theirs_res.waiting,
        swept_refs,
        ms,
        start_event: ctx.main_info.last_event,
        attempted_push,
    })
}
