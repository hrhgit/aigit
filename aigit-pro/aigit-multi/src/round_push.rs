//! 一轮里的推送（全包唯一写本机现状单的函数）：严格按“先加 -> 再换单 -> 最后删”三步执行。
//!
//! 1. 加：主干（只往后接）和新的版本引用。任何版本引用没进去就不换单、照实报错；
//!    主干因非快进被拒不算错，转为落后或分叉。
//! 2. 换单：带条件地换本机现状单（不先写本地 `refs/aigit/machines/<本机>`）。没换成不删任何引用；
//!    遇 `StaleLease` 拉回交给统一判定函数。
//! 3. 删：上一份在远端、新一份不需要的本机版本引用。删不掉不算本轮失败，由每日清扫补齐。

use crate::config::Config;
use crate::identity;
use crate::manifest;
use crate::own::{OwnPlan, PendingManifest};
use crate::refs;
use crate::remote::{
    self, FetchSpec, PushItemStatus, PushOp, RejectKind, RemoteError, map_push_rejection,
};
use crate::state::State;
use crate::trunk::{self, AdvanceOutcome, Relation, TrunkPush};
use crate::{CenterConn, Error, MainInfo, Repo, Result, now};
use std::time::{Duration, Instant};

/// 推送步骤的结果摘要。
#[derive(Debug, Default)]
pub struct Step5Outcome {
    pub pushed_main: bool,
    pub merged_main: bool,
    pub advanced_main: bool,
    pub pushed_manifest: bool,
    pub pushed_versions: usize,
    pub deleted_refs: usize,
    pub deferred: bool,
    /// 若主干推送遇到非快进或合并后 `advance` 遇并发冲突，下一轮需重跑。
    pub trunk_needs_retry: bool,
    /// 若主干推送遇到非快进或成功推进，重新算出的两边关系。
    pub updated_relation: Option<Relation>,
    /// 若合并提交推成并 `advance` 了本机主干，返回推进后的本机主干提交号。
    pub new_local_main: Option<String>,
    /// 若本轮主干推成（快进或合并+`advance`），返回新的 `synced_shared`。
    pub new_synced_shared: Option<String>,
}

/// 执行三步推送（遵守 `pushInterval`，按上次“试推”时间算）。
#[allow(clippy::too_many_arguments)]
pub fn execute(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    center: &mut CenterConn,
    main_info: &MainInfo,
    local_main: &str,
    trunk_push: Option<TrunkPush>,
    own_plan: &OwnPlan,
    st: &mut State,
    respect_push_interval: bool,
    started_at: i64,
    started: Instant,
) -> Result<Step5Outcome> {
    if trunk_push.is_none() && !own_plan.has_push() {
        st.push_deferred = false;
        return Ok(Step5Outcome::default());
    }
    if should_defer(cfg, st, respect_push_interval, started_at) {
        st.push_deferred = true;
        return Ok(Step5Outcome {
            deferred: true,
            ..Step5Outcome::default()
        });
    }

    // 只要真正准备发推送，就记下“上次试推时间”（哪怕被拒或失败，也防止常驻空转）。
    st.last_push_attempt_at = Some(now());
    st.push_deferred = false;

    let timeout = cfg.remote_timeout_duration();
    let mut out = Step5Outcome::default();

    // 1. 加：主干（领先或合并提交）+ 本机新版本引用；合并提交推成后立即 advance 本机主干。
    step1_add(
        repo,
        remote_name,
        center,
        main_info,
        local_main,
        trunk_push.as_ref(),
        &own_plan.add_version_ops,
        st,
        started_at,
        started,
        timeout,
        &mut out,
    )?;

    // 2. 换单：带条件替换本机现状单（同步写入第 1 步刚推进的主干与 synced_shared）。
    if let Some(pending) = prepare_manifest_after_step1(own_plan, &out) {
        step2_replace_manifest(
            repo,
            remote_name,
            main_info,
            &pending,
            st,
            started_at,
            started,
            timeout,
            &mut out,
        )?;
    }

    // 3. 删：仅在换单成功后删除旧版本引用；删不掉不算本轮失败（每日清扫会补）。
    if !own_plan.delete_version_ops.is_empty() {
        step3_delete_old(
            repo,
            remote_name,
            &own_plan.delete_version_ops,
            timeout,
            &mut out,
        );
    }

    Ok(out)
}

fn prepare_manifest_after_step1(own_plan: &OwnPlan, out: &Step5Outcome) -> Option<PendingManifest> {
    if let Some(mut pending) = own_plan.pending_manifest.clone() {
        if let Some(m) = &out.new_local_main {
            pending.manifest.main = m.clone();
        }
        if let Some(ss) = &out.new_synced_shared {
            pending.manifest.synced_shared = Some(ss.clone());
        }
        return Some(pending);
    }
    let mut fallback = own_plan.fallback_manifest.clone()?;
    let main_changed = out
        .new_local_main
        .as_deref()
        .is_some_and(|m| m != fallback.manifest.main);
    let synced_changed = out
        .new_synced_shared
        .as_deref()
        .is_some_and(|ss| fallback.manifest.synced_shared.as_deref() != Some(ss));
    if !main_changed && !synced_changed {
        return None;
    }
    if let Some(m) = &out.new_local_main {
        fallback.manifest.main = m.clone();
    }
    if let Some(ss) = &out.new_synced_shared {
        fallback.manifest.synced_shared = Some(ss.clone());
    }
    Some(fallback)
}

fn should_defer(cfg: &Config, st: &State, respect: bool, started_at: i64) -> bool {
    if !respect || cfg.push_interval == 0 {
        return false;
    }
    st.last_push_attempt_at.is_some_and(|last| {
        started_at.saturating_sub(last) < i64::try_from(cfg.push_interval).unwrap_or(i64::MAX)
    })
}

#[allow(clippy::too_many_arguments)]
fn step1_add(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    main_info: &MainInfo,
    local_main: &str,
    trunk_push: Option<&TrunkPush>,
    add_version_ops: &[PushOp],
    st: &mut State,
    started_at: i64,
    started: Instant,
    timeout: Option<Duration>,
    out: &mut Step5Outcome,
) -> Result<()> {
    let mut ops = Vec::with_capacity(usize::from(trunk_push.is_some()) + add_version_ops.len());
    if let Some(tp) = trunk_push {
        ops.push(tp.to_push_op());
    }
    ops.extend(add_version_ops.iter().cloned());
    if ops.is_empty() {
        return Ok(());
    }

    let report = match remote::push(repo, remote_name, &ops, true, timeout) {
        Ok(r) => r,
        Err(e) => return fail_remote(repo, remote_name, st, started_at, started, e),
    };

    if let Some(tp) = trunk_push {
        check_main_push(
            repo,
            remote_name,
            center,
            main_info,
            local_main,
            tp,
            &report,
            st,
            started_at,
            started,
            timeout,
            out,
        )?;
    }

    for op in add_version_ops {
        let PushOp::FastForward { remote_ref, .. } = op else {
            continue;
        };
        match report.status_of(remote_ref) {
            Some(PushItemStatus::Ok) => out.pushed_versions += 1,
            Some(PushItemStatus::Rejected { kind, summary }) => {
                let err = map_push_rejection(remote_ref, *kind, summary, &report.stderr);
                return fail_remote(repo, remote_name, st, started_at, started, err);
            }
            None => {
                return record_and_err(
                    repo,
                    remote_name,
                    st,
                    started_at,
                    started,
                    "remote_error",
                    format!("远端未返回版本引用 {remote_ref} 的推送结果"),
                );
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_main_push(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    main_info: &MainInfo,
    local_main: &str,
    trunk_push: &TrunkPush,
    report: &remote::PushReport,
    st: &mut State,
    started_at: i64,
    started: Instant,
    timeout: Option<Duration>,
    out: &mut Step5Outcome,
) -> Result<()> {
    let main_ref = refs::remote_main_ref(&main_info.branch);
    let shared_ref = refs::local_shared_main_ref(remote_name, &main_info.branch);
    match report.status_of(&main_ref) {
        Some(PushItemStatus::Ok) => {
            out.pushed_main = true;
            repo.update_ref(&shared_ref, &trunk_push.commit)?;
            if trunk_push.is_merge {
                out.merged_main = true;
                // 先推、后动本机：推成了才 advance 本机主干到这个合并提交。
                match trunk::advance_shared(
                    center,
                    &trunk_push.commit,
                    &trunk_push.expect_local_main,
                )? {
                    AdvanceOutcome::Advanced(new_main) => {
                        out.advanced_main = true;
                        let new_rel = trunk::relation(repo, &new_main, Some(&trunk_push.commit))?;
                        out.new_local_main = Some(new_main);
                        out.new_synced_shared = Some(trunk_push.commit.clone());
                        out.updated_relation = Some(new_rel);
                        if new_rel != Relation::Same {
                            out.trunk_needs_retry = true;
                        }
                    }
                    AdvanceOutcome::Retry => {
                        // 本机主干这期间又落了东西：下一轮又是分叉，再并一次即可收敛。
                        out.trunk_needs_retry = true;
                        out.updated_relation = Some(Relation::Diverged);
                    }
                }
            } else {
                out.new_synced_shared = Some(trunk_push.commit.clone());
                out.updated_relation = Some(Relation::Same);
            }
            Ok(())
        }
        Some(PushItemStatus::Rejected {
            kind: RejectKind::NonFastForward,
            ..
        }) => {
            // 别人先推了主干：不是错，拉下最新共有主干并留待下一轮重算。
            out.trunk_needs_retry = true;
            if let Err(e) = remote::fetch(
                repo,
                remote_name,
                &[FetchSpec {
                    remote_ref: main_ref,
                    local_ref: shared_ref.clone(),
                }],
                timeout,
            ) {
                return fail_remote(repo, remote_name, st, started_at, started, e);
            }
            let shared = repo.read_ref(&shared_ref)?;
            out.updated_relation = Some(trunk::relation(repo, local_main, shared.as_deref())?);
            Ok(())
        }
        Some(PushItemStatus::Rejected { kind, summary }) => {
            let err = map_push_rejection(&main_ref, *kind, summary, &report.stderr);
            fail_remote(repo, remote_name, st, started_at, started, err)
        }
        None => record_and_err(
            repo,
            remote_name,
            st,
            started_at,
            started,
            "remote_error",
            format!("远端未返回主干 {main_ref} 的推送结果"),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn step2_replace_manifest(
    repo: &Repo,
    remote_name: &str,
    main_info: &MainInfo,
    pending: &PendingManifest,
    st: &mut State,
    started_at: i64,
    started: Instant,
    timeout: Option<Duration>,
    out: &mut Step5Outcome,
) -> Result<()> {
    let oid = manifest::write_active_commit(repo, &pending.manifest)?;
    let own_ref = refs::machine_ref(&main_info.machine);
    let op = PushOp::ReplaceWithLease {
        commit: oid.clone(),
        remote_ref: own_ref.clone(),
        expect_oid: pending.lease.clone(),
    };

    let report = match remote::push(repo, remote_name, &[op], true, timeout) {
        Ok(r) => r,
        Err(e) => return fail_remote(repo, remote_name, st, started_at, started, e),
    };

    match report.status_of(&own_ref) {
        Some(PushItemStatus::Ok) => {
            out.pushed_manifest = true;
            repo.update_ref(
                &refs::local_remote_machine_ref(remote_name, &main_info.machine),
                &oid,
            )?;
            repo.update_ref(
                &refs::local_seen_machine_ref(remote_name, &main_info.machine),
                &oid,
            )?;
            Ok(())
        }
        Some(PushItemStatus::Rejected {
            kind: RejectKind::StaleLease,
            ..
        }) => {
            let self_site = repo.site();
            let state = match identity::refresh_self_after_stale_lease(
                repo,
                remote_name,
                &main_info.machine,
                &self_site,
                timeout,
            ) {
                Ok(s) => s,
                Err(e) => return fail_remote(repo, remote_name, st, started_at, started, e),
            };
            if let Some((kind, text, _)) = state.alarm(remote_name) {
                return record_and_err(repo, remote_name, st, started_at, started, kind, text);
            }
            record_and_err(
                repo,
                remote_name,
                st,
                started_at,
                started,
                "changed",
                "远端本机现状单刚才被改写，本轮未更新现状单，下一轮将重试".to_string(),
            )
        }
        Some(PushItemStatus::Rejected { kind, summary }) => {
            let err = map_push_rejection(&own_ref, *kind, summary, &report.stderr);
            fail_remote(repo, remote_name, st, started_at, started, err)
        }
        None => record_and_err(
            repo,
            remote_name,
            st,
            started_at,
            started,
            "remote_error",
            format!("远端未返回现状单 {own_ref} 的推送结果"),
        ),
    }
}

fn step3_delete_old(
    repo: &Repo,
    remote_name: &str,
    delete_ops: &[PushOp],
    timeout: Option<Duration>,
    out: &mut Step5Outcome,
) {
    // 第 3 步删除旧引用失败不算本轮失败：新现状单已就位，删不掉的引用会由每日清扫补删。
    if let Ok(report) = remote::push(repo, remote_name, delete_ops, false, timeout) {
        for op in delete_ops {
            if let PushOp::Delete { remote_ref } = op
                && report
                    .status_of(remote_ref)
                    .is_some_and(PushItemStatus::is_ok)
            {
                out.deleted_refs += 1;
            }
        }
    }
}

/// 记录远端通信错误并按分类返回。
pub fn fail_remote<T>(
    repo: &Repo,
    remote_name: &str,
    st: &mut State,
    started_at: i64,
    started: Instant,
    err: RemoteError,
) -> Result<T> {
    let ms = started.elapsed().as_millis() as u64;
    match &err {
        RemoteError::Offline(msg) => st.record_offline(remote_name, started_at, ms, msg.clone()),
        RemoteError::Timeout(msg) => {
            st.record_unreachable(remote_name, started_at, ms, "timeout", msg.clone())
        }
        RemoteError::Auth(msg) => st.record_error(remote_name, started_at, ms, "auth", msg.clone()),
        RemoteError::RefsRefused(msg) => {
            st.record_error(remote_name, started_at, ms, "refs_refused", msg.clone())
        }
        RemoteError::RemoteError(msg) | RemoteError::MissingRef(msg) => {
            st.record_error(remote_name, started_at, ms, "remote_error", msg.clone())
        }
    }
    // 优先把原远端错误返给调用方，state.json 写盘失败不掩盖真实远端错。
    let _ = st.write(&repo.state_path());
    Err(err.into_error())
}

/// 记录非远端通信类的阻断错误并写入 `state.json` 后返回。
pub fn record_and_err<T>(
    repo: &Repo,
    remote_name: &str,
    st: &mut State,
    started_at: i64,
    started: Instant,
    code: &'static str,
    msg: String,
) -> Result<T> {
    let ms = started.elapsed().as_millis() as u64;
    st.record_error(remote_name, started_at, ms, code, msg.clone());
    // 优先保留本次要上报的错误码与原因，写 state.json 失败不覆盖原错误。
    let _ = st.write(&repo.state_path());
    Err(Error::new(code, msg))
}
