//! `aigit multi status`：严格只读，不碰远端、不建目录、不建锁、不写文件；
//! 判断中心是否存在只经 `main` 请求（不探 `state.db`）；机器列表、等主干、本机已关与警报全部现算。

pub use crate::status_render::{render, render_machines};

use crate::alarms::{self, AlarmInput, UnsharedInfo};
use crate::config::Config;
use crate::landed::{self, LandedQuery};
use crate::manifest::ParsedManifest;
use crate::recent_yields;
use crate::refs;
use crate::state::{LastRound, State};
use crate::trunk::{self, Relation};
use crate::trunk_segment;
use crate::{CenterConn, MainInfo, Repo, Result, now};
use aigit_multi_kit::versions::find_closed_locally;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod local_record;
mod machines;

pub use machines::collect as machines;

/// 收集只读状态（JSON 格式；不含 `summary`，警报统一 `kind`/`text`/`since`）。
/// `local_record` 要核对各工作目录里的真实文件，比其余部分都慢，`with_record` 才算。
pub fn collect(repo: &Repo, start: &Path, with_record: bool) -> Result<Value> {
    let (cfg, installed) = Config::load_with_installed(repo)?;
    let now_secs = now();
    let running = repo.is_daemon_running()?;
    let mut report = if !installed {
        let round_busy = repo.is_round_running()?;
        let state = State::read(&repo.state_path())?;
        collect_uninstalled(repo, &cfg, running, round_busy, state.as_ref(), now_secs)?
    } else {
        collect_installed(repo, &cfg, running, now_secs)?
    };
    if with_record
        && report["trunk"].is_object()
        && let Some(record) = local_record::collect(start)
    {
        report["local_record"] = record;
    }
    Ok(report)
}

fn collect_uninstalled(
    repo: &Repo,
    cfg: &Config,
    running: bool,
    round_busy: bool,
    state: Option<&State>,
    now_secs: i64,
) -> Result<Value> {
    let mut center = CenterConn::new_no_runner(&repo.common_dir);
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
        .and_then(|r| state.and_then(|s| s.last_round_for(r)));
    let offline_since = cfg
        .remote
        .as_deref()
        .and_then(|r| state.and_then(|s| s.offline_since_for(r)));
    let (version, daemon_version, daemon_outdated, daemon_verified) =
        daemon_version_fields(running, state);
    Ok(json!({
        "ok": true,
        "fact_aliases": true,
        "installed": false,
        "paused": cfg.paused,
        "remote": cfg.remote,
        "sources": {},
        "check":Value::Null,
        "drafts": cfg.versions && cfg.drafts.is_some(),
        "notification": "poll",
        "subscriptions": {},
        "versions": cfg.versions,
        "running": running,
        "version": version,
        "daemon_version": daemon_version,
        "daemon_outdated": daemon_outdated,
        "daemon_verified": daemon_verified,
        "pid": state.filter(|_| running).and_then(|s| s.daemon_pid),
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
    format_alarms: Vec<alarms::Alarm>,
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
        let busy_before = repo.is_round_running()?;
        let state_before = State::read(&repo.state_path())?;
        let main_info = center.main_info(true)?;
        let shared_ref = refs::local_shared_main_ref(remote_name, &main_info.branch);
        let shared_main = repo.read_ref(&shared_ref)?;
        let view = collect_versions_view(repo, cfg, remote_name, center, &main_info, now_secs)?;
        let busy_after = repo.is_round_running()?;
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
    let mut center = CenterConn::new_no_runner(&repo.common_dir);
    let self_site = repo.site();

    let snap = read_consistent_snapshot(repo, cfg, remote_name, &mut center, now_secs)?;
    let state = snap.state.as_ref();
    let (notification, subscriptions) = crate::notify::report(cfg, running, state);
    let main_info = &snap.main_info;
    let view = &snap.view;
    let last_round = state.and_then(|s| s.last_round_for(remote_name));

    let (trunk_json, unshared, remote_rewritten) = build_trunk_json(
        repo,
        cfg,
        remote_name,
        &mut center,
        &snap,
        last_round,
        now_secs,
    )?;
    let recent_yields_json: Vec<Value> = recent_yields::collect(
        repo,
        &mut center,
        &main_info.machine,
        &main_info.main,
        now_secs,
        true,
    )?
    .iter()
    .map(recent_yields::RecentYield::to_json)
    .collect();

    let check = state
        .and_then(|s| s.check.as_ref())
        .filter(|c| c.remote == remote_name && cfg.check.as_deref() == Some(c.provider.as_str()));
    let alarms_json: Vec<Value> = alarms::compute(&AlarmInput {
        remote: remote_name,
        versions: cfg.versions,
        check,
        running,
        paused: cfg.paused,
        local_branch: &main_info.branch,
        self_machine: &main_info.machine,
        self_site: &self_site,
        local_merge_rules: &main_info.merge_rules,
        accepted_manifests: &view.accepted,
        corrupt_accepted: &view.corrupt_accepted,
        seen_machines: &view.seen_machines,
        quiet_machines: &alarms::quiet_machines(&view.machines),
        state,
        unshared,
        remote_rewritten: remote_rewritten.as_deref(),
        now_secs,
    })
    .iter()
    .chain(&view.format_alarms)
    .map(alarms::Alarm::to_json)
    .collect();

    let (version, daemon_version, daemon_outdated, daemon_verified) =
        daemon_version_fields(running, state);
    Ok(json!({
        "ok": true,
        "fact_aliases": true,
        "installed": true,
        "paused": cfg.paused,
        "remote": remote_name,
        "notification": notification,
        "subscriptions": subscriptions,
        "drafts": cfg.versions && cfg.drafts.is_some(),
        "check": check,
        "sources": state.map(|s| &s.sources).cloned().unwrap_or_default(),
        "versions": cfg.versions,
        "running": running,
        "version": version,
        "daemon_version": daemon_version,
        "daemon_outdated": daemon_outdated,
        "daemon_verified": daemon_verified,
        "pid": state.filter(|_| running).and_then(|s| s.daemon_pid),
        "last_round": last_round.map(last_round_json),
        "current_round": current_round_json(state, snap.round_busy, cfg.remote_timeout, now_secs),
        "offline_since": state.and_then(|s| s.offline_since_for(remote_name)),
        "trunk": trunk_json,
        "machines": view.machines,
        "waiting": view.waiting,
        "closed_here": view.closed_here,
        "recent_yields": recent_yields_json,
        "alarms": alarms_json,
        "held": [],
    }))
}

fn build_trunk_json(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    center: &mut CenterConn,
    snap: &ConsistentSnapshot,
    last_round: Option<&LastRound>,
    now_secs: i64,
) -> Result<(Value, UnsharedInfo, Option<String>)> {
    let main_info = &snap.main_info;
    let self_manifest = snap
        .view
        .accepted
        .get(&snap.main_info.machine)
        .and_then(|p| match p {
            ParsedManifest::Active(m) => Some(m.as_ref()),
            _ => None,
        });
    let trunk_snapshot = trunk::resolve_trunk_snapshot(
        repo,
        &trunk::TrunkSnapshotInput {
            remote_name,
            local_main: &main_info.main,
            shared_main: snap.shared_main.as_deref(),
            state: snap.state.as_ref(),
            self_manifest,
            last_round,
            round_busy: snap.round_busy,
        },
    )?;
    let shared_main = trunk_snapshot.shared_main;
    let synced_shared = trunk_snapshot.synced_shared;
    let rel = trunk::relation(repo, &main_info.main, shared_main.as_deref())?;
    let remote_rewritten = trunk::check_remote_rewritten(
        repo,
        &main_info.main,
        shared_main.as_deref(),
        synced_shared.as_deref(),
        Some(rel),
    )?;
    let landed_calc = match rel {
        // Both relationships put the whole local trunk on the shared trunk.
        trunk::Relation::Same | trunk::Relation::Behind => landed::LandedCalc::default(),
        _ => landed::compute(
            repo,
            center,
            &LandedQuery {
                self_machine: &main_info.machine,
                local_main: &main_info.main,
                shared_main: shared_main.as_deref(),
                keep_days: cfg.keep_days,
                now_secs,
                on_disk: true,
            },
        )?,
    };
    let pending_yield_json: Vec<Value> = if main_info.wanted > 0 {
        trunk_segment::pending_yield_rollbacks(center, &main_info.machine, true)?
            .iter()
            .map(trunk_segment::PendingYieldRollback::to_json)
            .collect()
    } else {
        Vec::new()
    };
    let trunk_json = json!({
        "local": main_info.main,
        "shared": shared_main,
        "synced_shared": synced_shared,
        "relation": rel.as_str(),
        "unshared_landings": landed_calc.unshared_count,
        "pending_yield_rollbacks": pending_yield_json,
    });
    let unshared = UnsharedInfo {
        count: landed_calc.unshared_count,
        oldest_at: landed_calc.oldest_unshared_at,
        alarm_after: cfg.alarm_after,
    };
    Ok((trunk_json, unshared, remote_rewritten))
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
            format_alarms: Vec::new(),
            seen_machines: BTreeSet::new(),
            machines: Vec::new(),
            waiting: Vec::new(),
            closed_here: Vec::new(),
        });
    }
    let loaded = machines::load(repo, remote_name)?;
    let (accepted, corrupt_accepted, seen_machines) = (loaded.ok, loaded.corrupt, loaded.seen);
    let machines = machines::rows(
        &main_info.machine,
        &accepted,
        &seen_machines,
        cfg.stale_days,
        now_secs,
    );
    let (waiting, closed_here) = if cfg.drafts.is_some() {
        compute_waiting_and_closed_here(
            repo,
            remote_name,
            center,
            &main_info.machine,
            &main_info.main,
            &accepted,
        )?
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(VersionsView {
        accepted,
        corrupt_accepted,
        format_alarms: loaded.format_alarms,
        seen_machines,
        machines,
        waiting,
        closed_here,
    })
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
    let closed_set = find_closed_locally(center, &candidate_closed, true)?;

    let mut candidates = Vec::new();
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
            candidates.push((mid, cid, commit));
        }
    }
    let full_id = |oid: &str| {
        matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    let specs: Vec<_> = candidates
        .iter()
        .map(|(_, _, oid)| oid.as_str())
        .filter(|oid| full_id(oid))
        .collect();
    let mut objects = repo.commit_parents_batch(&specs)?.into_iter();
    let mut waiting = Vec::new();
    let mut bases = Vec::new();
    for (mid, cid, commit) in candidates {
        let parents = full_id(commit).then(|| objects.next().flatten()).flatten();
        let parents = match parents {
            Some(parents) => parents,
            None => {
                let st_ref = refs::local_remote_version_ref(remote_name, cid, commit);
                if repo.read_ref(&st_ref)?.is_none()
                    && (full_id(commit) || !repo.has_commit(commit)?)
                {
                    continue;
                }
                repo.commit_parents(commit)?
            }
        };
        if let [base] = parents.as_slice() {
            bases.push((mid, cid, commit, base.clone()));
        }
    }
    let unique_bases: BTreeSet<_> = bases.iter().map(|(_, _, _, base)| base.clone()).collect();
    let all_bases: Vec<_> = unique_bases.into_iter().collect();
    let missing: BTreeSet<_> = repo.missing_commits(&all_bases)?.into_iter().collect();
    let mut reachable = BTreeSet::new();
    for base in all_bases {
        if !missing.contains(&base) && repo.is_ancestor(&base, local_main)? {
            reachable.insert(base);
        }
    }
    for (mid, cid, commit, base) in bases {
        if !reachable.contains(&base) {
            waiting.push(json!({"change": cid, "machine": mid, "commit": commit, "base": base}));
        }
    }

    Ok((waiting, closed_here))
}

fn last_round_json(lr: &LastRound) -> Value {
    json!({
        "at": lr.at,
        "ms": lr.ms,
        "ok": lr.ok,
        "error_code": lr.error_code,
        "error": lr.error,
        "peer_errors": lr.peer_errors,
    })
}

fn daemon_version_fields(
    running: bool,
    state: Option<&State>,
) -> (String, Option<String>, bool, bool) {
    use aigit_plugin_kit::platform::ExeStatus;
    let current = crate::current_version();
    let daemon = running
        .then(|| state.and_then(|s| s.daemon_version.clone()))
        .flatten();
    let identity = state
        .filter(|_| running)
        .and_then(|s| s.daemon_exe)
        .map(|exe| exe.check_current());
    let outdated =
        daemon.as_deref().is_some_and(|v| v != current) || identity == Some(ExeStatus::Changed);
    let verified = matches!(identity, Some(ExeStatus::Same | ExeStatus::Changed));
    (current, daemon, outdated, verified)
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
