//! 一轮的对象到齐后，先记 seen，再核对并收下现状单。
use crate::identity::{self, SelfSync};
use crate::peer_sync::{self, PeerSyncOutcome};
use crate::remote;
use crate::remote_fault::{apply_after_fault, check_errorpoint};
use crate::round::RoundCtx;
use crate::sources::{self, Sheets};
use crate::state::State;
use crate::tracking::{Tracking, Updates};
use crate::{Result, refs};

pub(crate) struct Step2Outcome {
    pub shared_main: Option<String>,
    pub self_sync: Option<SelfSync>,
    self_accepted: Option<String>,
    pub peer_sync: PeerSyncOutcome,
}

impl Step2Outcome {
    pub(crate) fn count_machines(
        &self,
        refs: &remote::RemoteRefs,
        pushed_manifest: bool,
    ) -> (usize, usize) {
        let mut counts = (0, 0);
        for (machine, oid) in &self.peer_sync.accepted {
            if refs.machines.contains_key(machine) {
                match self.peer_sync.parsed_cache.get(oid) {
                    Some(crate::manifest::ParsedManifest::Forgotten(_)) => counts.1 += 1,
                    Some(_) => counts.0 += 1,
                    None => {}
                }
            }
        }
        if pushed_manifest {
            counts.0 += 1;
        } else if let Some(oid) = &self.self_accepted {
            match self.peer_sync.parsed_cache.get(oid) {
                Some(crate::manifest::ParsedManifest::Forgotten(_)) => counts.1 += 1,
                Some(_) => counts.0 += 1,
                None => {}
            }
        }
        counts
    }
}

pub(crate) fn run(
    ctx: &RoundCtx<'_>,
    fetched: bool,
    mut sheets: Sheets,
    st: &mut State,
) -> Result<Step2Outcome> {
    let shared_ref = refs::local_shared_main_ref(ctx.remote_name, &ctx.main_info.branch);
    let mut tracking = Tracking::read(
        ctx.repo,
        ctx.remote_name,
        Some(&shared_ref),
        ctx.cfg.versions,
    )?;
    if !fetched {
        let missing = sources::missing_objects(
            ctx.repo,
            sources::primary_ids(ctx.remote_refs, ctx.cfg.versions),
        )?;
        if let Err(e) = remote::fetch_round(ctx.repo, ctx.remote_name, &missing, ctx.timeout()) {
            return ctx.fail_remote(st, e);
        }
    }

    let shared_main = ctx.remote_refs.main.clone();
    let mut seen = Updates::default();
    seen.set(
        &shared_ref,
        tracking.shared.as_deref(),
        shared_main.as_deref(),
    );
    let mut accepted = Updates::default();
    let machine = &ctx.main_info.machine;
    if ctx.cfg.versions {
        peer_sync::plan_seen(
            ctx.remote_name,
            &tracking.seen,
            &ctx.remote_refs.machines,
            &mut seen,
        );
    }
    seen.write(ctx.repo)?;
    if let Err(e) = apply_after_fault(check_errorpoint("seen", 1), "seen") {
        return ctx.fail_remote(st, e);
    }
    if !ctx.cfg.versions {
        return Ok(Step2Outcome {
            shared_main,
            self_sync: None,
            self_accepted: None,
            peer_sync: PeerSyncOutcome::default(),
        });
    }

    let mut machines = ctx.remote_refs.machines.clone();
    let self_oid = machines.remove(machine);
    let prev_copy = tracking.accepted.remove(machine);
    peer_sync::read_sheets(
        ctx.repo,
        &machines,
        &tracking.accepted,
        self_oid.iter().chain(prev_copy.iter()),
        &mut sheets,
    )?;
    let self_sync = match identity::accept_self_manifest(
        ctx.remote_name,
        machine,
        &ctx.self_site,
        self_oid.as_deref(),
        prev_copy.as_deref(),
        &sheets,
        &mut accepted,
    ) {
        Ok(s) => s,
        Err(e) => return ctx.fail_sync(st, e),
    };
    let self_accepted = self_oid.and_then(|oid| {
        if self_sync.rolled_back {
            prev_copy
        } else {
            Some(oid)
        }
    });
    let peer_sync = peer_sync::accept_peers(
        ctx.repo,
        ctx.remote_name,
        &machines,
        tracking.accepted,
        sheets,
        &mut accepted,
    );
    accepted.write(ctx.repo)?;
    Ok(Step2Outcome {
        shared_main,
        self_sync: Some(self_sync),
        self_accepted,
        peer_sync,
    })
}

/// 主远端读不到时只处理直连来源，保留本机回执。
pub(crate) fn offline_peers(ctx: &RoundCtx<'_>, mut sheets: Sheets) -> Result<PeerSyncOutcome> {
    let mut tracking = Tracking::read(ctx.repo, ctx.remote_name, None, true)?;
    tracking.seen.remove(&ctx.main_info.machine);
    tracking.accepted.remove(&ctx.main_info.machine);
    let mut seen = Updates::default();
    peer_sync::plan_seen(
        ctx.remote_name,
        &tracking.seen,
        &ctx.remote_refs.machines,
        &mut seen,
    );
    seen.write(ctx.repo)?;
    peer_sync::read_sheets(
        ctx.repo,
        &ctx.remote_refs.machines,
        &tracking.accepted,
        std::iter::empty(),
        &mut sheets,
    )?;
    let mut accepted = Updates::default();
    let peers = peer_sync::accept_peers(
        ctx.repo,
        ctx.remote_name,
        &ctx.remote_refs.machines,
        tracking.accepted,
        sheets,
        &mut accepted,
    );
    accepted.write(ctx.repo)?;
    Ok(peers)
}
