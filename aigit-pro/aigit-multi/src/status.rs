//! `aigit multi status`：严格只读，不碰远端、不建目录、不建锁、不写文件；
//! 判断中心是否存在只经 `main` 请求（不探 `state.db`）；机器列表、等主干、本机已关与警报全部现算。

pub use crate::status_render::render;

use crate::alarms::{self, UnsharedInfo};
use crate::config::Config;
use crate::landed;
use crate::manifest::{self, ParsedManifest};
use crate::recent_yields;
use crate::refs;
use crate::state::{LastRound, State};
use crate::theirs;
use crate::trunk::{self, Relation};
use crate::trunk_segment;
use crate::{CenterConn, MainInfo, Repo, Result, now};
use aigit_plugin_kit::fsutil;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// 收集只读状态（JSON 格式；不含 `summary`，警报统一 `kind`/`text`/`since`）。
pub fn collect(repo: &Repo) -> Result<Value> {
    let (cfg, installed) = Config::load_with_installed(repo)?;
    let now_secs = now();
    let running = fsutil::probe_lock_busy(&repo.daemon_lock_path())?;
    if !installed {
        let round_busy = fsutil::probe_lock_busy(&repo.round_lock_path())?;
        let state = State::read(&repo.state_path())?;
        return collect_uninstalled(repo, &cfg, running, round_busy, state.as_ref(), now_secs);
    }
    collect_installed(repo, &cfg, running, now_secs)
}

fn collect_uninstalled(
    repo: &Repo,
    cfg: &Config,
    running: bool,
    round_busy: bool,
    state: Option<&State>,
    now_secs: i64,
) -> Result<Value> {
    let mut center = CenterConn::new(&repo.common_dir);
    let trunk_val = match center.main_info(true) {
        Ok(info) => Some(json!({
            "local": info.main,
            "shared": Value::Null,
            "synced_shared": Value::Null,
            "relation": Relation::None.as_str(),
            "unshared_landings": 0,
            "pending_yield_rollbacks": [],
        })),
        Err(e) if e.code == "not_initialized" => None,
        Err(e) => return Err(e),
    };
    let last_round = cfg
        .remote
        .as_deref()
        .and_then(|r| state_last_round_for(state, r));
    let offline_since = cfg
        .remote
        .as_deref()
        .and_then(|r| state_offline_for(state, r));
    let (version, daemon_version, daemon_outdated) = daemon_version_fields(running, state);
    Ok(json!({
        "ok": true,
        "installed": false,
        "paused": cfg.paused,
        "remote": cfg.remote,
        "versions": cfg.versions,
        "running": running,
        "version": version,
        "daemon_version": daemon_version,
        "daemon_outdated": daemon_outdated,
        "last_round": last_round.map(last_round_json),
        "current_round": current_round_json(state, round_busy, cfg.remote_timeout, now_secs),
        "offline_since": offline_since,
        "trunk": trunk_val,
        "machines": [],
        "waiting": [],
        "closed_here": [],
        "recent_yields": [],
        "alarms": [],
        "held": [],
    }))
}

struct VersionsView {
    accepted: BTreeMap<String, ParsedManifest>,
    corrupt_accepted: Vec<(String, String)>,
    seen_machines: BTreeSet<String>,
    machines: Vec<Value>,
    waiting: Vec<Value>,
    closed_here: Vec<Value>,
}

struct ConsistentSnapshot {
    main_info: MainInfo,
    shared_main: Option<String>,
    view: VersionsView,
    state: Option<State>,
    round_busy: bool,
}

fn state_round_key(st: Option<&State>) -> (Option<i64>, Option<u64>, Option<i64>) {
    let lr = st.and_then(|s| s.last_round.as_ref());
    (
        lr.map(|r| r.at),
        lr.map(|r| r.ms),
        st.and_then(|s| s.round_started_at),
    )
}

/// 在不拿 `round.lock` 的前提下读取一份前后自洽的只读快照：
/// 空闲时读前读后 `state.json` 发生变化则重读一次；若一轮正在进行中，由上层改用上一轮写完时的主干快照并标进行中。
fn read_consistent_snapshot(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    center: &mut CenterConn,
    now_secs: i64,
) -> Result<ConsistentSnapshot> {
    for attempt in 0..2 {
        let busy_before = fsutil::probe_lock_busy(&repo.round_lock_path())?;
        let state_before = State::read(&repo.state_path())?;
        let main_info = center.main_info(true)?;
        let shared_ref = refs::local_shared_main_ref(remote_name, &main_info.branch);
        let shared_main = repo.read_ref(&shared_ref)?;
        let view = collect_versions_view(repo, cfg, remote_name, center, &main_info, now_secs)?;
        let busy_after = fsutil::probe_lock_busy(&repo.round_lock_path())?;
        let state_after = State::read(&repo.state_path())?;

        let round_busy = busy_before || busy_after;
        let state_changed =
            state_round_key(state_before.as_ref()) != state_round_key(state_after.as_ref());
        if round_busy || !state_changed || attempt == 1 {
            return Ok(ConsistentSnapshot {
                main_info,
                shared_main,
                view,
                state: state_after,
                round_busy,
            });
        }
    }
    unreachable!("loop always returns on attempt 1")
}

fn collect_installed(repo: &Repo, cfg: &Config, running: bool, now_secs: i64) -> Result<Value> {
    let remote_name = cfg.remote.as_deref().unwrap_or("");
    let mut center = CenterConn::new(&repo.common_dir);
    let self_site = repo.site();

    let snap = read_consistent_snapshot(repo, cfg, remote_name, &mut center, now_secs)?;
    let state = snap.state.as_ref();
    let round_busy = snap.round_busy;
    let main_info = &snap.main_info;
    let view = &snap.view;

    let last_round = state_last_round_for(state, remote_name);
    let (shared_main, synced_shared) =
        resolve_trunk_snapshot(repo, remote_name, &snap, last_round)?;
    let rel = trunk::relation(repo, &main_info.main, shared_main.as_deref())?;
    let landed_calc = landed::compute(
        repo,
        &mut center,
        &main_info.machine,
        &main_info.main,
        shared_main.as_deref(),
        cfg.keep_days,
        now_secs,
        true,
    )?;
    let pending_yield = if main_info.wanted > 0 {
        trunk_segment::pending_yield_rollbacks(&mut center, &main_info.machine, true)?
    } else {
        Vec::new()
    };
    let pending_yield_json: Vec<Value> = pending_yield
        .iter()
        .map(trunk_segment::PendingYieldRollback::to_json)
        .collect();
    let recent_yield_list = recent_yields::collect(
        repo,
        &mut center,
        &main_info.machine,
        &main_info.main,
        now_secs,
        true,
    )?;
    let recent_yields_json: Vec<Value> = recent_yield_list
        .iter()
        .map(recent_yields::RecentYield::to_json)
        .collect();

    let alarm_list = alarms::compute(
        remote_name,
        cfg.versions,
        running,
        cfg.paused,
        &main_info.branch,
        &main_info.machine,
        &self_site,
        &main_info.merge_rules,
        &view.accepted,
        &view.corrupt_accepted,
        &view.seen_machines,
        state,
        UnsharedInfo {
            count: landed_calc.unshared_count,
            oldest_at: landed_calc.oldest_unshared_at,
            alarm_after: cfg.alarm_after,
        },
        now_secs,
    );
    let alarms_json: Vec<Value> = alarm_list.iter().map(alarms::Alarm::to_json).collect();

    let (version, daemon_version, daemon_outdated) = daemon_version_fields(running, state);
    Ok(json!({
        "ok": true,
        "installed": true,
        "paused": cfg.paused,
        "remote": remote_name,
        "versions": cfg.versions,
        "running": running,
        "version": version,
        "daemon_version": daemon_version,
        "daemon_outdated": daemon_outdated,
        "last_round": last_round.map(last_round_json),
        "current_round": current_round_json(state, round_busy, cfg.remote_timeout, now_secs),
        "offline_since": state_offline_for(state, remote_name),
        "trunk": {
            "local": main_info.main,
            "shared": shared_main,
            "synced_shared": synced_shared,
            "relation": rel.as_str(),
            "unshared_landings": landed_calc.unshared_count,
            "pending_yield_rollbacks": pending_yield_json,
        },
        "machines": view.machines,
        "waiting": view.waiting,
        "closed_here": view.closed_here,
        "recent_yields": recent_yields_json,
        "alarms": alarms_json,
        "held": [],
    }))
}

/// 一轮进行中时，“上一轮 / 共有 / 上次合上”统一取上一轮写完时落盘的那份快照，避免一屏内字段打架。
fn resolve_trunk_snapshot(
    repo: &Repo,
    remote_name: &str,
    snap: &ConsistentSnapshot,
    last_round: Option<&LastRound>,
) -> Result<(Option<String>, Option<String>)> {
    let state = snap.state.as_ref();
    let use_last = snap.round_busy
        && last_round.is_some_and(|lr| lr.shared_main.is_some() || lr.synced_shared.is_some());
    if use_last {
        let shared = last_round.and_then(|lr| lr.shared_main.clone());
        let synced = last_round
            .and_then(|lr| lr.synced_shared.clone())
            .or_else(|| state.and_then(|s| s.synced_shared_for(remote_name).map(str::to_string)));
        return Ok((shared, synced));
    }
    let self_manifest = snap
        .view
        .accepted
        .get(&snap.main_info.machine)
        .and_then(|p| match p {
            ParsedManifest::Active(m) => Some(m),
            _ => None,
        });
    let synced = trunk::resolve_synced_shared(
        repo,
        remote_name,
        state,
        self_manifest,
        &snap.main_info.main,
        snap.shared_main.as_deref(),
    )?;
    Ok((snap.shared_main.clone(), synced))
}

fn collect_versions_view(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    center: &mut CenterConn,
    main_info: &MainInfo,
    now_secs: i64,
) -> Result<VersionsView> {
    if !cfg.versions {
        return Ok(VersionsView {
            accepted: BTreeMap::new(),
            corrupt_accepted: Vec::new(),
            seen_machines: BTreeSet::new(),
            machines: Vec::new(),
            waiting: Vec::new(),
            closed_here: Vec::new(),
        });
    }
    let loaded = load_accepted_manifests(repo, remote_name)?;
    let (accepted, corrupt_accepted) = (loaded.ok, loaded.corrupt);
    let seen_machines = load_seen_machines(repo, remote_name)?;
    let machines = build_machines_json(
        &main_info.machine,
        &accepted,
        &seen_machines,
        cfg.stale_days,
        now_secs,
    );
    let (waiting, closed_here) = compute_waiting_and_closed_here(
        repo,
        remote_name,
        center,
        &main_info.machine,
        &main_info.main,
        &accepted,
    )?;
    Ok(VersionsView {
        accepted,
        corrupt_accepted,
        seen_machines,
        machines,
        waiting,
        closed_here,
    })
}

struct LoadedManifests {
    ok: BTreeMap<String, ParsedManifest>,
    corrupt: Vec<(String, String)>,
}

fn load_accepted_manifests(repo: &Repo, remote_name: &str) -> Result<LoadedManifests> {
    let prefix = refs::local_remote_machines_prefix(remote_name);
    let list = repo.list_refs(&prefix)?;
    let mut ok = BTreeMap::new();
    let mut corrupt = Vec::new();
    for (refname, oid) in list {
        if let Some(m) = refs::parse_prefixed_machine(&prefix, &refname) {
            match manifest::read_commit(repo, &oid) {
                Ok(parsed) => {
                    ok.insert(m.to_string(), parsed);
                }
                Err(e) => corrupt.push((m.to_string(), e.message)),
            }
        }
    }
    Ok(LoadedManifests { ok, corrupt })
}

fn load_seen_machines(repo: &Repo, remote_name: &str) -> Result<BTreeSet<String>> {
    let prefix = refs::local_seen_machines_prefix(remote_name);
    let list = repo.list_refs(&prefix)?;
    let mut out = BTreeSet::new();
    for refname in list.keys() {
        if let Some(m) = refs::parse_prefixed_machine(&prefix, refname) {
            out.insert(m.to_string());
        }
    }
    Ok(out)
}

fn build_machines_json(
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
                m.branch.as_deref(),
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
                "stale": stale,
                "forgotten": forgotten,
                "missing_on_remote": missing_on_remote,
            }),
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter().map(|(_, _, v)| v).collect()
}

fn compute_waiting_and_closed_here(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    self_machine: &str,
    local_main: &str,
    accepted: &BTreeMap<String, ParsedManifest>,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let (_, _, open_changes) = center.open_changes(&[], true)?;
    let mut open_latest: BTreeMap<String, Option<String>> = BTreeMap::new();
    for ch in &open_changes {
        if let Some(id) = ch["id"].as_str() {
            open_latest.insert(
                id.to_string(),
                ch["latest"]["commit"].as_str().map(str::to_string),
            );
        }
    }

    let mut candidate_closed: Vec<String> = Vec::new();
    for (mid, parsed) in accepted {
        if mid == self_machine {
            continue;
        }
        let ParsedManifest::Active(m) = parsed else {
            continue;
        };
        for (cid, entry) in &m.changes {
            if entry.latest.is_some() && !open_latest.contains_key(cid) {
                candidate_closed.push(cid.clone());
            }
        }
    }
    let closed_set = theirs::find_closed_locally(center, &candidate_closed, true)?;

    let mut waiting = Vec::new();
    let mut closed_here = Vec::new();
    for (mid, parsed) in accepted {
        if mid == self_machine {
            continue;
        }
        let ParsedManifest::Active(m) = parsed else {
            continue;
        };
        for (cid, entry) in &m.changes {
            let Some(commit) = &entry.latest else {
                continue;
            };
            if closed_set.contains(cid) {
                closed_here.push(json!({"change": cid, "machine": mid}));
                continue;
            }
            if open_latest.get(cid).and_then(|v| v.as_deref()) == Some(commit.as_str()) {
                continue;
            }
            let st_ref = refs::local_remote_version_ref(remote_name, cid, commit);
            let exists = repo.read_ref(&st_ref)?.is_some() || repo.has_commit(commit)?;
            if !exists {
                continue;
            }
            let parents = repo.commit_parents(commit)?;
            if parents.len() == 1 {
                let base_in_main =
                    repo.has_commit(&parents[0])? && repo.is_ancestor(&parents[0], local_main)?;
                if !base_in_main {
                    waiting.push(json!({
                        "change": cid,
                        "machine": mid,
                        "commit": commit,
                        "base": parents[0],
                    }));
                }
            }
        }
    }

    Ok((waiting, closed_here))
}

fn state_last_round_for<'a>(state: Option<&'a State>, remote: &str) -> Option<&'a LastRound> {
    let lr = state?.last_round.as_ref()?;
    (lr.remote == remote).then_some(lr)
}

fn state_offline_for(state: Option<&State>, remote: &str) -> Option<i64> {
    let st = state?;
    let lr = st.last_round.as_ref()?;
    (lr.remote == remote).then_some(st.offline_since).flatten()
}

fn last_round_json(lr: &LastRound) -> Value {
    json!({
        "at": lr.at,
        "ms": lr.ms,
        "ok": lr.ok,
        "error_code": lr.error_code,
        "error": lr.error,
    })
}

fn daemon_version_fields(running: bool, state: Option<&State>) -> (String, Option<String>, bool) {
    let current = crate::current_version();
    let daemon = running
        .then(|| state.and_then(|s| s.daemon_version.clone()))
        .flatten();
    let outdated = daemon.as_deref().is_some_and(|v| v != current);
    (current, daemon, outdated)
}

fn current_round_json(
    state: Option<&State>,
    round_busy: bool,
    remote_timeout: u64,
    now_secs: i64,
) -> Value {
    if !round_busy {
        return Value::Null;
    }
    let started_at = state.and_then(|s| s.round_started_at).unwrap_or(now_secs);
    let elapsed_secs = u64::try_from(now_secs.saturating_sub(started_at).max(0)).unwrap_or(0);
    let stuck = remote_timeout > 0 && elapsed_secs > remote_timeout;
    json!({
        "started_at": started_at,
        "elapsed_secs": elapsed_secs,
        "timeout_secs": remote_timeout,
        "stuck": stuck,
    })
}
