//! 一轮：按次序协调 问 -> 拉 -> 主干 -> 本机改动 -> 推 -> 别的机器的改动。

use crate::config::Config;
use crate::manifest::{self, ParsedManifest};
use crate::own::{self, OwnPlan};
use crate::remote::{self, FetchSpec, RemoteRefs};
use crate::round_push::{self, Step5Outcome, fail_remote};
use crate::state::State;
use crate::theirs::{self, TheirsResult};
use crate::trunk::{self, Relation};
use crate::{CenterConn, Error, MainInfo, Repo, Result, now};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

/// 一轮的运行选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct RoundOpts {
    /// 是否遵守 `aigit-multi.pushInterval`（常驻循环开，手动 `--once` 和 `install` 关）。
    pub respect_push_interval: bool,
    /// 强制跳过 Step 1 无变化快路径。
    pub force_full: bool,
}

/// 一轮结束后的摘要。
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
    pub published_theirs: Vec<(String, String)>,
    pub closed_theirs: Vec<String>,
    pub waiting: usize,
    pub ms: u64,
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
            "received": self.published_theirs.len(),
            "closed": self.closed_theirs.len(),
            "waiting": self.waiting,
            "ms": self.ms,
        })
    }
}

struct RoundCtx<'a> {
    repo: &'a Repo,
    cfg: &'a Config,
    remote_name: &'a str,
    main_info: &'a MainInfo,
    remote_refs: &'a RemoteRefs,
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
    st.remote = Some(remote_name.to_string());
    st.versions = Some(cfg.versions);

    let main_info = center.main_info(false)?;

    // 1. 问远端（只问共有主干和现状单）。
    let remote_refs = match remote::ask(repo, remote_name, &main_info.branch) {
        Ok(r) => r,
        Err(e) => return fail_remote(repo, &mut st, started_at, started, e),
    };
    let tracked =
        read_local_tracking_refs(repo, remote_name, &main_info.branch, &main_info.machine)?;
    let ctx = RoundCtx {
        repo,
        cfg,
        remote_name,
        main_info: &main_info,
        remote_refs: &remote_refs,
        started_at,
        started,
    };

    if !opts.force_full && can_skip_idle(&ctx, &st, &tracked)? {
        return finish_idle(&ctx, &mut st);
    }
    run_active_steps(&ctx, center, opts, &tracked, &mut st)
}

fn finish_idle(ctx: &RoundCtx<'_>, st: &mut State) -> Result<RoundOutcome> {
    let ms = ctx.started.elapsed().as_millis() as u64;
    st.record_ok(ctx.started_at, ms);
    let _ = st.write(&ctx.repo.state_path());
    Ok(RoundOutcome {
        noop: true,
        remote_machines: ctx.remote_refs.machines.len(),
        ms,
        ..RoundOutcome::default()
    })
}

fn run_active_steps(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    opts: RoundOpts,
    tracked: &LocalTrackingRefs,
    st: &mut State,
) -> Result<RoundOutcome> {
    // 2. 拉共有主干和变了的现状单。
    let shared_main = step2_fetch(ctx, tracked, st)?;

    // 3. 主干这一步（这一轮只做 None / Ahead 往后推）。
    let rel = trunk::relation(ctx.repo, &ctx.main_info.main, shared_main.as_deref())?;
    let trunk_push = trunk::plan_push(&ctx.main_info.main, &ctx.main_info.branch, rel);

    // 4. 本机的改动（versions 开着才做）。
    let (own_plan, open_cache) = step4_own(ctx, center, shared_main.as_deref(), st)?;

    // 5. 推（主干 + 本机版本与现状单合成一次推送；遵守 pushInterval）。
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

    // 6. 别的机器的改动（versions 开着才做）。
    let theirs_res = step6_theirs(ctx, center, open_cache, st)?;

    Ok(finish_round(
        ctx, center, rel, &own_plan, &push_res, theirs_res, st,
    ))
}

fn step2_fetch(
    ctx: &RoundCtx<'_>,
    tracked: &LocalTrackingRefs,
    st: &mut State,
) -> Result<Option<String>> {
    let prev_others = snapshot_changed_other_manifests(
        ctx.repo,
        &ctx.main_info.machine,
        ctx.remote_refs,
        &tracked.remote_machines,
    );
    let specs = build_step2_fetches(
        ctx.cfg,
        ctx.remote_name,
        &ctx.main_info.branch,
        ctx.remote_refs,
        tracked.shared_main.as_deref(),
        &tracked.remote_machines,
    );
    if let Err(e) = remote::fetch(ctx.repo, ctx.remote_name, &specs) {
        return fail_remote(ctx.repo, st, ctx.started_at, ctx.started, e);
    }
    if ctx.cfg.versions {
        reject_stale_manifests(ctx.repo, ctx.remote_name, &prev_others);
    }
    if ctx.remote_refs.main.is_some() {
        let shared_ref = remote::local_shared_main_ref(ctx.remote_name, &ctx.main_info.branch);
        ctx.repo.read_ref(&shared_ref)
    } else {
        Ok(None)
    }
}

fn step4_own(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    shared_main: Option<&str>,
    st: &mut State,
) -> Result<(OwnPlan, Option<Vec<Value>>)> {
    if !ctx.cfg.versions {
        return Ok((OwnPlan::default(), None));
    }
    let (_, _, open) = center.open_changes(&["dir"], false)?;
    let unshared = trunk::unshared_landings(
        ctx.repo,
        &ctx.main_info.main,
        shared_main,
        Some(&ctx.main_info.machine),
    )?;
    let plan = own::plan(
        ctx.repo,
        ctx.cfg,
        ctx.remote_name,
        center,
        ctx.main_info,
        &open,
        ctx.remote_refs,
        shared_main,
        &unshared,
    )?;
    if let Some(blocked) = &plan.blocked {
        let ms = ctx.started.elapsed().as_millis() as u64;
        let code = blocked.code();
        let msg = blocked.message(ctx.remote_name);
        st.record_error(ctx.started_at, ms, code, msg.clone());
        let _ = st.write(&ctx.repo.state_path());
        return Err(Error::new(code, msg));
    }
    if let Some(oid) = &plan.sync_local_ref_to {
        ctx.repo
            .update_ref(&remote::machine_ref(&ctx.main_info.machine), oid)?;
    }
    Ok((plan, Some(open)))
}

fn step6_theirs(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    open_cache: Option<Vec<Value>>,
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
        ctx.repo,
        ctx.remote_name,
        &ctx.main_info.machine,
        &ctx.main_info.main,
        ctx.remote_refs,
        st,
    );
    match theirs::apply(
        ctx.repo,
        ctx.remote_name,
        center,
        &ctx.main_info.main,
        &open,
        &targets,
    ) {
        Ok(r) => Ok(r),
        Err(e) => fail_remote(ctx.repo, st, ctx.started_at, ctx.started, e),
    }
}

fn finish_round(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    rel: Relation,
    own_plan: &OwnPlan,
    push_res: &Step5Outcome,
    theirs_res: TheirsResult,
    st: &mut State,
) -> RoundOutcome {
    let present: BTreeSet<&String> = ctx.remote_refs.machines.keys().collect();
    st.applied_manifests.retain(|m, _| present.contains(m));
    for (m, oid) in &theirs_res.applied_manifests {
        st.applied_manifests.insert(m.clone(), oid.clone());
    }

    let post_event = if !theirs_res.published.is_empty() || !theirs_res.closed.is_empty() {
        center
            .main_info(true)
            .map(|m| m.last_event)
            .unwrap_or(ctx.main_info.last_event)
    } else {
        ctx.main_info.last_event
    };

    if push_res.pushed_main
        && own_plan
            .pending_manifest
            .as_ref()
            .is_some_and(|p| p.has_unshared_landing)
    {
        st.last_event = None;
    } else {
        st.last_event = Some(post_event);
    }
    st.last_main = Some(ctx.main_info.main.clone());
    st.last_merge_rules = Some(ctx.main_info.merge_rules.clone());
    st.last_machine_name = ctx.cfg.machine_name.clone();

    let ms = ctx.started.elapsed().as_millis() as u64;
    st.record_ok(ctx.started_at, ms);
    let _ = st.write(&ctx.repo.state_path());

    RoundOutcome {
        noop: false,
        pushed_main: push_res.pushed_main,
        pushed_manifest: push_res.pushed_manifest,
        pushed_versions: push_res.pushed_versions,
        deleted_refs: push_res.deleted_refs,
        push_deferred: push_res.deferred,
        trunk_relation: Some(rel),
        remote_machines: ctx.remote_refs.machines.len(),
        published_theirs: theirs_res.published,
        closed_theirs: theirs_res.closed,
        waiting: theirs_res.waiting,
        ms,
    }
}

struct LocalTrackingRefs {
    shared_main: Option<String>,
    remote_machines: BTreeMap<String, String>,
    self_oid: Option<String>,
}

fn read_local_tracking_refs(
    repo: &Repo,
    remote_name: &str,
    branch: &str,
    self_machine: &str,
) -> Result<LocalTrackingRefs> {
    let shared_ref = remote::local_shared_main_ref(remote_name, branch);
    let prefix = remote::local_remote_machines_prefix(remote_name);
    let own_ref = remote::machine_ref(self_machine);
    let out = repo.run(&[
        "for-each-ref",
        "--format=%(refname)\t%(objectname)",
        &shared_ref,
        &prefix,
        &own_ref,
    ])?;
    if out.code != 0 {
        return crate::err(
            "git",
            format!("读取本地追踪引用失败：{}", out.stderr.trim()),
        );
    }
    let mut shared = None;
    let mut machines = BTreeMap::new();
    let mut own = None;
    for line in out.text().lines() {
        let Some((name, oid)) = line.split_once('\t') else {
            continue;
        };
        if name == shared_ref {
            shared = Some(oid.to_string());
        } else if name == own_ref {
            own = Some(oid.to_string());
        } else if let Some(m) = name.strip_prefix(&prefix)
            && !m.is_empty()
            && !m.contains('/')
        {
            machines.insert(m.to_string(), oid.to_string());
        }
    }
    Ok(LocalTrackingRefs {
        shared_main: shared,
        remote_machines: machines,
        self_oid: own,
    })
}

fn can_skip_idle(ctx: &RoundCtx<'_>, st: &State, tracked: &LocalTrackingRefs) -> Result<bool> {
    let Some(last_r) = &st.last_round else {
        return Ok(false);
    };
    if !last_r.ok || st.push_deferred {
        return Ok(false);
    }
    if st.remote.as_deref() != ctx.cfg.remote.as_deref() || st.versions != Some(ctx.cfg.versions) {
        return Ok(false);
    }
    if st.last_event != Some(ctx.main_info.last_event)
        || st.last_main.as_deref() != Some(ctx.main_info.main.as_str())
        || st.last_merge_rules.as_deref() != Some(ctx.main_info.merge_rules.as_str())
        || st.last_machine_name != ctx.cfg.machine_name
    {
        return Ok(false);
    }
    if ctx.cfg.keep_days > 0 && ctx.started_at.saturating_sub(last_r.at) >= 3600 {
        return Ok(false);
    }
    if ctx.remote_refs.main.as_deref() != tracked.shared_main.as_deref()
        || ctx.remote_refs.main.is_none()
    {
        return Ok(false);
    }
    if let Some(sm) = tracked.shared_main.as_deref()
        && sm != ctx.main_info.main
        && ctx.repo.is_ancestor(sm, &ctx.main_info.main)?
    {
        return Ok(false);
    }
    if ctx.cfg.versions {
        if ctx.remote_refs.machines != tracked.remote_machines {
            return Ok(false);
        }
        let remote_self = ctx
            .remote_refs
            .machines
            .get(&ctx.main_info.machine)
            .map(String::as_str);
        if remote_self.is_none() || remote_self != tracked.self_oid.as_deref() {
            return Ok(false);
        }
        for (m, oid) in &ctx.remote_refs.machines {
            if m != &ctx.main_info.machine && st.applied_manifests.get(m) != Some(oid) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn snapshot_changed_other_manifests(
    repo: &Repo,
    self_machine: &str,
    remote_refs: &RemoteRefs,
    local_remote_machines: &BTreeMap<String, String>,
) -> Vec<(String, String, ParsedManifest)> {
    let mut prev = Vec::new();
    for (m, r_oid) in &remote_refs.machines {
        if m == self_machine {
            continue;
        }
        if let Some(prev_oid) = local_remote_machines.get(m)
            && prev_oid != r_oid
            && let Ok(parsed) = manifest::read_commit(repo, prev_oid)
        {
            prev.push((m.clone(), prev_oid.clone(), parsed));
        }
    }
    prev
}

fn build_step2_fetches(
    cfg: &Config,
    remote_name: &str,
    branch: &str,
    remote_refs: &RemoteRefs,
    local_shared_main: Option<&str>,
    local_remote_machines: &BTreeMap<String, String>,
) -> Vec<FetchSpec> {
    let mut specs = Vec::new();
    if let Some(rm) = &remote_refs.main
        && local_shared_main != Some(rm.as_str())
    {
        specs.push(FetchSpec {
            remote_ref: remote::remote_main_ref(branch),
            local_ref: remote::local_shared_main_ref(remote_name, branch),
        });
    }
    if cfg.versions {
        for (m, r_oid) in &remote_refs.machines {
            if local_remote_machines.get(m).map(String::as_str) != Some(r_oid.as_str()) {
                specs.push(FetchSpec {
                    remote_ref: remote::machine_ref(m),
                    local_ref: remote::local_remote_machine_ref(remote_name, m),
                });
            }
        }
    }
    specs
}

fn reject_stale_manifests(
    repo: &Repo,
    remote_name: &str,
    prev_others: &[(String, String, ParsedManifest)],
) {
    for (m, prev_oid, prev_parsed) in prev_others {
        let refname = remote::local_remote_machine_ref(remote_name, m);
        if let Ok(Some((_, incoming))) = manifest::read_ref(repo, &refname)
            && !manifest::is_newer(&incoming, Some(prev_parsed))
        {
            let _ = repo.update_ref(&refname, prev_oid);
        }
    }
}

fn select_theirs_targets(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    local_main: &str,
    remote_refs: &RemoteRefs,
    st: &State,
) -> Vec<(String, String)> {
    let main_changed = st.last_main.as_deref() != Some(local_main);
    let has_waiting_refs = main_changed
        && repo
            .list_refs(&remote::local_remote_versions_prefix(remote_name))
            .is_ok_and(|m| !m.is_empty());

    let mut targets = Vec::new();
    for (m, r_oid) in &remote_refs.machines {
        if m == self_machine {
            continue;
        }
        let local_copy = remote::local_remote_machine_ref(remote_name, m);
        let cur_oid = repo
            .read_ref(&local_copy)
            .ok()
            .flatten()
            .unwrap_or_else(|| r_oid.clone());
        if st.applied_manifests.get(m) != Some(&cur_oid) || has_waiting_refs {
            targets.push((m.clone(), cur_oid));
        }
    }
    targets
}
