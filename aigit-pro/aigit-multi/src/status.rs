//! `aigit multi status`：严格只读，不碰远端、不建目录、不建锁、不写文件；
//! 机器列表、等主干名单、本机已关名单和警报全部按本机现状现算。

use crate::alarms;
use crate::config::Config;
use crate::manifest::{self, ParsedManifest};
use crate::remote;
use crate::state::State;
use crate::trunk::{self, Relation};
use crate::{CenterConn, Repo, Result, format_age, format_duration, now, short_id};
use aigit_plugin_kit::fsutil;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// 收集只读状态（JSON 格式）。
pub fn collect(repo: &Repo) -> Result<Value> {
    let (cfg, installed) = Config::load_with_installed(repo)?;
    let now_secs = now();
    let running = fsutil::probe_lock_busy(&repo.lock_path()).unwrap_or(false);
    let state = State::read(&repo.state_path())?;
    if !installed {
        return Ok(collect_uninstalled(repo, &cfg, running, state.as_ref()));
    }
    collect_installed(repo, &cfg, running, state.as_ref(), now_secs)
}

fn collect_uninstalled(repo: &Repo, cfg: &Config, running: bool, state: Option<&State>) -> Value {
    let trunk_val = if repo.data_dir.join("state.db").is_file() {
        let mut center = CenterConn::new(&repo.common_dir);
        center.main_info(true).ok().map(|info| {
            json!({
                "local": info.main,
                "shared": Value::Null,
                "relation": Relation::None.as_str(),
                "unshared_landings": 0,
            })
        })
    } else {
        None
    };
    json!({
        "ok": true,
        "installed": false,
        "remote": cfg.remote,
        "versions": cfg.versions,
        "running": running,
        "last_round": state.and_then(|s| s.last_round.as_ref()),
        "offline_since": state.and_then(|s| s.offline_since),
        "trunk": trunk_val,
        "machines": [],
        "waiting": [],
        "closed_here": [],
        "alarms": [],
        "held": [],
        "summary": Value::Null,
    })
}

struct VersionsView {
    self_local_manifest: Option<ParsedManifest>,
    remote_manifests: BTreeMap<String, ParsedManifest>,
    machines: Vec<Value>,
    waiting: Vec<Value>,
    closed_here: Vec<Value>,
}

fn collect_versions_view(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    center: &mut CenterConn,
    main_info: &crate::MainInfo,
    now_secs: i64,
) -> Result<VersionsView> {
    if !cfg.versions {
        return Ok(VersionsView {
            self_local_manifest: None,
            remote_manifests: BTreeMap::new(),
            machines: Vec::new(),
            waiting: Vec::new(),
            closed_here: Vec::new(),
        });
    }
    let self_local_manifest =
        manifest::read_ref(repo, &remote::machine_ref(&main_info.machine))?.map(|(_, p)| p);
    let remote_manifests = load_remote_manifests(repo, remote_name)?;
    let machines = build_machines_json(
        &main_info.machine,
        self_local_manifest.as_ref(),
        &remote_manifests,
        cfg.stale_days,
        now_secs,
    );
    let (waiting, closed_here) = compute_waiting_and_closed_here(
        repo,
        remote_name,
        center,
        &main_info.machine,
        &main_info.main,
        &remote_manifests,
    )?;
    Ok(VersionsView {
        self_local_manifest,
        remote_manifests,
        machines,
        waiting,
        closed_here,
    })
}

fn collect_installed(
    repo: &Repo,
    cfg: &Config,
    running: bool,
    state: Option<&State>,
    now_secs: i64,
) -> Result<Value> {
    let remote_name = cfg.remote.as_deref().unwrap_or("");
    let mut center = CenterConn::new(&repo.common_dir);
    let main_info = center.main_info(true)?;
    let self_site = repo.site();

    let shared_ref = remote::local_shared_main_ref(remote_name, &main_info.branch);
    let shared_main = repo.read_ref(&shared_ref)?;
    let rel = trunk::relation(repo, &main_info.main, shared_main.as_deref())?;
    let unshared_count = trunk::unshared_landings(
        repo,
        &main_info.main,
        shared_main.as_deref(),
        Some(&main_info.machine),
    )?
    .len();

    let view = collect_versions_view(repo, cfg, remote_name, &mut center, &main_info, now_secs)?;
    let alarm_list = alarms::compute(
        remote_name,
        cfg.versions,
        &main_info.machine,
        &self_site,
        &main_info.merge_rules,
        view.self_local_manifest.as_ref(),
        &view.remote_manifests,
        state,
        now_secs,
    );
    let alarms_json: Vec<Value> = alarm_list.iter().map(alarms::Alarm::to_json).collect();
    let active_machines = view
        .machines
        .iter()
        .filter(|m| m["forgotten"] != true)
        .count();
    let summary = build_summary_line(
        remote_name,
        cfg.versions,
        active_machines,
        state,
        rel,
        unshared_count,
        view.waiting.len(),
        now_secs,
    );

    Ok(json!({
        "ok": true,
        "installed": true,
        "remote": remote_name,
        "versions": cfg.versions,
        "running": running,
        "last_round": state.and_then(|s| s.last_round.as_ref()),
        "offline_since": state.and_then(|s| s.offline_since),
        "trunk": {
            "local": main_info.main,
            "shared": shared_main,
            "relation": rel.as_str(),
            "unshared_landings": unshared_count,
        },
        "machines": view.machines,
        "waiting": view.waiting,
        "closed_here": view.closed_here,
        "alarms": alarms_json,
        "held": [],
        "summary": summary,
    }))
}

fn load_remote_manifests(
    repo: &Repo,
    remote_name: &str,
) -> Result<BTreeMap<String, ParsedManifest>> {
    let prefix = remote::local_remote_machines_prefix(remote_name);
    let refs = repo.list_refs(&prefix)?;
    let mut out = BTreeMap::new();
    for (refname, oid) in refs {
        if let Some(m) = refname.strip_prefix(&prefix)
            && !m.is_empty()
            && !m.contains('/')
            && let Ok(parsed) = manifest::read_commit(repo, &oid)
        {
            out.insert(m.to_string(), parsed);
        }
    }
    Ok(out)
}

fn build_machines_json(
    self_machine: &str,
    self_local: Option<&ParsedManifest>,
    remotes: &BTreeMap<String, ParsedManifest>,
    stale_days: u64,
    now_secs: i64,
) -> Vec<Value> {
    let stale_secs = i64::try_from(stale_days)
        .unwrap_or(i64::MAX)
        .saturating_mul(86_400);

    let mut combined: BTreeMap<String, &ParsedManifest> = BTreeMap::new();
    for (id, parsed) in remotes {
        combined.insert(id.clone(), parsed);
    }
    if let Some(local_p) = self_local {
        let use_local = match combined.get(self_machine) {
            None => true,
            Some(rem_p) => local_p.seq() > rem_p.seq(),
        };
        if use_local {
            combined.insert(self_machine.to_string(), local_p);
        }
    }

    let mut rows: Vec<(bool, String, Value)> = Vec::new();
    for (id, parsed) in combined {
        let is_self = id == self_machine;
        let (name, site, written, seq, changes, forgotten) = match parsed {
            ParsedManifest::Active(m) => (
                m.name.as_str(),
                m.site.as_str(),
                m.written,
                m.seq,
                m.changes.len(),
                false,
            ),
            ParsedManifest::Forgotten(f) => ("", "", f.written, f.seq, 0, true),
            ParsedManifest::UnsupportedFormat { written, seq, .. } => {
                ("", "", *written, *seq, 0, false)
            }
        };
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
                "self": is_self,
                "written": written,
                "seq": seq,
                "changes": changes,
                "stale": stale,
                "forgotten": forgotten,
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
    remotes: &BTreeMap<String, ParsedManifest>,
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

    // 收集别的机器活跃现状单里声明了 latest 且不在本机 open 里的改动，批量查哪些被本机手动关掉了。
    let mut candidate_closed: Vec<String> = Vec::new();
    for (mid, parsed) in remotes {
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

    let mut closed_set: BTreeSet<String> = BTreeSet::new();
    if !candidate_closed.is_empty() {
        for item in center.changes_by_ids(&candidate_closed, &[], true)? {
            if item["ok"] == true
                && item["state"].as_str() == Some("closed")
                && let Some(id) = item["id"].as_str()
            {
                closed_set.insert(id.to_string());
            }
        }
    }

    let mut waiting = Vec::new();
    let mut closed_here = Vec::new();
    for (mid, parsed) in remotes {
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
                closed_here.push(json!({
                    "change": cid,
                    "machine": mid,
                }));
                continue;
            }
            if open_latest.get(cid).and_then(|v| v.as_deref()) == Some(commit.as_str()) {
                continue;
            }
            // 检查该版本是否已拉到本地（暂存引用或对象库）且基线尚不在本机主干历史里。
            let st_ref = remote::local_remote_version_ref(remote_name, cid, commit);
            let exists = repo.read_ref(&st_ref)?.is_some() || repo.has_commit(commit)?;
            if !exists {
                continue;
            }
            if let Ok(parents) = repo.commit_parents(commit)
                && parents.len() == 1
                && !repo.is_ancestor(&parents[0], local_main)?
            {
                waiting.push(json!({
                    "change": cid,
                    "machine": mid,
                    "commit": commit,
                    "base": parents[0],
                }));
            }
        }
    }

    Ok((waiting, closed_here))
}

#[allow(clippy::too_many_arguments)]
fn build_summary_line(
    remote_name: &str,
    versions: bool,
    active_machines: usize,
    state: Option<&State>,
    rel: Relation,
    unshared_landings: usize,
    waiting_count: usize,
    now_secs: i64,
) -> String {
    let mut head = vec![format!("多机：{remote_name}")];
    if versions {
        head.push(format!("{active_machines} 台机器"));
    }
    if let Some(since) = state.and_then(|s| s.offline_since) {
        head.push(format!("离线 {}", format_duration(now_secs - since)));
    } else if let Some(last) = state.and_then(|s| s.last_round.as_ref()) {
        if last.ok {
            head.push(format!("{}同步过", format_age(now_secs, last.at)));
        } else {
            head.push("上一轮同步失败".to_string());
        }
    } else {
        head.push("还没同步过".to_string());
    }

    let mut parts = vec![head.join("，")];
    if unshared_landings > 0 {
        parts.push(format!("本机有 {unshared_landings} 次落地还没进共有主干"));
    }
    match rel {
        Relation::Behind => parts.push("主干落后，这一版的同步程序还不会合".to_string()),
        Relation::Diverged => parts.push("主干分叉，这一版的同步程序还不会合".to_string()),
        _ => {}
    }
    if waiting_count > 0 {
        parts.push(format!("{waiting_count} 个别的机器的改动在等主干"));
    }
    parts.join("；")
}

/// 渲染给人看的 `aigit multi status` 文字输出。
pub fn render(report: &Value) -> String {
    if report["installed"] != true {
        return "aigit-multi：未接上远端（运行 aigit multi install <远端> 启用）".to_string();
    }
    let now_secs = now();
    let mut lines = Vec::new();
    if let Some(summary) = report["summary"].as_str() {
        lines.push(summary.to_string());
    }

    let running = if report["running"] == true {
        "运行中"
    } else {
        "未运行"
    };
    let round_desc = if let Some(lr) = report["last_round"].as_object() {
        let ms = lr["ms"].as_u64().unwrap_or(0);
        let at = lr["at"].as_i64().unwrap_or(0);
        if lr["ok"] == true {
            format!("上一轮：{}，耗时 {ms} ms", format_age(now_secs, at))
        } else {
            let err = lr["error"].as_str().unwrap_or("未知错误");
            format!("上一轮失败（{}，{ms} ms）：{err}", format_age(now_secs, at))
        }
    } else {
        "上一轮：还没跑过".to_string()
    };
    lines.push(format!("同步程序：{running}；{round_desc}"));

    if let Some(since) = report["offline_since"].as_i64() {
        lines.push(format!(
            "离线：已离线 {}",
            format_duration(now_secs - since)
        ));
    }

    if let Some(trunk) = report["trunk"].as_object() {
        let local = short_id(trunk["local"].as_str().unwrap_or(""));
        let shared = trunk["shared"].as_str().map(short_id).unwrap_or("<无>");
        let rel = trunk["relation"].as_str().unwrap_or("");
        lines.push(format!("主干：本机 {local}，共有 {shared}（{rel}）"));
    }

    render_machines_section(report, now_secs, &mut lines);
    render_lists_and_alarms(report, &mut lines);
    lines.join("\n")
}

fn render_machines_section(report: &Value, now_secs: i64, lines: &mut Vec<String>) {
    let Some(machines) = report["machines"].as_array() else {
        return;
    };
    if machines.is_empty() {
        return;
    }
    lines.push("机器：".to_string());
    for m in machines {
        let id = short_id(m["machine"].as_str().unwrap_or(""));
        let name = m["name"].as_str().unwrap_or("");
        let written = m["written"].as_i64().unwrap_or(0);
        let changes = m["changes"].as_u64().unwrap_or(0);
        let mut tags = Vec::new();
        if m["self"] == true {
            tags.push("本机");
        }
        if m["forgotten"] == true {
            tags.push("已注销");
        }
        if m["stale"] == true {
            tags.push("很久没来");
        }
        let tag_s = if tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", tags.join("，"))
        };
        lines.push(format!(
            "  - {name}（{id}）{tag_s}：{}，{changes} 个改动",
            format_age(now_secs, written)
        ));
    }
}

fn render_lists_and_alarms(report: &Value, lines: &mut Vec<String>) {
    if let Some(waiting) = report["waiting"].as_array()
        && !waiting.is_empty()
    {
        lines.push(format!("{} 个别的机器的改动在等主干：", waiting.len()));
        for w in waiting {
            lines.push(format!(
                "  - 改动 {}（机器 {}，版本 {}，等基线 {}）",
                short_id(w["change"].as_str().unwrap_or("")),
                short_id(w["machine"].as_str().unwrap_or("")),
                short_id(w["commit"].as_str().unwrap_or("")),
                short_id(w["base"].as_str().unwrap_or("")),
            ));
        }
    }
    if let Some(closed_here) = report["closed_here"].as_array()
        && !closed_here.is_empty()
    {
        lines.push("本机已手动关闭、不再收新版本的别的机器的改动：".to_string());
        for c in closed_here {
            lines.push(format!(
                "  - 改动 {}（机器 {}）",
                short_id(c["change"].as_str().unwrap_or("")),
                short_id(c["machine"].as_str().unwrap_or("")),
            ));
        }
    }
    if let Some(alarms) = report["alarms"].as_array()
        && !alarms.is_empty()
    {
        lines.push("警报：".to_string());
        for a in alarms {
            let code = a["code"].as_str().unwrap_or("");
            let msg = a["message"].as_str().unwrap_or("");
            lines.push(format!("  - [{code}] {msg}"));
        }
    }
}
