//! 本机的改动：按唯一归属规则与现算 `landed` 拼出本机新现状单，
//! 并拆出“加版本 / 换现状单 / 删旧引用”三步推送计划。

use crate::config::Config;
use crate::identity::{SelfManifestState, SelfSync};
use crate::landed;
use crate::manifest::{self, ChangeEntry, Manifest, ManifestDir};
use crate::refs;
use crate::remote::PushOp;
use crate::{CenterConn, MANIFEST_FORMAT, MainInfo, Repo, Result, is_own_change};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// 准备好的本机现状单更新（只造提交对象按提交号推送，不写本地 `refs/aigit/machines/<本机>`）。
#[derive(Debug, Clone)]
pub struct PendingManifest {
    pub manifest: Manifest,
    pub lease: Option<String>,
}

/// 本机改动这一步的规划结果。
#[derive(Debug, Default)]
pub struct OwnPlan {
    /// 若本机身份被挡住（`duplicate_machine` / `forgotten` / `format`），返回 `(kind, text)`。
    pub blocked: Option<(&'static str, String)>,
    /// 推第 1 步：要新增到远端的本机版本引用。
    pub add_version_ops: Vec<PushOp>,
    /// 推第 2 步：带条件替换的本机新现状单。
    pub pending_manifest: Option<PendingManifest>,
    /// 若内容原与远端一致但第 1 步推进了主干或 `synced_shared`，用它直接补换现状单。
    pub fallback_manifest: Option<PendingManifest>,
    /// 推第 3 步：上一份在远端、新一份不再需要的本机版本引用（已核对归属本机）。
    pub delete_version_ops: Vec<PushOp>,
    /// 推完之后本机远端现状单所列的版本引用集合（供每日清扫保留）。
    pub current_remote_refs: BTreeSet<String>,
}

impl OwnPlan {
    pub fn has_push(&self) -> bool {
        !self.add_version_ops.is_empty()
            || self.pending_manifest.is_some()
            || !self.delete_version_ops.is_empty()
    }
}

/// 计算本机改动这一步的三步推送计划。
#[allow(clippy::too_many_arguments)]
pub fn plan(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    center: &mut CenterConn,
    main_info: &MainInfo,
    local_main: &str,
    open_changes: &[Value],
    shared_main: Option<&str>,
    synced_shared: Option<&str>,
    self_sync: &SelfSync,
    allow_rejoin: bool,
    allow_moved: bool,
    now_secs: i64,
) -> Result<OwnPlan> {
    let (prev_remote, lease, force_push_all, force_rewrite) =
        match resolve_self_policy(self_sync, remote_name, allow_rejoin, allow_moved) {
            Ok(v) => v,
            Err(blocked) => {
                return Ok(OwnPlan {
                    blocked: Some(blocked),
                    ..OwnPlan::default()
                });
            }
        };

    let changes = build_open_changes(open_changes, &main_info.machine);
    let landed_calc = landed::compute(
        repo,
        center,
        &main_info.machine,
        local_main,
        shared_main,
        cfg.keep_days,
        now_secs,
        false,
    )?;

    let desired = Manifest {
        format: MANIFEST_FORMAT,
        machine: main_info.machine.clone(),
        name: cfg.effective_machine_name(&main_info.machine),
        site: repo.site(),
        written: now_secs,
        seq: manifest::next_seq(now_secs, self_sync.prev_seq),
        branch: Some(main_info.branch.clone()),
        main: local_main.to_string(),
        synced_shared: synced_shared.map(str::to_string),
        merge_rules: main_info.merge_rules.clone(),
        changes,
        landed: landed_calc.entries,
    };
    let desired_refs = desired.desired_version_refs();

    if !force_rewrite
        && let Some(rm) = prev_remote
        && rm.same_content(&desired)
    {
        return Ok(OwnPlan {
            fallback_manifest: Some(PendingManifest {
                manifest: desired,
                lease,
            }),
            current_remote_refs: desired_refs,
            ..OwnPlan::default()
        });
    }

    let on_remote_refs = prev_remote
        .map(Manifest::desired_version_refs)
        .unwrap_or_default();
    let add_version_ops = build_add_ops(&desired_refs, &on_remote_refs, force_push_all);
    let delete_version_ops =
        build_delete_ops(center, &main_info.machine, &desired_refs, &on_remote_refs)?;

    Ok(OwnPlan {
        blocked: None,
        add_version_ops,
        pending_manifest: Some(PendingManifest {
            manifest: desired,
            lease,
        }),
        fallback_manifest: None,
        delete_version_ops,
        current_remote_refs: desired_refs,
    })
}

#[allow(clippy::type_complexity)]
fn resolve_self_policy<'a>(
    self_sync: &'a SelfSync,
    remote_name: &str,
    allow_rejoin: bool,
    allow_moved: bool,
) -> std::result::Result<(Option<&'a Manifest>, Option<String>, bool, bool), (&'static str, String)>
{
    match &self_sync.state {
        SelfManifestState::Missing => Ok((None, None, true, false)),
        SelfManifestState::Own(m) => Ok((
            Some(m.as_ref()),
            self_sync.remote_oid.clone(),
            self_sync.rolled_back,
            self_sync.rolled_back,
        )),
        SelfManifestState::Forgotten { .. } => {
            if allow_rejoin {
                Ok((None, self_sync.remote_oid.clone(), true, true))
            } else {
                let (k, t, _) = self_sync.state.alarm(remote_name).expect("forgotten alarm");
                Err((k, t))
            }
        }
        SelfManifestState::DuplicateMachine { .. } => {
            if allow_moved {
                Ok((None, self_sync.remote_oid.clone(), true, true))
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

fn build_open_changes(open_changes: &[Value], self_machine: &str) -> BTreeMap<String, ChangeEntry> {
    let mut changes = BTreeMap::new();
    for ch in open_changes {
        // 没有目录挂着的改动（落地被撤回、内核重开时目录早已收尾）不是谁在做的活，
        // 命令行下一次收尾就关掉它；推出去会在对端闪现一个“进行中的改动”。
        if !is_own_change(ch, self_machine) || ch["dir"]["attached"] == Value::Bool(false) {
            continue;
        }
        let Some(cid) = ch["id"].as_str() else {
            continue;
        };
        let Some(latest_commit) = ch["latest"]["commit"].as_str() else {
            continue;
        };
        let head = ch["latest"]["head"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let dir = ManifestDir::from_center_dir(&ch["dir"]);
        changes.insert(
            cid.to_string(),
            ChangeEntry {
                latest: Some(latest_commit.to_string()),
                head,
                dir,
            },
        );
    }
    changes
}

fn build_add_ops(
    desired_refs: &BTreeSet<String>,
    on_remote_refs: &BTreeSet<String>,
    force_push_all: bool,
) -> Vec<PushOp> {
    let iter: Vec<&String> = if force_push_all {
        desired_refs.iter().collect()
    } else {
        desired_refs.difference(on_remote_refs).collect()
    };
    let mut ops = Vec::with_capacity(iter.len());
    for refname in iter {
        if let Some((_, commit)) = refs::parse_version_ref(refname) {
            ops.push(PushOp::FastForward {
                commit: commit.to_string(),
                remote_ref: refname.clone(),
            });
        }
    }
    ops
}

/// 只删归本机的改动名下的远端引用（核对中心 `dir.machine`，绝不误删对端改动）。
fn build_delete_ops(
    center: &mut CenterConn,
    self_machine: &str,
    desired_refs: &BTreeSet<String>,
    on_remote_refs: &BTreeSet<String>,
) -> Result<Vec<PushOp>> {
    let mut candidates: Vec<(String, String)> = Vec::new();
    let mut change_ids: BTreeSet<String> = BTreeSet::new();
    for refname in on_remote_refs.difference(desired_refs) {
        if let Some((cid, _)) = refs::parse_version_ref(refname) {
            change_ids.insert(cid.to_string());
            candidates.push((refname.clone(), cid.to_string()));
        }
    }
    if candidates.is_empty() {
        return Ok(Vec::new());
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
        .map(|(remote_ref, _)| PushOp::Delete { remote_ref })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_change_no_directory_holds_is_not_listed_as_in_progress() {
        let held = json!({"id": "c1", "latest": {"commit": "v1"}, "dir": {"machine": "m", "attached": true}});
        let reopened = json!({"id": "c2", "latest": {"commit": "v2"}, "dir": {"machine": "m", "attached": false}});
        let changes = build_open_changes(&[held, reopened], "m");
        assert_eq!(changes.keys().collect::<Vec<_>>(), ["c1"]);
    }
}
