//! 本机的改动：算本机的新现状单、该推哪些版本引用、该删哪些旧引用，并检查机器身份。

use crate::config::Config;
use crate::manifest::{self, ChangeEntry, KeptEntry, Manifest, ManifestDir, ParsedManifest};
use crate::remote::{self, PushOp, RemoteRefs};
use crate::trunk::{self, UnsharedLanding};
use crate::{CenterConn, MANIFEST_FORMAT, MainInfo, Repo, Result, now};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// 本机同步被挡住的原因（身份冲突、已被注销、远端单子格式更新）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnBlocked {
    DuplicateMachine { other_site: String, since: i64 },
    Forgotten { since: i64 },
    UnsupportedFormat { format: u32, since: i64 },
}

impl OwnBlocked {
    pub fn code(&self) -> &'static str {
        match self {
            Self::DuplicateMachine { .. } => "duplicate_machine",
            Self::Forgotten { .. } => "forgotten",
            Self::UnsupportedFormat { .. } => "format",
        }
    }

    pub fn message(&self, remote: &str) -> String {
        match self {
            Self::DuplicateMachine { other_site, .. } => format!(
                "另一个地方（{other_site}）在用同一个机器号，同步已停止：如果是拷出来的，删掉 .git/aigit/ 重新 aigit init；如果是本机仓库搬了位置，运行 aigit multi install {remote} --moved"
            ),
            Self::Forgotten { .. } => {
                format!("本机已被注销，同步已停止：要接回来请重新运行 aigit multi install {remote}")
            }
            Self::UnsupportedFormat { format, .. } => format!(
                "远端本机现状单格式（第 {format} 版）比本机认得的新：请升级本机的 aigit-multi"
            ),
        }
    }
}

/// 准备好的本机现状单更新（尚未写本地引用，等确定不延迟推送时再提交并写入本地引用）。
#[derive(Debug, Clone)]
pub struct PendingManifest {
    pub manifest: Manifest,
    pub lease: Option<String>,
    pub has_unshared_landing: bool,
}

/// 本机改动这一步的规划结果。
#[derive(Debug, Default)]
pub struct OwnPlan {
    pub blocked: Option<OwnBlocked>,
    /// 本机名下的版本推送和版本删除条目（不含现状单本身的 ReplaceWithLease）。
    pub version_ops: Vec<PushOp>,
    /// 需要推出的新现状单。
    pub pending_manifest: Option<PendingManifest>,
    /// 远端已经是期望内容但本地引用还没对上（例如推送成功但回答丢失后恢复）：只同步本地引用。
    pub sync_local_ref_to: Option<String>,
    pub pushed_versions: usize,
    pub deleted_refs: usize,
}

impl OwnPlan {
    pub fn has_push(&self) -> bool {
        !self.version_ops.is_empty() || self.pending_manifest.is_some()
    }
}

struct Baseline {
    remote_manifest: Option<Manifest>,
    prev_local_manifest: Option<Manifest>,
    lease: Option<String>,
    prev_seq: Option<i64>,
    force_push_all: bool,
    remote_oid: Option<String>,
    prev_local_oid: Option<String>,
}

/// 计算本机改动这一步的计划。
#[allow(clippy::too_many_arguments)]
pub fn plan(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    center: &mut CenterConn,
    main_info: &MainInfo,
    open_changes: &[Value],
    remote_refs: &RemoteRefs,
    shared_main: Option<&str>,
    unshared: &[UnsharedLanding],
) -> Result<OwnPlan> {
    let self_site = repo.site();
    let baseline = match resolve_baseline(
        repo,
        remote_name,
        &main_info.machine,
        &self_site,
        remote_refs,
    )? {
        Ok(b) => b,
        Err(blocked) => {
            return Ok(OwnPlan {
                blocked: Some(blocked),
                ..OwnPlan::default()
            });
        }
    };

    let (changes, kept) = build_changes_and_kept(
        repo,
        cfg,
        center,
        &main_info.machine,
        &main_info.main,
        open_changes,
        shared_main,
        unshared,
        baseline
            .remote_manifest
            .as_ref()
            .or(baseline.prev_local_manifest.as_ref()),
    )?;

    let desired = Manifest {
        format: MANIFEST_FORMAT,
        machine: main_info.machine.clone(),
        name: repo.machine_name(&main_info.machine),
        site: self_site,
        written: now(),
        seq: manifest::next_seq(main_info.last_event, baseline.prev_seq),
        main: main_info.main.clone(),
        merge_rules: main_info.merge_rules.clone(),
        changes,
        kept,
    };

    // 如果远端已经和期望的实质内容一模一样，不重写现状单也不推送。
    if let Some(rm) = &baseline.remote_manifest
        && rm.same_content(&desired)
    {
        let sync_local_ref_to = if baseline.prev_local_oid != baseline.remote_oid {
            baseline.remote_oid.clone()
        } else {
            None
        };
        return Ok(OwnPlan {
            sync_local_ref_to,
            ..OwnPlan::default()
        });
    }

    let (version_ops, pushed_versions, deleted_refs) = diff_version_ops(
        &desired,
        baseline.remote_manifest.as_ref(),
        baseline.force_push_all,
    );
    let has_unshared_landing = desired.changes.values().any(|c| c.landing.is_some());
    Ok(OwnPlan {
        blocked: None,
        version_ops,
        pending_manifest: Some(PendingManifest {
            manifest: desired,
            lease: baseline.lease,
            has_unshared_landing,
        }),
        sync_local_ref_to: None,
        pushed_versions,
        deleted_refs,
    })
}

fn diff_version_ops(
    desired: &Manifest,
    remote_manifest: Option<&Manifest>,
    force_push_all: bool,
) -> (Vec<PushOp>, usize, usize) {
    let desired_refs = desired.desired_version_refs();
    let on_remote_refs = remote_manifest
        .map(Manifest::desired_version_refs)
        .unwrap_or_default();

    let mut version_ops = Vec::new();
    let mut pushed_versions = 0usize;
    let to_push: Vec<&String> = if force_push_all {
        desired_refs.iter().collect()
    } else {
        desired_refs.difference(&on_remote_refs).collect()
    };
    for refname in to_push {
        if let Some((_, commit)) = remote::parse_version_ref(refname) {
            version_ops.push(PushOp::FastForward {
                commit: commit.to_string(),
                remote_ref: refname.clone(),
            });
            pushed_versions += 1;
        }
    }

    let mut deleted_refs = 0usize;
    for refname in on_remote_refs.difference(&desired_refs) {
        version_ops.push(PushOp::Delete {
            remote_ref: refname.clone(),
        });
        deleted_refs += 1;
    }
    (version_ops, pushed_versions, deleted_refs)
}

/// 把新现状单写成无父提交、先更新本地 `refs/aigit/machines/<本机>`，返回提交号与推送条目。
pub fn commit_local_manifest(repo: &Repo, pending: &PendingManifest) -> Result<(String, PushOp)> {
    let oid = manifest::write_active_commit(repo, &pending.manifest)?;
    let refname = remote::machine_ref(&pending.manifest.machine);
    repo.update_ref(&refname, &oid)?;
    let op = PushOp::ReplaceWithLease {
        commit: oid.clone(),
        remote_ref: refname,
        expect_oid: pending.lease.clone(),
    };
    Ok((oid, op))
}

fn resolve_baseline(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    self_site: &str,
    remote_refs: &RemoteRefs,
) -> Result<std::result::Result<Baseline, OwnBlocked>> {
    let own_ref = remote::machine_ref(self_machine);
    let prev_local_oid = repo.read_ref(&own_ref)?;
    let prev_local_parsed = match &prev_local_oid {
        Some(oid) => manifest::read_commit(repo, oid).ok(),
        None => None,
    };
    let prev_local_manifest = match &prev_local_parsed {
        Some(ParsedManifest::Active(m)) => Some(m.clone()),
        _ => None,
    };

    let remote_oid = remote_refs.machines.get(self_machine).cloned();
    let Some(r_oid) = remote_oid.clone() else {
        // 远端上没有本机名下的现状单（首次同步或远端换空了）：全推一遍。
        return Ok(Ok(Baseline {
            remote_manifest: None,
            prev_local_manifest,
            lease: None,
            prev_seq: prev_local_parsed.as_ref().map(ParsedManifest::seq),
            force_push_all: true,
            remote_oid: None,
            prev_local_oid,
        }));
    };

    let remote_parsed = if prev_local_oid.as_deref() == Some(r_oid.as_str()) {
        match prev_local_parsed.clone() {
            Some(p) => p,
            None => manifest::read_commit(repo, &r_oid)?,
        }
    } else {
        let local_copy = remote::local_remote_machine_ref(remote_name, self_machine);
        match manifest::read_ref(repo, &local_copy)? {
            Some((_, p)) => p,
            None => manifest::read_commit(repo, &r_oid)?,
        }
    };

    match remote_parsed {
        ParsedManifest::UnsupportedFormat {
            format, written, ..
        } => Ok(Err(OwnBlocked::UnsupportedFormat {
            format,
            since: written,
        })),
        ParsedManifest::Forgotten(f) => Ok(Err(OwnBlocked::Forgotten { since: f.written })),
        ParsedManifest::Active(m) if m.site != self_site => Ok(Err(OwnBlocked::DuplicateMachine {
            other_site: m.site,
            since: m.written,
        })),
        ParsedManifest::Active(m) => {
            let local_seq = prev_local_parsed.as_ref().map(ParsedManifest::seq);
            let prev_seq = Some(local_seq.map_or(m.seq, |ls| ls.max(m.seq)));
            let force_push_all = prev_local_oid.as_deref() != Some(r_oid.as_str());
            Ok(Ok(Baseline {
                remote_manifest: Some(m),
                prev_local_manifest,
                lease: Some(r_oid),
                prev_seq,
                force_push_all,
                remote_oid,
                prev_local_oid,
            }))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_changes_and_kept(
    repo: &Repo,
    cfg: &Config,
    center: &mut CenterConn,
    self_machine: &str,
    local_main: &str,
    open_changes: &[Value],
    shared_main: Option<&str>,
    unshared: &[UnsharedLanding],
    prev: Option<&Manifest>,
) -> Result<(BTreeMap<String, ChangeEntry>, BTreeMap<String, KeptEntry>)> {
    let mut changes: BTreeMap<String, ChangeEntry> = BTreeMap::new();
    let mut kept: BTreeMap<String, KeptEntry> = prev.map(|m| m.kept.clone()).unwrap_or_default();

    // 1. 挑出本机开着的改动。
    for ch in open_changes {
        if !is_own_change(ch, self_machine) {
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
                landing: None,
            },
        );
        // 开着的改动如果已有进共有主干的落地，也记进 kept 保住那一版。
        if let Some(sm) = shared_main
            && let (Some(lv), Some(lm)) = (
                ch["last_landing"]["version"].as_str(),
                ch["last_landing"]["main_commit"].as_str(),
            )
            && repo.is_ancestor(lm, sm)?
        {
            kept.insert(
                cid.to_string(),
                KeptEntry {
                    commit: lv.to_string(),
                    landing: lm.to_string(),
                },
            );
        }
    }

    // 2. 本机落了地、落地提交还不在共有主干里的改动，写进 changes.<id>.landing。
    apply_unshared_landings(unshared, &mut changes, &mut kept);

    // 3. 上一份现状单里有、现在不在 changes 里的改动：如果已落地并进共有主干，挪到 kept。
    if let Some(prev_m) = prev {
        carry_landed_from_prev(
            repo,
            center,
            local_main,
            shared_main,
            prev_m,
            &mut changes,
            &mut kept,
        )?;
    }

    // 4. 清理超过 keepDays 的 kept（keepDays == 0 表示一直留）。
    prune_expired_kept(repo, cfg, shared_main, &mut kept)?;
    Ok((changes, kept))
}

fn apply_unshared_landings(
    unshared: &[UnsharedLanding],
    changes: &mut BTreeMap<String, ChangeEntry>,
    kept: &mut BTreeMap<String, KeptEntry>,
) {
    for ul in unshared {
        if let Some(entry) = changes.get_mut(&ul.change) {
            if entry.landing.is_none() {
                entry.landing = Some(ul.landing.clone());
            }
            if entry.latest.as_deref() != Some(ul.version.as_str()) {
                kept.insert(
                    ul.change.clone(),
                    KeptEntry {
                        commit: ul.version.clone(),
                        landing: ul.landing.clone(),
                    },
                );
            }
        } else {
            changes.insert(
                ul.change.clone(),
                ChangeEntry {
                    latest: Some(ul.version.clone()),
                    head: None,
                    dir: None,
                    landing: Some(ul.landing.clone()),
                },
            );
        }
    }
}

fn carry_landed_from_prev(
    repo: &Repo,
    center: &mut CenterConn,
    local_main: &str,
    shared_main: Option<&str>,
    prev_m: &Manifest,
    changes: &mut BTreeMap<String, ChangeEntry>,
    kept: &mut BTreeMap<String, KeptEntry>,
) -> Result<()> {
    let mut need_lookup: Vec<String> = Vec::new();
    for (cid, entry) in &prev_m.changes {
        if changes.contains_key(cid) {
            continue;
        }
        if let (Some(l), Some(v), Some(sm)) = (&entry.landing, &entry.latest, shared_main)
            && repo.is_ancestor(l, sm)?
        {
            kept.insert(
                cid.clone(),
                KeptEntry {
                    commit: v.clone(),
                    landing: l.clone(),
                },
            );
            continue;
        }
        need_lookup.push(cid.clone());
    }
    if need_lookup.is_empty() {
        return Ok(());
    }
    for item in center.changes_by_ids(&need_lookup, &[], true)? {
        if item["ok"] != true {
            continue;
        }
        let Some(cid) = item["id"].as_str() else {
            continue;
        };
        let (Some(lv), Some(lm)) = (
            item["last_landing"]["version"].as_str(),
            item["last_landing"]["main_commit"].as_str(),
        ) else {
            continue;
        };
        if let Some(sm) = shared_main
            && repo.is_ancestor(lm, sm)?
        {
            kept.insert(
                cid.to_string(),
                KeptEntry {
                    commit: lv.to_string(),
                    landing: lm.to_string(),
                },
            );
        } else if repo.is_ancestor(lm, local_main)? {
            changes.insert(
                cid.to_string(),
                ChangeEntry {
                    latest: Some(lv.to_string()),
                    head: None,
                    dir: None,
                    landing: Some(lm.to_string()),
                },
            );
        }
    }
    Ok(())
}

fn prune_expired_kept(
    repo: &Repo,
    cfg: &Config,
    shared_main: Option<&str>,
    kept: &mut BTreeMap<String, KeptEntry>,
) -> Result<()> {
    if cfg.keep_days == 0 {
        return Ok(());
    }
    let Some(sm) = shared_main else {
        return Ok(());
    };
    let keep_secs = i64::try_from(cfg.keep_days)
        .unwrap_or(i64::MAX)
        .saturating_mul(86_400);
    let cutoff = now().saturating_sub(keep_secs);
    let mut expired = BTreeSet::new();
    for (cid, k) in kept.iter() {
        if let Some(brought_at) = trunk::bringing_commit_time(repo, &k.landing, sm)?
            && brought_at < cutoff
        {
            expired.insert(cid.clone());
        }
    }
    for cid in expired {
        kept.remove(&cid);
    }
    Ok(())
}

/// 判断中心返回的改动是否归本机：`dir` 为空，或 `dir.machine` 为空/等于本机机器号。
pub fn is_own_change(ch: &Value, self_machine: &str) -> bool {
    match ch["dir"]["machine"].as_str() {
        None | Some("") => true,
        Some(m) => m == self_machine,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn prune_expired_kept_respects_keep_days_and_zero_forever() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-multi-kept-test-{}-{}",
            std::process::id(),
            now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run_git = |args: &[&str], envs: &[(&str, &str)]| {
            let mut cmd = Command::new(aigit_plugin_kit::platform::git_program());
            cmd.current_dir(&dir).args(args);
            for (k, v) in envs {
                cmd.env(k, v);
            }
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run_git(&["init", "-q"], &[]);
        run_git(&["config", "user.name", "t"], &[]);
        run_git(&["config", "user.email", "t@e"], &[]);
        std::fs::write(dir.join("a.txt"), "old\n").unwrap();
        run_git(&["add", "."], &[]);
        run_git(
            &["commit", "-q", "-m", "old landing"],
            &[
                ("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z"),
                ("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z"),
            ],
        );
        let old_l = run_git(&["rev-parse", "HEAD"], &[]);
        std::fs::write(dir.join("b.txt"), "new\n").unwrap();
        run_git(&["add", "."], &[]);
        run_git(&["commit", "-q", "-m", "recent landing"], &[]);
        let new_l = run_git(&["rev-parse", "HEAD"], &[]);

        let repo = Repo::discover(&dir).unwrap();
        let seed = || {
            BTreeMap::from([
                (
                    "c_old".into(),
                    KeptEntry {
                        commit: old_l.clone(),
                        landing: old_l.clone(),
                    },
                ),
                (
                    "c_new".into(),
                    KeptEntry {
                        commit: new_l.clone(),
                        landing: new_l.clone(),
                    },
                ),
            ])
        };

        // keepDays = 0：一直留，2020 年的也保留；keepDays = 14：2020 年的清掉，刚落地的保留。
        let mut kept0 = seed();
        let mut cfg = Config {
            keep_days: 0,
            ..Config::default()
        };
        prune_expired_kept(&repo, &cfg, Some(&new_l), &mut kept0).unwrap();
        assert!(kept0.contains_key("c_old") && kept0.contains_key("c_new"));

        let mut kept14 = seed();
        cfg.keep_days = 14;
        prune_expired_kept(&repo, &cfg, Some(&new_l), &mut kept14).unwrap();
        assert!(!kept14.contains_key("c_old") && kept14.contains_key("c_new"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
