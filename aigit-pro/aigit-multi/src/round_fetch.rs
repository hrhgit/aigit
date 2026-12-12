//! 一轮里的第 2 步：把共有主干、本机现状单与全部有变化的对端现状单合并成一次 `git fetch`，
//! 拉取成功后再本地解析本机身份与对端现状单。

use crate::config::Config;
use crate::identity::{self, SelfSync};
use crate::peer_sync::{self, PeerFetchPlan, PeerSyncOutcome};
use crate::refs;
use crate::remote::{self, FetchSpec, RemoteRefs};
use crate::round_push::fail_remote;
use crate::state::State;
use crate::{MainInfo, Repo, Result};
use std::time::Instant;

struct Step2Plan {
    shared_ref: String,
    specs: Vec<FetchSpec>,
    peer_plan: Option<PeerFetchPlan>,
}

/// 合并拉取共有主干、本机现状单和对端现状单（拉入 `seen` 校验后才收下）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    main_info: &MainInfo,
    remote_refs: &RemoteRefs,
    reuse_fetched_peers: bool,
    started_at: i64,
    started: Instant,
    st: &mut State,
) -> Result<(Option<String>, Option<SelfSync>, PeerSyncOutcome)> {
    let self_remote_oid = remote_refs
        .machines
        .get(&main_info.machine)
        .map(String::as_str);
    let plan = plan_fetches(
        repo,
        cfg,
        remote_name,
        main_info,
        remote_refs,
        self_remote_oid,
        reuse_fetched_peers,
        started_at,
        started,
        st,
    )?;

    if let Err(e) = remote::fetch(
        repo,
        remote_name,
        &plan.specs,
        cfg.remote_timeout_duration(),
    ) {
        return fail_remote(repo, remote_name, st, started_at, started, e);
    }

    let shared_main = if remote_refs.main.is_some() {
        repo.read_ref(&plan.shared_ref)?
    } else {
        None
    };
    let Some(peer_plan) = plan.peer_plan else {
        return Ok((shared_main, None, PeerSyncOutcome::default()));
    };

    let self_site = repo.site();
    let self_sync = match identity::finish_self_manifest(
        repo,
        remote_name,
        &main_info.machine,
        &self_site,
        self_remote_oid,
    ) {
        Ok(s) => s,
        Err(e) => return fail_remote(repo, remote_name, st, started_at, started, e),
    };
    let peer_sync = match peer_sync::finish_peers(
        repo,
        remote_name,
        &main_info.machine,
        remote_refs,
        peer_plan,
    ) {
        Ok(p) => p,
        Err(e) => return fail_remote(repo, remote_name, st, started_at, started, e),
    };
    Ok((shared_main, Some(self_sync), peer_sync))
}

#[allow(clippy::too_many_arguments)]
fn plan_fetches(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    main_info: &MainInfo,
    remote_refs: &RemoteRefs,
    self_remote_oid: Option<&str>,
    reuse_fetched_peers: bool,
    started_at: i64,
    started: Instant,
    st: &mut State,
) -> Result<Step2Plan> {
    let shared_ref = refs::local_shared_main_ref(remote_name, &main_info.branch);
    let mut specs = Vec::new();
    if let Some(rm) = &remote_refs.main {
        let local_shared = repo.read_ref(&shared_ref)?;
        let need = local_shared.as_deref() != Some(rm.as_str()) || !repo.has_commit(rm)?;
        if need {
            specs.push(FetchSpec {
                remote_ref: refs::remote_main_ref(&main_info.branch),
                local_ref: shared_ref.clone(),
            });
        }
    } else {
        repo.delete_ref(&shared_ref)?;
    }

    let peer_plan = if cfg.versions {
        match identity::plan_self_fetch(repo, remote_name, &main_info.machine, self_remote_oid) {
            Ok(Some(spec)) => specs.push(spec),
            Ok(None) => {}
            Err(e) => return fail_remote(repo, remote_name, st, started_at, started, e),
        }
        match peer_sync::plan_peer_fetches(
            repo,
            remote_name,
            &main_info.machine,
            remote_refs,
            reuse_fetched_peers,
        ) {
            Ok(mut p) => {
                specs.append(&mut p.specs);
                Some(p)
            }
            Err(e) => return fail_remote(repo, remote_name, st, started_at, started, e),
        }
    } else {
        None
    };

    Ok(Step2Plan {
        shared_ref,
        specs,
        peer_plan,
    })
}
