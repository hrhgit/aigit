//! 有哪些机器：从本机已收下的现状单读，`status` 和 `machines` 两条命令共用。

use crate::config::Config;
use crate::manifest::{self, ParsedManifest};
use crate::{CenterConn, Repo, Result, now, refs};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// 只答有哪些机器：不读主干历史，不核对工作目录。每行和 `status` 的 `machines[]` 一样。
pub fn collect(repo: &Repo) -> Result<Value> {
    let (cfg, installed) = Config::load_with_installed(repo)?;
    let mut machines = Vec::new();
    if installed && cfg.versions {
        let info = CenterConn::new(&repo.common_dir).main_info(true)?;
        let loaded = load(repo, cfg.remote.as_deref().unwrap_or(""))?;
        // machines 的 fact_oids 可直接交插件读取。status 只查看单子，不写缓存。
        let records = loaded.ok.values().filter_map(|parsed| match parsed {
            ParsedManifest::Active(record) => Some(record.as_ref()),
            _ => None,
        });
        let mut facts = manifest::FactReader::for_manifests(repo, records.clone());
        for record in records {
            facts.restore_all(record)?;
        }
        machines = rows(
            &info.machine,
            &loaded.ok,
            &loaded.seen,
            cfg.stale_days,
            now(),
        );
    }
    Ok(json!({
        "ok": true,
        "fact_aliases": true,
        "installed": installed,
        "remote": cfg.remote,
        "versions": cfg.versions,
        "machines": machines,
    }))
}

pub(super) struct Loaded {
    pub ok: BTreeMap<String, ParsedManifest>,
    pub corrupt: Vec<(String, String)>,
    pub seen: BTreeSet<String>,
    pub format_alarms: Vec<crate::alarms::Alarm>,
}

/// 一次 `for-each-ref` + 一次 `cat-file --batch` 读完本机已收下现状单与 `seen` 机器集合。
pub(super) fn load(repo: &Repo, remote_name: &str) -> Result<Loaded> {
    let acc_prefix = refs::local_remote_machines_prefix(remote_name);
    let seen_prefix = refs::local_seen_machines_prefix(remote_name);
    let raw = repo.list_refs_many(&[&acc_prefix, &seen_prefix])?;

    let mut accepted_refs: Vec<(String, String)> = Vec::new();
    let mut seen = BTreeMap::new();
    for (refname, oid) in raw {
        if let Some(m) = refs::parse_prefixed_machine(&acc_prefix, &refname) {
            accepted_refs.push((m.to_string(), oid));
        } else if let Some(m) = refs::parse_prefixed_machine(&seen_prefix, &refname) {
            seen.insert(m.to_string(), oid);
        }
    }

    let oids: Vec<String> = accepted_refs
        .iter()
        .map(|(_, oid)| oid)
        .chain(seen.values())
        .cloned()
        .collect();
    let batch = manifest::read_commits_map(repo, &oids)?;
    let mut ok = BTreeMap::new();
    let mut corrupt = Vec::new();
    for (m, oid) in accepted_refs {
        match batch.get(&oid) {
            Some(Ok(parsed)) => {
                ok.insert(m, parsed.clone());
            }
            Some(Err(e)) => corrupt.push((m, e.message.clone())),
            None => corrupt.push((m, format!("现状单提交 {oid} 不存在"))),
        }
    }
    let mut format_alarms = Vec::new();
    for (machine, oid) in &seen {
        if let Some(Ok(ParsedManifest::UnsupportedFormat {
            format, written, ..
        })) = batch.get(oid)
            && !matches!(
                ok.get(machine),
                Some(ParsedManifest::UnsupportedFormat { .. })
            )
        {
            format_alarms.push(crate::alarms::format_alarm(machine, *format, *written));
        }
    }
    Ok(Loaded {
        ok,
        corrupt,
        seen: seen.into_keys().collect(),
        format_alarms,
    })
}

pub(super) fn rows(
    self_machine: &str,
    accepted: &BTreeMap<String, ParsedManifest>,
    seen_machines: &BTreeSet<String>,
    stale_days: u64,
    now_secs: i64,
) -> Vec<Value> {
    let stale_secs = i64::try_from(stale_days)
        .unwrap_or(i64::MAX)
        .saturating_mul(86_400);

    let mut rows: Vec<(bool, String, Value)> = Vec::new();
    for (id, parsed) in accepted {
        let is_self = id == self_machine;
        let (name, site, branch, written, seq, changes, forgotten) = match parsed {
            ParsedManifest::Active(m) => (
                m.name.as_str(),
                m.site.as_str(),
                Some(m.branch.as_str()),
                m.written,
                m.seq,
                m.changes.len(),
                false,
            ),
            ParsedManifest::Forgotten(f) => (
                f.name.as_deref().unwrap_or(""),
                "",
                None,
                f.written,
                f.seq,
                0,
                true,
            ),
            ParsedManifest::UnsupportedFormat { written, seq, .. } => {
                ("", "", None, *written, seq.unwrap_or(0), 0, false)
            }
        };
        let missing_on_remote = !is_self && !seen_machines.contains(id);
        let stale = !forgotten
            && !is_self
            && stale_days > 0
            && now_secs.saturating_sub(written) > stale_secs;
        rows.push((
            !is_self,
            id.clone(),
            json!({
                "machine": id,
                "name": name,
                "site": site,
                "branch": branch,
                "self": is_self,
                "written": written,
                "seq": seq,
                "changes": changes,
                "main": if let ParsedManifest::Active(m)=parsed {Some(&m.main)} else {None},
                "synced_shared": if let ParsedManifest::Active(m)=parsed {m.synced_shared.as_ref()} else {None},
                "drafts":matches!(parsed,ParsedManifest::Active(m) if !m.drafts_paused),
                "facts": if let ParsedManifest::Active(m)=parsed {m.facts.keys().collect::<Vec<_>>()} else {Vec::new()},
                "fact_oids": if let ParsedManifest::Active(m)=parsed {Some(&m.facts)} else {None},
                "stale": stale,
                "forgotten": forgotten,
                "missing_on_remote": missing_on_remote,
            }),
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter().map(|(_, _, v)| v).collect()
}
