//! 一轮里的推送（全包唯一写本机现状单的函数）：严格按“先加 -> 再换单 -> 最后删”三步执行。
//!
//! 1. 加：主干（只往后接）和新的版本引用。任何版本引用没进去就不换单、照实报错；
//!    主干因非快进被拒不算错，转为落后或分叉。
//! 2. 换单：带条件地换本机现状单。没换成不删任何引用；
//!    遇 `StaleLease` 拉回交给统一判定函数。
//! 3. 删：上一份在远端、新一份不需要的本机版本引用。删不掉不算本轮失败，由每日清扫补齐。

use crate::config::Config;
use crate::identity;
use crate::own::{OwnPlan, PendingManifest};
use crate::refs;
use crate::remote::{self, FetchSpec, PushItemStatus, PushOp, RejectKind, map_push_rejection};
use crate::round::RoundCtx;
use crate::state::State;
use crate::trunk::{self, AdvanceOutcome, Relation, TrunkPush};
use crate::{CenterConn, Result, now};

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
    /// 若本轮主干推成或非快进拉回更新了本地 `shared_ref`，返回最新共有主干提交号。
    pub new_shared_main: Option<String>,
    /// 若本轮主干推成（快进或合并+`advance`），返回新的 `synced_shared`。
    pub new_synced_shared: Option<String>,
}

/// Result of the push preflight. No remote operation is performed by the
/// `Empty` or `Deferred` branches. Keeping this boundary explicit makes the
/// later add/replace/delete stages consume one accepted plan.
enum PushPreparation {
    Empty,
    Deferred,
    Ready { trunk_push: Option<TrunkPush> },
}

/// 执行三步推送（遵守 `pushInterval`，按上次“试推”时间算）。
pub(crate) fn execute(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    local_main: &str,
    mut trunk_push: Option<TrunkPush>,
    own_plan: &OwnPlan,
    st: &mut State,
    respect_push_interval: bool,
) -> Result<Step5Outcome> {
    let preparation = prepare_push(ctx, &mut trunk_push, own_plan, st, respect_push_interval)?;
    let PushPreparation::Ready { trunk_push } = preparation else {
        return Ok(match preparation {
            PushPreparation::Empty => Step5Outcome::default(),
            PushPreparation::Deferred => Step5Outcome {
                deferred: true,
                ..Step5Outcome::default()
            },
            PushPreparation::Ready { .. } => unreachable!(),
        });
    };
    execute_prepared(ctx, center, local_main, trunk_push, own_plan, st)
}

fn prepare_push(
    ctx: &RoundCtx<'_>,
    trunk_push: &mut Option<TrunkPush>,
    own_plan: &OwnPlan,
    st: &mut State,
    respect_push_interval: bool,
) -> Result<PushPreparation> {
    if trunk_push.is_none() || ctx.cfg.check.is_none() {
        st.check = None;
    }
    if trunk_push.is_none() && !own_plan.has_push() {
        st.push_deferred = false;
        return Ok(PushPreparation::Empty);
    }
    if should_defer(ctx.cfg, st, respect_push_interval, ctx.started_at) {
        own_plan.advertise(ctx.repo)?;
        st.push_deferred = true;
        return Ok(PushPreparation::Deferred);
    }

    crate::check::prepare(ctx, st, trunk_push)?;
    if trunk_push.is_none() && !own_plan.has_push() {
        st.push_deferred = false;
        return Ok(PushPreparation::Empty);
    }

    // 只要真正准备发推送，就记下“上次试推时间”（哪怕被拒或失败，也防止常驻空转）。
    st.last_push_attempt_at = Some(now());
    st.push_deferred = false;

    Ok(PushPreparation::Ready {
        trunk_push: trunk_push.take(),
    })
}

fn execute_prepared(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    local_main: &str,
    trunk_push: Option<TrunkPush>,
    own_plan: &OwnPlan,
    st: &mut State,
) -> Result<Step5Outcome> {
    let mut out = Step5Outcome::default();

    // 1. 加：主干（领先或合并提交）+ 本机新版本引用；合并提交推成后立即 advance 本机主干。
    if let Err(e) = step1_add(
        ctx,
        center,
        local_main,
        trunk_push.as_ref(),
        &own_plan.add_version_ops,
        st,
        &mut out,
    ) {
        own_plan.advertise(ctx.repo)?;
        return Err(e);
    }

    // 2. 换单：带条件替换本机现状单（同步写入第 1 步刚推进的主干与 synced_shared）。
    if let Some(pending) = own_plan.manifest.resolve_after_step1(
        out.new_local_main.as_deref(),
        out.new_synced_shared.as_deref(),
    ) {
        step2_replace_manifest(ctx, &pending, st, &mut out)?;
    }

    // 3. 删：仅在换单成功后删除旧版本引用；删不掉不算本轮失败（每日清扫会补）。
    if !own_plan.delete_version_refs.is_empty() {
        step3_delete_old(ctx, &own_plan.delete_version_refs, &mut out);
    }

    Ok(out)
}

fn should_defer(cfg: &Config, st: &State, respect: bool, started_at: i64) -> bool {
    if !respect || cfg.push_interval == 0 {
        return false;
    }
    st.last_push_attempt_at.is_some_and(|last| {
        started_at.saturating_sub(last) < i64::try_from(cfg.push_interval).unwrap_or(i64::MAX)
    })
}

fn step1_add(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    local_main: &str,
    trunk_push: Option<&TrunkPush>,
    add_version_ops: &[PushOp],
    st: &mut State,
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

    let report = match remote::push(ctx.repo, ctx.remote_name, &ops, true, ctx.timeout()) {
        Ok(r) => r,
        Err(e) => return ctx.fail_remote(st, e),
    };

    if let Some(tp) = trunk_push {
        check_main_push(ctx, center, local_main, tp, &report, st, out)?;
    }

    for op in add_version_ops {
        let PushOp::FastForward { remote_ref, .. } = op else {
            continue;
        };
        match report.status_of(remote_ref) {
            Some(PushItemStatus::Ok) => out.pushed_versions += 1,
            Some(PushItemStatus::Rejected { kind, summary }) => {
                let err = map_push_rejection(remote_ref, *kind, summary, &report.stderr);
                return ctx.fail_remote(st, err);
            }
            None => {
                return ctx.record_and_err(
                    st,
                    "remote_error",
                    format!("远端未返回版本引用 {remote_ref} 的推送结果"),
                );
            }
        }
    }
    Ok(())
}

fn check_main_push(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    local_main: &str,
    trunk_push: &TrunkPush,
    report: &remote::PushReport,
    st: &mut State,
    out: &mut Step5Outcome,
) -> Result<()> {
    let main_ref = refs::remote_main_ref(&ctx.main_info.branch);
    let shared_ref = refs::local_shared_main_ref(ctx.remote_name, &ctx.main_info.branch);
    match report.status_of(&main_ref) {
        Some(PushItemStatus::Ok) => {
            out.pushed_main = true;
            ctx.repo.update_ref(&shared_ref, &trunk_push.commit)?;
            out.new_shared_main = Some(trunk_push.commit.clone());
            if trunk_push.is_merge {
                out.merged_main = true;
                // 先推、后动本机：推成了才 advance 本机主干到这个合并提交。
                match trunk::advance_shared(
                    ctx,
                    center,
                    st,
                    &trunk_push.commit,
                    &trunk_push.expect_local_main,
                )? {
                    AdvanceOutcome::Advanced(new_main) => {
                        out.advanced_main = true;
                        let new_rel =
                            trunk::relation(ctx.repo, &new_main, Some(&trunk_push.commit))?;
                        out.new_local_main = Some(new_main);
                        out.new_synced_shared = Some(trunk_push.commit.clone());
                        out.updated_relation = Some(new_rel);
                        if new_rel != Relation::Same {
                            out.trunk_needs_retry = true;
                        }
                    }
                    AdvanceOutcome::Retry => {
                        out.trunk_needs_retry = true;
                        let current = center.main_info(false)?.main;
                        out.updated_relation = Some(trunk::relation(
                            ctx.repo,
                            &current,
                            Some(&trunk_push.commit),
                        )?);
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
                ctx.repo,
                ctx.remote_name,
                &[FetchSpec {
                    remote_ref: main_ref,
                    local_ref: shared_ref.clone(),
                }],
                ctx.timeout(),
            ) {
                return ctx.fail_remote(st, e);
            }
            let shared = ctx.repo.read_ref(&shared_ref)?;
            out.new_shared_main = shared.clone();
            out.updated_relation = Some(trunk::relation(ctx.repo, local_main, shared.as_deref())?);
            Ok(())
        }
        Some(PushItemStatus::Rejected { kind, summary }) => {
            let err = map_push_rejection(&main_ref, *kind, summary, &report.stderr);
            ctx.fail_remote(st, err)
        }
        None => ctx.record_and_err(
            st,
            "remote_error",
            format!("远端未返回主干 {main_ref} 的推送结果"),
        ),
    }
}

fn step2_replace_manifest(
    ctx: &RoundCtx<'_>,
    pending: &PendingManifest,
    st: &mut State,
    out: &mut Step5Outcome,
) -> Result<()> {
    let oid = crate::own::advertise(ctx.repo, pending)?;
    let own_ref = refs::machine_ref(&ctx.main_info.machine);
    let op = PushOp::ReplaceWithLease {
        commit: oid.clone(),
        remote_ref: own_ref.clone(),
        expect_oid: pending.lease.clone(),
    };

    let report = match remote::push(ctx.repo, ctx.remote_name, &[op], true, ctx.timeout()) {
        Ok(r) => r,
        Err(e) => return ctx.fail_remote(st, e),
    };

    match report.status_of(&own_ref) {
        Some(PushItemStatus::Ok) => {
            out.pushed_manifest = true;
            ctx.repo.update_ref(
                &refs::local_remote_machine_ref(ctx.remote_name, &ctx.main_info.machine),
                &oid,
            )?;
            ctx.repo.update_ref(
                &refs::local_seen_machine_ref(ctx.remote_name, &ctx.main_info.machine),
                &oid,
            )?;
            Ok(())
        }
        Some(PushItemStatus::Rejected {
            kind: RejectKind::StaleLease,
            ..
        }) => {
            let state = match identity::refresh_self_after_stale_lease(
                ctx.repo,
                ctx.remote_name,
                &ctx.main_info.machine,
                &ctx.self_site,
                ctx.timeout(),
            ) {
                Ok(s) => s,
                Err(e) => return ctx.fail_sync(st, e),
            };
            if let Some((kind, text, _)) = state.alarm(ctx.remote_name) {
                return ctx.record_and_err(st, kind, text);
            }
            ctx.record_and_err(
                st,
                "changed",
                "远端本机现状单刚才被改写，本轮未更新现状单，下一轮将重试".to_string(),
            )
        }
        Some(PushItemStatus::Rejected { kind, summary }) => {
            let err = map_push_rejection(&own_ref, *kind, summary, &report.stderr);
            ctx.fail_remote(st, err)
        }
        None => ctx.record_and_err(
            st,
            "remote_error",
            format!("远端未返回现状单 {own_ref} 的推送结果"),
        ),
    }
}

fn step3_delete_old(ctx: &RoundCtx<'_>, delete_refs: &[String], out: &mut Step5Outcome) {
    // 第 3 步删除旧引用失败不算本轮失败：新现状单已就位，删不掉的引用会由每日清扫补删。
    if let Ok((deleted, _)) =
        remote::delete_refs(ctx.repo, ctx.remote_name, delete_refs, ctx.timeout())
    {
        out.deleted_refs = deleted;
    }
}
