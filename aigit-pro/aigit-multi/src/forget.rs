//! 注销机器：`forget` 别人和 `uninstall` 自己共用同一个 `forget_machine` 与 `forget_and_sweep_machine`。
//!
//! 顺序固定：先带条件地把现状单换成已注销的，换成了才删它名下的版本引用；没换成什么都不删。
//! `forget` 还走统一的对端拉单校验（不覆写旧单），每次（含已注销时）都做一次孤儿引用清扫。

use crate::config::Config;
use crate::manifest::{self, ForgottenManifest, Manifest, ParsedManifest};
use crate::peer_sync;
use crate::refs;
use crate::remote::{self, PushItemStatus, PushOp, RejectKind, map_push_rejection};
use crate::sweep;
use crate::{
    CenterConn, Error, Repo, Result, acquire_round_lock, change_owner, err, now, short_id,
};
use aigit_multi_kit::versions::close_changes;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// 换已注销现状单并删版本引用的结果。
#[derive(Debug, Clone)]
pub struct ForgetPushOutcome {
    pub forgotten_oid: String,
    pub deleted_refs: usize,
    pub failed_deletes: usize,
}

/// 注销一台机器的入参（供 `forget` 与 `uninstall` 共用）。
pub struct ForgetMachineTarget<'a> {
    pub remote_name: &'a str,
    pub target_id: &'a str,
    pub target_oid: &'a str,
    pub target_manifest: &'a Manifest,
    pub prev_seq: i64,
    pub now_secs: i64,
    pub timeout: Option<Duration>,
}

/// 注销并清扫一台机器后的合并计数。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ForgetSweepSummary {
    pub deleted_refs: usize,
    pub remaining_failed: usize,
}

/// 注销一台机器的唯一实现（`forget` 别人与 `uninstall` 自己共用）：
/// 1. 带条件地把现状单换成已注销的；
/// 2. 换成了再删它现状单里列出的版本引用；没换成什么都不删。
pub fn forget_machine(repo: &Repo, target: &ForgetMachineTarget<'_>) -> Result<ForgetPushOutcome> {
    let seq = manifest::next_seq(target.now_secs, Some(target.prev_seq));
    let forgotten = ForgottenManifest::new(
        target.target_id.to_string(),
        Some(target.target_manifest.name.clone()),
        target.now_secs,
        seq,
    );
    let forgotten_oid = manifest::write_forgotten_commit(repo, &forgotten)?;
    let target_ref = refs::machine_ref(target.target_id);

    // 第 1 步：只推现状单（CAS），没换成绝不删任何版本引用。
    let cas_report = remote::push(
        repo,
        target.remote_name,
        &[PushOp::ReplaceWithLease {
            commit: forgotten_oid.clone(),
            remote_ref: target_ref.clone(),
            expect_oid: Some(target.target_oid.to_string()),
        }],
        true,
        target.timeout,
    )
    .map_err(|e| e.into_error())?;

    match cas_report.status_of(&target_ref) {
        Some(PushItemStatus::Ok) => {}
        Some(PushItemStatus::Rejected {
            kind: RejectKind::StaleLease,
            ..
        }) => {
            return err(
                "changed",
                "目标机器的现状单刚才变了，请重跑一次（未删任何版本引用）",
            );
        }
        Some(PushItemStatus::Rejected { kind, summary }) => {
            return Err(
                map_push_rejection(&target_ref, *kind, summary, &cas_report.stderr).into_error(),
            );
        }
        None => {
            return err(
                "remote_error",
                format!("远端未返回现状单 {target_ref} 的注销结果"),
            );
        }
    }

    repo.update_ref(
        &refs::local_remote_machine_ref(target.remote_name, target.target_id),
        &forgotten_oid,
    )?;
    repo.update_ref(
        &refs::local_seen_machine_ref(target.remote_name, target.target_id),
        &forgotten_oid,
    )?;

    // 第 2 步：换单已成功，删除其现状单里列出的版本引用；只统计实际删成的条数。
    // 已注销现状单已写入远端；删除阶段遇远端错误不回滚，由后续 sweep / 重跑 forget 补清。
    let ver_refs: Vec<String> = target
        .target_manifest
        .desired_version_refs()
        .into_iter()
        .collect();
    let (deleted_refs, failed_deletes) =
        match remote::delete_refs(repo, target.remote_name, &ver_refs, target.timeout) {
            Ok(counts) => counts,
            Err(_) => (0, ver_refs.len()),
        };

    Ok(ForgetPushOutcome {
        forgotten_oid,
        deleted_refs,
        failed_deletes,
    })
}

/// 注销一台机器并顺带清扫其远端孤儿版本引用，合并汇总删掉与残余失败条数（`forget` 与 `uninstall` 共用）。
pub(crate) fn forget_and_sweep_machine(
    repo: &Repo,
    center: &mut CenterConn,
    self_machine: &str,
    target: &ForgetMachineTarget<'_>,
) -> Result<ForgetSweepSummary> {
    let pushed = forget_machine(repo, target)?;
    let swept = sweep::sweep_machine(
        repo,
        target.remote_name,
        center,
        self_machine,
        target.target_id,
        &BTreeSet::new(),
        target.timeout,
    )
    .map_err(|e| e.into_error())?;
    let deleted_refs = pushed.deleted_refs + swept.deleted;
    let remaining_failed = swept
        .failed
        .max(pushed.failed_deletes.saturating_sub(swept.deleted));
    Ok(ForgetSweepSummary {
        deleted_refs,
        remaining_failed,
    })
}

/// 执行 `aigit multi forget <机器>`。
pub fn run(repo: &Repo, query: &str) -> Result<(Value, String)> {
    let query = query.trim();
    if query.is_empty() {
        return err("usage", "需要指定要注销的机器号前缀或机器名");
    }
    let cfg = Config::load(repo)?;
    let remote_name = cfg.require_remote()?;
    if !cfg.versions {
        return err(
            "usage",
            "当前仓库只共用主干（aigit-multi.versions=false），没有机器现状单",
        );
    }

    let timeout = cfg.remote_timeout_duration();
    let _round_lock = acquire_round_lock(repo)?;
    let mut center = CenterConn::new(&repo.common_dir);
    let main_info = center.main_info(false)?;
    let remote_refs =
        remote::ask(repo, remote_name, &main_info.branch, timeout).map_err(|e| e.into_error())?;

    // 统一经 peer_sync 拉入 seen 并校验 seq 后才收下，绝不覆写旧单。
    let synced =
        peer_sync::sync_peers(repo, remote_name, &main_info.machine, &remote_refs, timeout)
            .map_err(|e| e.into_error())?;

    let uncached: Vec<String> = remote_refs
        .machines
        .keys()
        .filter(|m| m.as_str() != main_info.machine)
        .filter_map(|m| synced.accepted.get(m))
        .filter(|oid| !synced.parsed_cache.contains_key(*oid))
        .cloned()
        .collect();
    let extra = manifest::read_commits_map(repo, &uncached)?;

    let mut peers: BTreeMap<String, (String, ParsedManifest)> = BTreeMap::new();
    for (m, r_oid) in &remote_refs.machines {
        if m == &main_info.machine {
            continue;
        }
        if let Some(bad @ ParsedManifest::UnsupportedFormat { .. }) = synced.parsed_cache.get(r_oid)
        {
            peers.insert(m.clone(), (r_oid.clone(), bad.clone()));
            continue;
        }
        // 只用经 peer_sync 校验并收下的现状单；单个无关对端现状单损坏不阻断注销其它机器。
        let Some(use_oid) = synced.accepted.get(m) else {
            continue;
        };
        let parsed = synced
            .parsed_cache
            .get(use_oid)
            .cloned()
            .or_else(|| extra.get(use_oid).and_then(|r| r.as_ref().ok()).cloned());
        if let Some(parsed) = parsed {
            peers.insert(m.clone(), (r_oid.clone(), parsed));
        }
    }

    let self_name = cfg.effective_machine_name(&main_info.machine);
    let target_id = resolve_peer(query, &peers, &main_info.machine, &self_name)?;
    let (remote_oid, accepted_parsed) = peers.get(&target_id).expect("resolved");
    let (_, _, open_changes) = center.open_changes(&["dir"], false)?;

    forget_peer(
        repo,
        &mut center,
        &ForgetPeerCtx {
            remote_name,
            self_machine: &main_info.machine,
            target_id: &target_id,
            remote_oid,
            open_changes: &open_changes,
            timeout,
        },
        accepted_parsed,
    )
}

struct ForgetPeerCtx<'a> {
    remote_name: &'a str,
    self_machine: &'a str,
    target_id: &'a str,
    remote_oid: &'a str,
    open_changes: &'a [Value],
    timeout: Option<Duration>,
}

fn forget_peer(
    repo: &Repo,
    center: &mut CenterConn,
    ctx: &ForgetPeerCtx<'_>,
    accepted_parsed: &ParsedManifest,
) -> Result<(Value, String)> {
    let (name, already_forgotten, summary) = match accepted_parsed {
        ParsedManifest::UnsupportedFormat { format, .. } => {
            return err(
                "format",
                format!(
                    "机器 {} 的现状单格式（第 {format} 版）不受支持，无法安全注销：请各机一起升级并重新发布现状单",
                    short_id(ctx.target_id)
                ),
            );
        }
        ParsedManifest::Forgotten(f) => {
            let swept = sweep::sweep_machine(
                repo,
                ctx.remote_name,
                center,
                ctx.self_machine,
                ctx.target_id,
                &BTreeSet::new(),
                ctx.timeout,
            )
            .map_err(|e| e.into_error())?;
            (
                f.name.as_deref(),
                true,
                ForgetSweepSummary {
                    deleted_refs: swept.deleted,
                    remaining_failed: swept.failed,
                },
            )
        }
        ParsedManifest::Active(m) => {
            let remote_seq = manifest::read_commit(repo, ctx.remote_oid)
                .ok()
                .and_then(|p| p.seq());
            let prev_seq = remote_seq.map_or(m.seq, |rs| rs.max(m.seq));
            let summary = forget_and_sweep_machine(
                repo,
                center,
                ctx.self_machine,
                &ForgetMachineTarget {
                    remote_name: ctx.remote_name,
                    target_id: ctx.target_id,
                    target_oid: ctx.remote_oid,
                    target_manifest: m,
                    prev_seq,
                    now_secs: now(),
                    timeout: ctx.timeout,
                },
            )?;
            (Some(m.name.as_str()), false, summary)
        }
    };

    let closed = close_peer_open(
        repo,
        ctx.remote_name,
        center,
        ctx.self_machine,
        ctx.target_id,
        ctx.open_changes,
    )?;
    let warning = (summary.remaining_failed > 0).then(|| {
        format!(
            "仍有 {} 个远端版本引用未能删除，可重跑 aigit multi forget 补清",
            summary.remaining_failed
        )
    });
    format_forget_result(
        ctx.target_id,
        name,
        already_forgotten,
        summary.deleted_refs,
        closed,
        warning,
    )
}

fn close_peer_open(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    self_machine: &str,
    target_id: &str,
    open_changes: &[Value],
) -> Result<usize> {
    let staging = repo.list_refs(&refs::local_remote_versions_prefix(remote_name))?;
    let targets: Vec<(String, &'static str)> = open_changes
        .iter()
        .filter(|ch| change_owner(ch, self_machine) == target_id)
        .filter_map(|ch| ch["id"].as_str().map(|id| (id.to_string(), "closed")))
        .collect();
    let res = close_changes(repo, remote_name, center, &targets, &staging)?;
    if let Some(first_err) = res.errors.into_iter().next() {
        return err("aigit", first_err);
    }
    Ok(res.closed.len())
}

fn format_forget_result(
    target_id: &str,
    name: Option<&str>,
    already_forgotten: bool,
    deleted_refs: usize,
    closed_changes: usize,
    warning: Option<String>,
) -> Result<(Value, String)> {
    let out = json!({
        "ok": true,
        "machine": target_id,
        "name": name,
        "already_forgotten": already_forgotten,
        "deleted_refs": deleted_refs,
        "closed_changes": closed_changes,
        "warning": warning,
    });
    let label = match name {
        Some(n) if !n.is_empty() => format!("{n}（{}）", short_id(target_id)),
        _ => short_id(target_id).to_string(),
    };
    let mut text = if already_forgotten {
        format!(
            "aigit-multi：机器 {label} 已经是已注销状态（补清 {deleted_refs} 个远端版本引用，本机关掉 {closed_changes} 个改动）"
        )
    } else {
        format!(
            "aigit-multi：已注销机器 {label}，删掉 {deleted_refs} 个远端版本引用，本机关掉 {closed_changes} 个改动"
        )
    };
    if let Some(w) = &warning {
        text.push_str(&format!("\n提示：{w}"));
    }
    Ok((out, text))
}

fn resolve_peer(
    query: &str,
    peers: &BTreeMap<String, (String, ParsedManifest)>,
    self_machine: &str,
    self_name: &str,
) -> Result<String> {
    if query == self_machine {
        return err(
            "usage",
            "不能用 forget 注销本机；要退出多机同步请运行 aigit multi uninstall",
        );
    }
    if peers.contains_key(query) {
        return Ok(query.to_string());
    }
    let mut matches: Vec<(String, Option<&str>, &str)> = Vec::new();
    for (id, (_, parsed)) in peers {
        let (name, site) = match parsed {
            ParsedManifest::Active(m) => (Some(m.name.as_str()), m.site.as_str()),
            ParsedManifest::Forgotten(f) => (f.name.as_deref(), ""),
            ParsedManifest::UnsupportedFormat { .. } => (None, ""),
        };
        let name_hit = name.is_some_and(|n| !n.is_empty() && n == query);
        if id.starts_with(query) || name_hit {
            matches.push((id.clone(), name, site));
        }
    }
    match matches.len() {
        0 => {
            if self_machine.starts_with(query) || self_name == query {
                return err(
                    "usage",
                    "不能用 forget 注销本机；要退出多机同步请运行 aigit multi uninstall",
                );
            }
            Err(Error::new(
                "not_found",
                format!("远端找不到机器 `{query}`（可运行 aigit multi status 查看机器列表）"),
            ))
        }
        1 => Ok(matches.remove(0).0),
        _ => {
            let list: Vec<String> = matches
                .iter()
                .map(|(id, name, site)| match (name, *site) {
                    (Some(n), s) if !s.is_empty() => format!("{id}（{n}，{s}）"),
                    (Some(n), _) => format!("{id}（{n}）"),
                    (None, _) => id.clone(),
                })
                .collect();
            Err(Error::new(
                "ambiguous",
                format!(
                    "`{query}` 匹配到不止一台机器，请给出更长的机器号前缀：\n  {}",
                    list.join("\n  ")
                ),
            ))
        }
    }
}
