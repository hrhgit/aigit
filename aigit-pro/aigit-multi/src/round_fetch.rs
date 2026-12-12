//! 一轮里的第 2 步：把共有主干、本机现状单与全部有变化的对端现状单合并成一次 `git fetch`，
//! 拉取成功后再本地解析本机身份与对端现状单。

use crate::Result;
use crate::identity::{self, SelfFetchPlan, SelfSync};
use crate::peer_sync::{self, PeerFetchPlan, PeerSyncOutcome};
use crate::refs;
use crate::remote::{self, FetchSpec};
use crate::round::RoundCtx;
use crate::state::State;

pub(crate) struct Step2Outcome {
    pub shared_main: Option<String>,
    pub self_sync: Option<SelfSync>,
    pub peer_sync: PeerSyncOutcome,
}

struct Step2Plan {
    shared_ref: String,
    local_shared: Option<String>,
    fetched_shared: bool,
    specs: Vec<FetchSpec>,
    self_plan: Option<SelfFetchPlan>,
    peer_plan: Option<PeerFetchPlan>,
}

/// 合并拉取共有主干、本机现状单和对端现状单（拉入 `seen` 校验后才收下）。
pub(crate) fn run(
    ctx: &RoundCtx<'_>,
    reuse_fetched_peers: bool,
    st: &mut State,
) -> Result<Step2Outcome> {
    let self_remote_oid = ctx
        .remote_refs
        .machines
        .get(&ctx.main_info.machine)
        .map(String::as_str);
    let plan = plan_fetches(ctx, self_remote_oid, reuse_fetched_peers)?;

    if let Err(e) = remote::fetch(ctx.repo, ctx.remote_name, &plan.specs, ctx.timeout()) {
        return ctx.fail_remote(st, e);
    }

    let shared_main = if plan.fetched_shared {
        ctx.repo.read_ref(&plan.shared_ref)?
    } else {
        plan.local_shared
    };
    let (Some(self_plan), Some(peer_plan)) = (plan.self_plan, plan.peer_plan) else {
        return Ok(Step2Outcome {
            shared_main,
            self_sync: None,
            peer_sync: PeerSyncOutcome::default(),
        });
    };

    let self_sync = match identity::finish_self_manifest(
        ctx.repo,
        ctx.remote_name,
        &ctx.main_info.machine,
        &ctx.self_site,
        self_remote_oid,
        self_plan,
    ) {
        Ok(s) => s,
        Err(e) => return ctx.fail_sync(st, e),
    };
    let peer_sync = peer_sync::finish_peers(
        ctx.repo,
        ctx.remote_name,
        &ctx.main_info.machine,
        ctx.remote_refs,
        peer_plan,
    )?;
    Ok(Step2Outcome {
        shared_main,
        self_sync: Some(self_sync),
        peer_sync,
    })
}

fn plan_fetches(
    ctx: &RoundCtx<'_>,
    self_remote_oid: Option<&str>,
    reuse_fetched_peers: bool,
) -> Result<Step2Plan> {
    let shared_ref = refs::local_shared_main_ref(ctx.remote_name, &ctx.main_info.branch);
    let mut specs = Vec::new();
    let mut local_shared = None;
    let mut fetched_shared = false;

    if let Some(rm) = &ctx.remote_refs.main {
        let cur = ctx.repo.read_ref(&shared_ref)?;
        let need = cur.as_deref() != Some(rm.as_str()) || !ctx.repo.has_commit(rm)?;
        if need {
            fetched_shared = true;
            specs.push(FetchSpec {
                remote_ref: refs::remote_main_ref(&ctx.main_info.branch),
                local_ref: shared_ref.clone(),
            });
        } else {
            local_shared = cur;
        }
    } else {
        ctx.repo.delete_ref(&shared_ref)?;
    }

    let (self_plan, peer_plan) = if ctx.cfg.versions {
        let mut sp = identity::plan_self_fetch(
            ctx.repo,
            ctx.remote_name,
            &ctx.main_info.machine,
            self_remote_oid,
        )?;
        if let Some(spec) = sp.spec.take() {
            specs.push(spec);
        }
        let mut pp = peer_sync::plan_peer_fetches(
            ctx.repo,
            ctx.remote_name,
            &ctx.main_info.machine,
            ctx.remote_refs,
            reuse_fetched_peers,
        )?;
        specs.append(&mut pp.specs);
        (Some(sp), Some(pp))
    } else {
        (None, None)
    };

    Ok(Step2Plan {
        shared_ref,
        local_shared,
        fetched_shared,
        specs,
        self_plan,
        peer_plan,
    })
}
