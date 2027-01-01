//! 本机的改动：按唯一归属规则与现算 `landed` 拼出本机新现状单，
//! 并拆出“加版本 / 换现状单 / 删旧引用”三步推送计划。

use crate::identity::{SelfManifestState, SelfSync};
use crate::manifest::{self, Manifest};
use crate::refs;
use crate::remote::PushOp;
use crate::round::{RoundCtx, RoundOpts};
use crate::{CenterConn, MANIFEST_FORMAT, Repo, Result, is_own_change};
use std::collections::BTreeSet;

/// 本机现状单与主远端上次确认的提交号。
#[derive(Debug, Clone)]
pub struct PendingManifest {
    pub manifest: Manifest,
    pub lease: Option<String>,
    pub previous_seq: Option<i64>,
}

/// 第 2 步换单策略：直接换单、仅在主干第 1 步变化时补换、或不换。
#[derive(Debug, Clone, Default)]
pub enum ManifestPlan {
    #[default]
    None,
    /// 本身已有内容变化（或远端缺失/回拨/重装接回/搬家），必须换单。
    Always(PendingManifest),
    /// 原内容与远端一致；若第 1 步推进了本机主干或 `synced_shared`，带新值补换单。
    IfTrunkChanges(PendingManifest),
}

impl ManifestPlan {
    /// 第 1 步主干推送结束后，决定第 2 步是否需要换单并写入最新的 `main` 与 `synced_shared`。
    pub fn resolve_after_step1(
        self,
        new_local_main: Option<&str>,
        new_synced_shared: Option<&str>,
    ) -> Option<PendingManifest> {
        let (mut pending, must_push) = match self {
            Self::None => return None,
            Self::Always(p) => (p, true),
            Self::IfTrunkChanges(p) => (p, false),
        };
        let main_changed = new_local_main.is_some_and(|m| m != pending.manifest.main);
        let synced_changed = new_synced_shared
            .is_some_and(|ss| pending.manifest.synced_shared.as_deref() != Some(ss));
        if !must_push && !main_changed && !synced_changed {
            return None;
        }
        if let Some(m) = new_local_main {
            pending.manifest.main = m.to_string();
        }
        if let Some(ss) = new_synced_shared {
            pending.manifest.synced_shared = Some(ss.to_string());
        }
        Some(pending)
    }
}

/// 本机改动这一步的规划结果。
#[derive(Debug, Default)]
pub struct OwnPlan<'a> {
    /// 本轮已验过的本机远端单。仅当直连引用仍指向同一提交时可复用。
    pub(crate) previous: Option<&'a Manifest>,
    /// 若本机身份被挡住（`duplicate_machine` / `forgotten` / `format`），返回 `(kind, text)`。
    pub blocked: Option<(&'static str, String)>,
    /// 推第 1 步：要新增到远端的本机版本引用。
    pub add_version_ops: Vec<PushOp>,
    /// 推第 2 步：带条件替换本机现状单的计划。
    pub manifest: ManifestPlan,
    /// 推第 3 步：上一份在远端、新一份不再需要的本机版本引用（已核对归属本机）。
    pub delete_version_refs: Vec<String>,
    /// 推完之后本机远端现状单所列的版本引用集合（供每日清扫保留）。
    pub current_remote_refs: BTreeSet<String>,
}

impl OwnPlan<'_> {
    pub(crate) fn advertise(&self, repo: &Repo) -> Result<()> {
        if let ManifestPlan::Always(pending) = &self.manifest {
            advertise(repo, pending, self.previous)?;
        }
        Ok(())
    }

    pub fn has_push(&self) -> bool {
        !self.add_version_ops.is_empty()
            || matches!(self.manifest, ManifestPlan::Always(_))
            || !self.delete_version_refs.is_empty()
    }
}

/// `own::plan` 的本轮输入（减少位置参数）。
pub(crate) struct OwnInput<'a, 'sync> {
    pub local_main: &'a str,
    pub shared_main: Option<&'a str>,
    pub synced_shared: Option<&'a str>,
    pub self_sync: &'sync SelfSync,
    pub opts: RoundOpts,
}

/// 计算本机改动这一步的三步推送计划。
pub(crate) fn plan<'a>(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    input: &OwnInput<'_, 'a>,
) -> Result<OwnPlan<'a>> {
    let policy = match resolve_self_policy(
        input.self_sync,
        ctx.remote_name,
        input.opts.allow_rejoin,
        input.opts.allow_moved,
    ) {
        Ok(v) => v,
        Err(blocked) => {
            return Ok(OwnPlan {
                blocked: Some(blocked),
                ..OwnPlan::default()
            });
        }
    };

    let offer = crate::versions::offer(ctx, input.local_main, input.shared_main)?;

    let desired = Manifest {
        format: MANIFEST_FORMAT,
        machine: ctx.main_info.machine.clone(),
        name: ctx.machine_name.clone(),
        site: ctx.self_site.clone(),
        written: ctx.started_at,
        seq: manifest::next_seq(ctx.started_at, input.self_sync.prev_seq),
        branch: ctx.main_info.branch.clone(),
        main: input.local_main.to_string(),
        synced_shared: input.synced_shared.map(str::to_string),
        merge_rules: ctx.main_info.merge_rules.clone(),
        changes: offer.changes,
        landed: offer.landed,
        pins: (!offer.pins.is_empty()).then(|| Box::new(offer.pins)),
        drafts_paused: ctx.cfg.drafts.is_none(),
        facts: ctx.fingerprint.facts.clone(),
        parts: Default::default(),
    };
    let desired_refs = desired.desired_version_refs();

    if !policy.force_rewrite
        && let Some(rm) = policy.prev_remote
        && rm.same_content(&desired)
        && ctx.repo.read_ref(&refs::machine_ref(&desired.machine))? == policy.lease
    {
        return Ok(OwnPlan {
            previous: policy.prev_remote,
            manifest: ManifestPlan::IfTrunkChanges(PendingManifest {
                manifest: desired,
                lease: policy.lease,
                previous_seq: input.self_sync.prev_seq,
            }),
            current_remote_refs: desired_refs,
            ..OwnPlan::default()
        });
    }

    let on_remote_refs = policy
        .prev_remote
        .map(Manifest::desired_version_refs)
        .unwrap_or_default();
    let add_version_ops = build_add_ops(&desired_refs, &on_remote_refs, policy.force_push_all);
    let delete_version_refs = build_delete_refs(
        center,
        &ctx.main_info.machine,
        &desired_refs,
        &on_remote_refs,
    )?;

    Ok(OwnPlan {
        previous: policy.prev_remote,
        blocked: None,
        add_version_ops,
        manifest: ManifestPlan::Always(PendingManifest {
            manifest: desired,
            lease: policy.lease,
            previous_seq: input.self_sync.prev_seq,
        }),
        delete_version_refs,
        current_remote_refs: desired_refs,
    })
}

/// 本机供直连读取的单子独立于主远端的已确认抄本。两条路共用一个序号空间。
pub(crate) fn advertise(
    repo: &Repo,
    pending: &PendingManifest,
    verified: Option<&Manifest>,
) -> Result<String> {
    let desired = &pending.manifest;
    let refname = refs::machine_ref(&desired.machine);
    let advertised = repo.read_ref(&refname)?;
    let parsed;
    let previous = match advertised.as_deref() {
        None => None,
        Some(_) if advertised == pending.lease && verified.is_some() => verified,
        Some(oid) => {
            parsed = manifest::read_commit(repo, oid)?;
            match &parsed {
                manifest::ParsedManifest::UnsupportedFormat { format, .. } => {
                    return crate::err(
                        "format",
                        format!("本机现状单格式（第 {format} 版）不受支持，已保留原单"),
                    );
                }
                manifest::ParsedManifest::Active(prev) => Some(prev.as_ref()),
                manifest::ParsedManifest::Forgotten(_) => None,
            }
        }
    };
    if let (Some(prev), Some(oid)) = (previous, advertised)
        && pending.previous_seq.is_none_or(|seq| prev.seq > seq)
        && prev.same_content(desired)
    {
        return Ok(oid);
    }
    let mut next;
    let current = if let Some(prev) = previous.filter(|prev| prev.seq >= desired.seq) {
        next = desired.clone();
        next.seq = prev.seq.saturating_add(1);
        &next
    } else {
        desired
    };
    let oid = manifest::write_active_commit(repo, current, previous)?;
    repo.update_ref(&refname, &oid)?;
    Ok(oid)
}

struct SelfPolicy<'a> {
    prev_remote: Option<&'a Manifest>,
    lease: Option<String>,
    force_push_all: bool,
    force_rewrite: bool,
}

fn resolve_self_policy<'a>(
    self_sync: &'a SelfSync,
    remote_name: &str,
    allow_rejoin: bool,
    allow_moved: bool,
) -> std::result::Result<SelfPolicy<'a>, (&'static str, String)> {
    match &self_sync.state {
        SelfManifestState::Missing => Ok(SelfPolicy {
            prev_remote: None,
            lease: None,
            force_push_all: true,
            force_rewrite: false,
        }),
        SelfManifestState::Own(m) => Ok(SelfPolicy {
            prev_remote: Some(m.as_ref()),
            lease: self_sync.remote_oid.clone(),
            force_push_all: self_sync.rolled_back,
            force_rewrite: self_sync.rolled_back,
        }),
        SelfManifestState::Forgotten { .. } => {
            if allow_rejoin {
                Ok(SelfPolicy {
                    prev_remote: None,
                    lease: self_sync.remote_oid.clone(),
                    force_push_all: true,
                    force_rewrite: true,
                })
            } else {
                let (k, t, _) = self_sync.state.alarm(remote_name).expect("forgotten alarm");
                Err((k, t))
            }
        }
        SelfManifestState::DuplicateMachine { .. } => {
            if allow_moved {
                Ok(SelfPolicy {
                    prev_remote: None,
                    lease: self_sync.remote_oid.clone(),
                    force_push_all: true,
                    force_rewrite: true,
                })
            } else {
                let (k, t, _) = self_sync.state.alarm(remote_name).expect("dup alarm");
                Err((k, t))
            }
        }
        SelfManifestState::UnsupportedFormat { .. } => {
            let (k, t, _) = self_sync.state.alarm(remote_name).expect("format alarm");
            Err((k, t))
        }
    }
}

fn build_add_ops(
    desired_refs: &BTreeSet<String>,
    on_remote_refs: &BTreeSet<String>,
    force_push_all: bool,
) -> Vec<PushOp> {
    let add = |refname: &String| {
        let (_, commit) = refs::parse_version_ref(refname)?;
        Some(PushOp::FastForward {
            commit: commit.to_string(),
            remote_ref: refname.clone(),
        })
    };
    if force_push_all {
        desired_refs.iter().filter_map(add).collect()
    } else {
        desired_refs
            .difference(on_remote_refs)
            .filter_map(add)
            .collect()
    }
}

/// 只删归本机的改动名下的远端引用（核对中心 `dir.machine`，绝不误删对端改动）。
fn build_delete_refs(
    center: &mut CenterConn,
    self_machine: &str,
    desired_refs: &BTreeSet<String>,
    on_remote_refs: &BTreeSet<String>,
) -> Result<Vec<String>> {
    let pin_group = refs::pin_group(self_machine);
    let mut pins = Vec::new();
    let mut candidates: Vec<(String, String)> = Vec::new();
    let mut change_ids: BTreeSet<String> = BTreeSet::new();
    for refname in on_remote_refs.difference(desired_refs) {
        if let Some((cid, _)) = refs::parse_version_ref(refname) {
            if cid == pin_group {
                pins.push(refname.clone());
                continue;
            }
            change_ids.insert(cid.to_string());
            candidates.push((refname.clone(), cid.to_string()));
        }
    }
    if candidates.is_empty() {
        return Ok(pins);
    }
    let ids: Vec<String> = change_ids.into_iter().collect();
    let items = center.changes_by_ids(&ids, &["dir"], false)?;
    let mut own_ids: BTreeSet<String> = BTreeSet::new();
    for item in items {
        if item["ok"] == true
            && is_own_change(&item, self_machine)
            && let Some(cid) = item["id"].as_str()
        {
            own_ids.insert(cid.to_string());
        }
    }
    Ok(candidates
        .into_iter()
        .filter(|(_, cid)| own_ids.contains(cid))
        .map(|(remote_ref, _)| remote_ref)
        .chain(pins)
        .collect())
}
