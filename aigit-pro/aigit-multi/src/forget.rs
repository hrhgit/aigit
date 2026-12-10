//! `aigit multi forget <机器>`：注销一台不再来的机器，换掉它的现状单、删掉它的版本引用并关闭本机它的改动。

use crate::config::Config;
use crate::manifest::{self, ForgottenManifest, ParsedManifest};
use crate::remote::{self, FetchSpec, PushItemStatus, PushOp, RejectKind};
use crate::theirs;
use crate::{CenterConn, Error, Repo, Result, err, now, short_id};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// 注销一台远端机器（`<query>` 可以是机器号、机器号前缀或机器名；匹配不止一台时报错列出）。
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

    let mut center = CenterConn::new(&repo.common_dir);
    let main_info = center.main_info(false)?;

    let remote_refs =
        remote::ask(repo, remote_name, &main_info.branch).map_err(|e| e.into_error())?;

    // 把远端所有还缺或已更新的现状单拉下来，以便按名字和机器号前缀匹配。
    let mut specs = Vec::new();
    for (m, r_oid) in &remote_refs.machines {
        let local_copy = remote::local_remote_machine_ref(remote_name, m);
        if repo.read_ref(&local_copy)?.as_deref() != Some(r_oid.as_str()) {
            specs.push(FetchSpec {
                remote_ref: remote::machine_ref(m),
                local_ref: local_copy,
            });
        }
    }
    remote::fetch(repo, remote_name, &specs).map_err(|e| e.into_error())?;

    let mut manifests: BTreeMap<String, (String, ParsedManifest)> = BTreeMap::new();
    for (m, r_oid) in &remote_refs.machines {
        let local_copy = remote::local_remote_machine_ref(remote_name, m);
        if let Some((_, parsed)) = manifest::read_ref(repo, &local_copy)? {
            manifests.insert(m.clone(), (r_oid.clone(), parsed));
        }
    }

    let target_id = resolve_machine(query, &manifests)?;
    if target_id == main_info.machine {
        return err(
            "usage",
            "不能用 forget 注销本机；要退出多机同步请运行 aigit multi uninstall",
        );
    }

    let (target_oid, target_parsed) = manifests.get(&target_id).expect("resolved");
    let (_, _, open_changes) = center.open_changes(&["dir"], false)?;
    forget_target(
        repo,
        remote_name,
        &mut center,
        &target_id,
        target_oid,
        target_parsed,
        &open_changes,
    )
}

fn forget_target(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    target_id: &str,
    target_oid: &str,
    target_parsed: &ParsedManifest,
    open_changes: &[Value],
) -> Result<(Value, String)> {
    match target_parsed {
        ParsedManifest::Forgotten(_) => {
            let closed =
                theirs::close_machine_changes(repo, remote_name, center, target_id, open_changes)?;
            let out = json!({
                "ok": true,
                "machine": target_id,
                "already_forgotten": true,
                "deleted_refs": 0,
                "closed_changes": closed.len(),
            });
            let text = format!(
                "aigit-multi：机器 {} 已经是已注销状态（本机关掉 {} 个改动）",
                short_id(target_id),
                closed.len()
            );
            Ok((out, text))
        }
        ParsedManifest::UnsupportedFormat { format, .. } => err(
            "format",
            format!(
                "机器 {} 的现状单格式（第 {format} 版）比本机认得的新，无法安全注销：请先升级 aigit-multi",
                short_id(target_id)
            ),
        ),
        ParsedManifest::Active(m) => {
            let forgotten =
                ForgottenManifest::new(target_id.to_string(), now(), m.seq.saturating_add(1));
            let forgotten_oid = manifest::write_forgotten_commit(repo, &forgotten)?;
            let target_ref = remote::machine_ref(target_id);
            let mut ops = vec![PushOp::ReplaceWithLease {
                commit: forgotten_oid.clone(),
                remote_ref: target_ref.clone(),
                expect_oid: Some(target_oid.to_string()),
            }];
            let ver_refs = m.desired_version_refs();
            for vref in &ver_refs {
                ops.push(PushOp::Delete {
                    remote_ref: vref.clone(),
                });
            }

            let report = remote::push(repo, remote_name, &ops).map_err(|e| e.into_error())?;
            if let Some(st) = report.status_of(&target_ref)
                && !st.is_ok()
            {
                return match st {
                    PushItemStatus::Rejected {
                        kind: RejectKind::StaleLease,
                        ..
                    } => err(
                        "changed",
                        "目标机器的现状单刚才变了，请重跑一次 aigit multi forget",
                    ),
                    PushItemStatus::Rejected {
                        kind: RejectKind::RemoteRejected,
                        summary,
                    } => err(
                        "refs_refused",
                        format!("远端拒绝写入已注销现状单：{summary}"),
                    ),
                    PushItemStatus::Rejected { summary, .. } => {
                        err("remote", format!("写入已注销现状单失败：{summary}"))
                    }
                    PushItemStatus::Ok => unreachable!(),
                };
            }

            let local_copy = remote::local_remote_machine_ref(remote_name, target_id);
            let _ = repo.update_ref(&local_copy, &forgotten_oid);

            let closed =
                theirs::close_machine_changes(repo, remote_name, center, target_id, open_changes)?;

            let out = json!({
                "ok": true,
                "machine": target_id,
                "name": m.name,
                "already_forgotten": false,
                "deleted_refs": ver_refs.len(),
                "closed_changes": closed.len(),
            });
            let text = format!(
                "aigit-multi：已注销机器 {}（{}），删掉 {} 个远端版本引用，本机关掉 {} 个改动",
                m.name,
                short_id(target_id),
                ver_refs.len(),
                closed.len()
            );
            Ok((out, text))
        }
    }
}

fn resolve_machine(
    query: &str,
    manifests: &BTreeMap<String, (String, ParsedManifest)>,
) -> Result<String> {
    if manifests.contains_key(query) {
        return Ok(query.to_string());
    }
    let mut matches: Vec<(String, String, String)> = Vec::new();
    for (id, (_, parsed)) in manifests {
        let (name, site) = match parsed {
            ParsedManifest::Active(m) => (m.name.as_str(), m.site.as_str()),
            ParsedManifest::Forgotten(_) => ("<已注销>", ""),
            ParsedManifest::UnsupportedFormat { .. } => ("<未知格式>", ""),
        };
        if id.starts_with(query) || (!name.is_empty() && name == query) {
            matches.push((id.clone(), name.to_string(), site.to_string()));
        }
    }
    match matches.len() {
        0 => Err(Error::new(
            "not_found",
            format!("远端找不到机器 `{query}`（可运行 aigit multi status 查看机器列表）"),
        )),
        1 => Ok(matches.remove(0).0),
        _ => {
            let list: Vec<String> = matches
                .iter()
                .map(|(id, name, site)| {
                    if site.is_empty() {
                        format!("{id}（{name}）")
                    } else {
                        format!("{id}（{name}，{site}）")
                    }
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
