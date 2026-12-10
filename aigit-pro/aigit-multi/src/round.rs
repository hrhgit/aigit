//! 一轮：按次序协调 问/指纹 -> 拉（主干、本机现状单、对端现状单）-> 主干 -> 本机改动 ->
//! 三步推 -> 别的机器的改动 -> 每日清扫。

use crate::config::Config;
use crate::identity::{self, SelfSync};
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
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Instant;

/// 过期检查间隔（秒）：每小时一次。
pub const EXPIRE_CHECK_INTERVAL_SECS: i64 = 3600;
/// 远端孤儿引用清扫间隔（秒）：每天一次。
pub const SWEEP_INTERVAL_SECS: i64 = 86_400;

/// 一轮的运行选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct RoundOpts {
    /// 是否遵守 `aigit-multi.pushInterval`（常驻循环开，手动 `--once` 和 `install` 关）。
    pub respect_push_interval: bool,
    /// 强制跳过开头指纹空转快路径。
    pub force_full: bool,
    /// 允许远端本机现状单是已注销时写出更大 `seq` 接回来（`install` 传 `true`）。
    pub allow_rejoin: bool,
    /// 允许远端本机现状单 `site` 不同时按新 `site` 覆盖（`install --moved` 传 `true`）。
    pub allow_moved: bool,
}

/// 一轮结束后的摘要（`aigit multi run --once --json` 的唯一输出形状）。
#[derive(Debug, Clone, Default)]
pub struct RoundOutcome {
    pub noop: bool,
    pub pushed_main: bool,
    pub pushed_manifest: bool,
    pub pushed_versions: usize,
    pub deleted_refs: usize,
    pub push_deferred: bool,
    pub trunk_relation: Option<Relation>,
    pub remote_machines: usize,
    pub received: usize,
    pub closed: usize,
    pub waiting: usize,
    pub swept_refs: usize,
    pub ms: u64,
    /// 本轮开头读到的本机事件序号（供常驻循环推进游标，不吞并发事件）。
    pub start_event: i64,
    /// 本轮是否真正尝试了推送（供常驻循环同步试推时间）。
    pub attempted_push: bool,
}

impl RoundOutcome {
    pub fn to_json(&self) -> Value {
        json!({
            "ok": true,
            "noop": self.noop,
            "pushed_main": self.pushed_main,
            "pushed_manifest": self.pushed_manifest,
            "pushed_versions": self.pushed_versions,
            "deleted_refs": self.deleted_refs,
            "push_deferred": self.push_deferred,
            "trunk_relation": self.trunk_relation.map(Relation::as_str),
            "remote_machines": self.remote_machines,
            "received": self.received,
            "closed": self.closed,
            "waiting": self.waiting,
            "swept_refs": self.swept_refs,
            "ms": self.ms,
        })
    }

    pub fn render_text(&self) -> String {
        if self.noop {
            format!("aigit-multi：没有变化（{} ms）", self.ms)
        } else {
            format!(
                "aigit-multi：完成一轮（{} ms；推主干={}、推现状单={}、推版本={}、删引用={}、收={}、关={}、等主干={}、清扫={}）",
                self.ms,
                if self.pushed_main { "是" } else { "否" },
                if self.pushed_manifest { "是" } else { "否" },
                self.pushed_versions,
                self.deleted_refs,
                self.received,
                self.closed,
                self.waiting,
                self.swept_refs,
            )
        }
    }
}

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

    // 3. 主干这一步（这一轮只做 None / Ahead 往后推）。
    let rel = trunk::relation(ctx.repo, &ctx.main_info.main, shared_main.as_deref())?;
    let trunk_push = trunk::plan_push(&ctx.main_info.main, &ctx.main_info.branch, rel);

    // 4. 本机的改动（versions 开着才做）。
    let (own_plan, open_cache) = step4_own(
        ctx,
        center,
        shared_main.as_deref(),
        self_sync.as_ref(),
        opts,
        st,
    )?;

    // 5. 三步推（加 -> 换单 -> 删；遵守 pushInterval）。
    let prev_push_attempt = st.last_push_attempt_at;
    let push_res = round_push::execute(
        ctx.repo,
        ctx.cfg,
        ctx.remote_name,
        ctx.main_info,
        trunk_push,
        &own_plan,
        st,
        opts.respect_push_interval,
        ctx.started_at,
        ctx.started,
    )?;
    let attempted_push = st.last_push_attempt_at != prev_push_attempt;
    let final_rel = push_res.updated_relation.unwrap_or(rel);

    if ctx.cfg.versions && !push_res.deferred {
        st.last_expire_check_at = Some(ctx.started_at);
    }

    // 6. 别的机器的改动（versions 开着才做；按机器隔离，单台出错记警报不挡别的）。
    let theirs_res = step6_theirs(ctx, center, open_cache, &peer_sync, st)?;

    // 7. 每日孤儿引用清扫（versions 开着、本轮没延推、到点或 state.json 丢失时执行）。
    let swept_refs = step7_sweep(ctx, center, &own_plan, &push_res, st)?;

    finish_round(
        ctx,
        final_rel,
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

fn step4_own(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    shared_main: Option<&str>,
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
        &open,
        shared_main,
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
        &ctx.main_info.main,
        ctx.remote_refs,
        peer_sync,
        st,
    );
    match theirs::apply(
        ctx.repo,
        ctx.remote_name,
        center,
        &ctx.main_info.machine,
        &ctx.main_info.main,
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

    // 只有这一轮完整做完（无延推、无对端报错）才把开头算的指纹记下。
    if !push_res.deferred && peer_errors.is_empty() {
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
