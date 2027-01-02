//! 一轮：按次序协调 问/指纹 -> 拉（主干、本机现状单、对端现状单）-> 主干 -> 本机改动 ->
//! 三步推 -> 别的机器的改动 -> 每日清扫。

pub(crate) use crate::round_outcome::RoundCtx;
pub use crate::round_outcome::{RoundOpts, RoundOutcome};

use crate::config::Config;
use crate::identity::{SelfManifestState, SelfSync};
use crate::manifest::ParsedManifest;
use crate::own::{self, OwnInput, OwnPlan};
use crate::peer_sync::PeerSyncOutcome;
use crate::refs;
use crate::remote::RemoteRefs;
use crate::round_fetch;
use crate::round_outcome::record_remote_error;
use crate::round_push::{self, Step5Outcome};
use crate::round_steps::Steps;
use crate::sources;
use crate::state::{PeerError, RoundFingerprint, State};
use crate::sweep;
use crate::trunk::{self, Relation, TrunkStep};
use crate::{CenterConn, Error, Repo, Result, now};
use aigit_multi_kit::versions::TheirsResult;
use std::collections::BTreeSet;
use std::time::Instant;

/// 过期检查间隔（秒）：每小时一次。
pub const EXPIRE_CHECK_INTERVAL_SECS: i64 = 3600;
/// 远端孤儿引用清扫间隔（秒）：每天一次。
pub const SWEEP_INTERVAL_SECS: i64 = 86_400;

struct RoundRun<'a> {
    remote_name: &'a str,
    opts: RoundOpts,
    prefetched_refs: Option<RemoteRefs>,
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
    if let Some(mode) = opts.notification {
        st.notification = mode;
        st.subscriptions = repo
            .deliveries
            .iter()
            .map(|(name, d)| (name.clone(), d.status.clone()))
            .collect();
    }
    // 尽力先把本轮开始时间落盘，让卡在一轮里时 status 看得出来；写盘失败不掩盖主流程。
    let _ = st.write(&repo.state_path());

    let run = RoundRun {
        remote_name,
        opts,
        prefetched_refs,
        started_at,
        started,
    };
    let res = run_one_body(repo, cfg, center, run, &mut st);
    match res {
        Err(e)
            if matches!(
                e.code.as_ref(),
                "protocol" | "plugin_not_found" | "fact_plugin"
            ) =>
        {
            st.record_error(
                remote_name,
                started_at,
                started.elapsed().as_millis() as u64,
                "fact_plugin",
                e.message.clone(),
            );
            st.write(&repo.state_path())?;
            Err(e)
        }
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

fn run_one_body(
    repo: &Repo,
    cfg: &Config,
    center: &mut CenterConn,
    run: RoundRun<'_>,
    st: &mut State,
) -> Result<RoundOutcome> {
    let main_info = center.main_info(false)?;
    let programs = crate::Programs::default();
    let fact_failures = crate::facts::refresh(
        repo,
        &programs,
        cfg,
        &main_info.machine,
        run.started_at,
        &mut st.fact_refresh_at,
    );

    let found = sources::discover(repo, cfg, &main_info, run.prefetched_refs, st)?;
    let remote_refs = found.refs;

    let machine_name = cfg.effective_machine_name(&main_info.machine);
    let self_site = repo.site();
    let (facts, draft_pins) = crate::facts::outgoing(repo, cfg)?;
    let fingerprint = RoundFingerprint {
        manifest_format: crate::MANIFEST_FORMAT,
        last_event: main_info.last_event,
        branch: main_info.branch.clone(),
        main: main_info.main.clone(),
        merge_rules: main_info.merge_rules.clone(),
        machine_name: machine_name.clone(),
        site: self_site.clone(),
        remote: run.remote_name.to_string(),
        versions: cfg.versions,
        keep_days: cfg.keep_days,
        remote_main: remote_refs.main.clone(),
        remote_machines: remote_refs.machines.clone(),
        also: cfg.also.clone(),
        drafts: cfg.drafts.clone(),
        check: cfg.check.clone(),
        facts,
        draft_pins,
        providers: cfg.facts.clone(),
        receiver_config: crate::facts::receiver_config(repo, cfg),
    };

    let ctx = RoundCtx {
        repo,
        programs,
        cfg,
        remote_name: run.remote_name,
        main_info: &main_info,
        machine_name,
        self_site,
        remote_refs: &remote_refs,
        routes: found.routes,
        fingerprint,
        started_at: run.started_at,
        started: run.started,
    };
    crate::before_advance::retain_registered(&ctx, st);

    if let Some(e) = found.primary_error {
        if cfg.versions {
            exchange_offline(&ctx, center, found.sheets, st)?;
        }
        return record_remote_error(repo, run.remote_name, st, run.started_at, run.started, e);
    }
    let outcome = if !run.opts.force_full
        && can_skip_idle(&ctx, st)
        && let Some(counts) = st.machine_counts
    {
        finish_idle(&ctx, st, counts)
    } else {
        run_active_steps(&ctx, center, run.opts, found.fetched, found.sheets, st)
    }?;
    if !fact_failures.is_empty() {
        return crate::err("fact_plugin", fact_failures.join("\n"));
    }
    Ok(outcome)
}

/// 主远端离线时照常发布本机现状单、接收直连版本。保留主远端的回执和主干位置。
fn exchange_offline(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    sheets: sources::Sheets,
    st: &mut State,
) -> Result<()> {
    let machine = &ctx.main_info.machine;
    let copy_ref = refs::local_remote_machine_ref(ctx.remote_name, machine);
    let copy = crate::manifest::read_ref(ctx.repo, &copy_ref)?;
    let previous = copy.as_ref().map(|(_, m)| m);
    let sync = SelfSync {
        state: crate::identity::classify_self_manifest(previous, machine, &ctx.self_site),
        remote_oid: copy.as_ref().map(|(oid, _)| oid.clone()),
        prev_seq: previous.and_then(ParsedManifest::seq),
        rolled_back: false,
    };
    let local_main = &ctx.main_info.main;
    let shared = st.synced_shared_for(ctx.remote_name);
    let plan = own::plan(
        ctx,
        center,
        &OwnInput {
            local_main,
            shared_main: shared,
            synced_shared: shared,
            self_sync: &sync,
            opts: RoundOpts::default(),
        },
    )?;
    plan.advertise(ctx.repo)?;
    if !ctx.routes.is_empty() {
        let mut peers = round_fetch::offline_peers(ctx, sheets)?;
        let received = step6_theirs(ctx, local_main, &mut peers, st)?;
        record_applied(st, received.applied_updates);
        crate::facts::receive(ctx, local_main, &mut peers)?;
    }
    st.fingerprint = None;
    Ok(())
}

fn can_skip_idle(ctx: &RoundCtx<'_>, st: &State) -> bool {
    if st.fingerprint.as_ref() != Some(&ctx.fingerprint) {
        return false;
    }
    if !st.last_round_complete(ctx.remote_name) {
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

fn finish_idle(
    ctx: &RoundCtx<'_>,
    st: &mut State,
    (active_machines, forgotten_machines): (usize, usize),
) -> Result<RoundOutcome> {
    let ms = ctx.started.elapsed().as_millis() as u64;
    st.record_ok(ctx.remote_name, ctx.started_at, ms, Vec::new());
    st.write(&ctx.repo.state_path())?;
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
    fetched: bool,
    sheets: sources::Sheets,
    st: &mut State,
) -> Result<RoundOutcome> {
    // 2. 拉共有主干、本机现状单和对端现状单（批量拿缺件，写入 seen 校验后才收下）。
    let mut steps = Steps::start(&ctx.repo.common_dir, ctx.started);
    let mut step2 = round_fetch::run(ctx, fetched, sheets, st)?;
    steps.done("拉取");

    // 任务卡、消息这些事实先交出去，不等主干和推送。出错留到最后报，不挡住主干。
    let early_main = &ctx.main_info.main;
    let early_facts = crate::facts::receive(ctx, early_main, &mut step2.peer_sync);
    steps.done("交接事实");

    // 3. 主干这一步（改写检查、落后快进、分叉合并或抢输让路）。
    let trunk_step = step3_trunk(
        ctx,
        center,
        step2.shared_main.as_deref(),
        step2.self_sync.as_ref(),
        st,
    )?;
    apply_trunk_state(ctx, st, &trunk_step);
    steps.done("主干");
    let mut cur_main = trunk_step.local_main.clone();
    let mut synced_shared = trunk_step.synced_shared.clone();

    // 4. 本机的改动（versions 开着才做）。
    let mut own_plan = step4_own(
        ctx,
        center,
        &trunk_step,
        step2.shared_main.as_deref(),
        step2.self_sync.as_ref(),
        opts,
        st,
    )?;
    steps.done("本机改动");

    // 5. 三步推（加 -> 换单 -> 删；遵守 pushInterval；合并提交推成后再 advance）。
    let prev_push_attempt = st.last_push_attempt_at;
    let push_res = round_push::execute(
        ctx,
        center,
        &cur_main,
        trunk_step.push,
        &mut own_plan,
        st,
        opts.respect_push_interval,
    )?;
    let attempted_push = st.last_push_attempt_at != prev_push_attempt;
    steps.done("推送");
    if let Some(m) = &push_res.new_local_main {
        cur_main = m.clone();
    }
    if let Some(ss) = &push_res.new_synced_shared {
        synced_shared = Some(ss.clone());
    }
    if let Some(ss) = &synced_shared {
        st.set_synced_shared(ctx.remote_name, ss.clone());
    }
    let cur_shared_main = push_res
        .new_shared_main
        .clone()
        .or_else(|| step2.shared_main.clone());
    let final_rel = push_res.updated_relation.unwrap_or(trunk_step.relation);
    let trunk_needs_retry = trunk_step.needs_retry
        || push_res.trunk_needs_retry
        || st.check.as_ref().is_some_and(crate::check::Check::waiting);
    if ctx.cfg.versions && !push_res.deferred {
        st.last_expire_check_at = Some(ctx.started_at);
    }

    // 6. 别的机器的改动（versions 开着才做；按机器隔离，单台出错记警报不挡别的）。
    let theirs_res = step6_theirs(ctx, &cur_main, &mut step2.peer_sync, st)?;
    steps.done("别人的改动");

    // 主干走了或收到了新版本，靠它们作判断的提供方要按现在的再看一次。
    let unchanged =
        cur_main == *early_main && theirs_res.published.is_empty() && theirs_res.closed.is_empty();
    let facts = if unchanged {
        early_facts
    } else {
        crate::facts::receive(ctx, &cur_main, &mut step2.peer_sync)
    };
    step2.peer_sync.peer_errors.extend(facts?);
    steps.done("再交接事实");

    // 7. 每日孤儿引用清扫（versions 开着、本轮没延推、到点或 state.json 丢失时执行）。
    let swept_refs = step7_sweep(ctx, center, &own_plan, &push_res, st)?;

    let counts = step2.count_machines(ctx.remote_refs, push_res.pushed_manifest.is_some());
    finish_round(
        ctx,
        FinishSummary {
            rel: final_rel,
            shared_main: cur_shared_main,
            advanced_main: trunk_step.advanced_main || push_res.advanced_main,
            yielded: trunk_step.yielded,
            trunk_needs_retry,
            push_res,
            attempted_push,
            peer_errors: step2.peer_sync.peer_errors,
            theirs_res,
            swept_refs,
        },
        counts,
        st,
    )
}

fn step3_trunk(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    shared_main: Option<&str>,
    self_sync: Option<&SelfSync>,
    st: &mut State,
) -> Result<TrunkStep> {
    let self_manifest = self_sync.and_then(|s| match &s.state {
        SelfManifestState::Own(m) => Some(m.as_ref()),
        _ => None,
    });
    trunk::prepare_step(ctx, center, shared_main, st, self_manifest)
}

/// 记录主干步骤观察到的冲突和已合上的共有主干。
fn apply_trunk_state(ctx: &RoundCtx<'_>, st: &mut State, trunk_step: &TrunkStep) {
    match &trunk_step.alarm {
        Some(("main_conflict", text)) => st.set_trunk_alarm(
            ctx.remote_name,
            "main_conflict",
            text.clone(),
            ctx.started_at,
        ),
        _ => st.clear_trunk_alarm(ctx.remote_name),
    }
    if let Some(ss) = &trunk_step.synced_shared {
        st.set_synced_shared(ctx.remote_name, ss.clone());
    }
}

fn step4_own<'a>(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    trunk_step: &TrunkStep,
    shared_main: Option<&str>,
    self_sync: Option<&'a SelfSync>,
    opts: RoundOpts,
    st: &mut State,
) -> Result<OwnPlan<'a>> {
    let Some(self_sync) = self_sync else {
        return Ok(OwnPlan::default());
    };
    let plan = own::plan(
        ctx,
        center,
        &OwnInput {
            local_main: &trunk_step.local_main,
            shared_main,
            synced_shared: trunk_step.synced_shared.as_deref(),
            self_sync,
            opts,
        },
    )?;
    if let Some((code, msg)) = &plan.blocked {
        return ctx.record_and_err(st, code, msg.clone());
    }
    Ok(plan)
}

fn step6_theirs(
    ctx: &RoundCtx<'_>,
    local_main: &str,
    peer_sync: &mut PeerSyncOutcome,
    st: &mut State,
) -> Result<TheirsResult> {
    if !ctx.cfg.versions || ctx.cfg.drafts.is_none() {
        st.applied.clear();
        return Ok(TheirsResult::default());
    }
    let targets = select_theirs_targets(
        &ctx.main_info.machine,
        local_main,
        ctx.remote_refs,
        peer_sync,
        st,
    );
    match crate::versions::receive(ctx, local_main, &targets, peer_sync) {
        Ok(r) => Ok(r),
        Err(e) => ctx.fail_sync(st, e),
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
    own_plan: &OwnPlan<'_>,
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
        ctx.timeout(),
    ) {
        Ok(sw) => {
            st.last_sweep_at = Some(ctx.started_at);
            Ok(sw.deleted)
        }
        Err(e) => ctx.fail_sync(st, e),
    }
}

fn record_applied(st: &mut State, updates: Vec<(String, Option<crate::state::AppliedPeer>)>) {
    for (machine, progress) in updates {
        if let Some(progress) = progress {
            st.applied.insert(machine, progress);
        } else {
            st.applied.remove(&machine);
        }
    }
}

struct FinishSummary {
    rel: Relation,
    shared_main: Option<String>,
    advanced_main: bool,
    yielded: bool,
    trunk_needs_retry: bool,
    push_res: Step5Outcome,
    attempted_push: bool,
    peer_errors: Vec<PeerError>,
    theirs_res: TheirsResult,
    swept_refs: usize,
}

fn finish_round(
    ctx: &RoundCtx<'_>,
    mut s: FinishSummary,
    counts: (usize, usize),
    st: &mut State,
) -> Result<RoundOutcome> {
    let present: BTreeSet<&String> = ctx.remote_refs.machines.keys().collect();
    st.applied.retain(|m, _| present.contains(m));
    record_applied(st, s.theirs_res.applied_updates);
    s.peer_errors.extend(s.theirs_res.peer_errors);

    // 下一轮只见本机换单的回声就能空转。其余输入保留轮首值，避免吞掉并发发布，
    // 也让共有主干变化后再按新位置判断一次哪些已落地版本还要保留。
    if !s.push_res.deferred && s.peer_errors.is_empty() && !s.trunk_needs_retry {
        let mut fingerprint = ctx.fingerprint.clone();
        if let Some(oid) = &s.push_res.pushed_manifest {
            fingerprint
                .remote_machines
                .insert(ctx.main_info.machine.clone(), oid.clone());
        }
        st.fingerprint = Some(fingerprint);
    } else {
        st.fingerprint = None;
    }

    let ms = ctx.started.elapsed().as_millis() as u64;
    let synced_shared = st.synced_shared_for(ctx.remote_name).map(str::to_string);
    st.record_ok_with_snapshot(
        ctx.remote_name,
        ctx.started_at,
        ms,
        s.peer_errors.clone(),
        s.shared_main,
        synced_shared,
    );
    let (active_machines, forgotten_machines) = counts;
    st.machine_counts = Some((active_machines, forgotten_machines));
    st.write(&ctx.repo.state_path())?;

    Ok(RoundOutcome {
        noop: false,
        pushed_main: s.push_res.pushed_main,
        advanced_main: s.advanced_main,
        merged_main: s.push_res.merged_main,
        yielded: s.yielded,
        pushed_manifest: s.push_res.pushed_manifest.is_some(),
        pushed_versions: s.push_res.pushed_versions,
        deleted_refs: s.push_res.deleted_refs,
        push_deferred: s.push_res.deferred,
        needs_retry: s.trunk_needs_retry,
        check: st.check.clone(),
        trunk_relation: Some(s.rel),
        remote_machines: active_machines,
        active_machines,
        forgotten_machines,
        received: s.theirs_res.published.len(),
        closed: s.theirs_res.closed.len(),
        waiting: s.theirs_res.waiting,
        swept_refs: s.swept_refs,
        peer_errors: s.peer_errors,
        ms,
        start_event: ctx.main_info.last_event,
        attempted_push: s.attempted_push,
    })
}
