//! Report complete snapshots of failures. Only the source knows how to reproduce them.
mod probe;
use crate::Result;
use crate::config::Config;
use crate::git::Repo;
use crate::item::Item;
use crate::notify;
use crate::state::{BlockRecord, FailureRow, StateDb, WorkerLock, derive_block_summary};
use crate::status;
use aigit_plugin_kit::{aigit, center, fsutil, git};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, path::PathBuf};

pub const POINT: &str = "aigit-fix.recheck.test";
pub fn register(git: &git::Git, enabled: bool) -> Result<bool> {
    if !enabled {
        return git.unset_local_config(POINT);
    }
    if git.config_local(POINT)?.as_deref() == Some("v1") {
        return Ok(false);
    }
    git.set_local_config(POINT, "v1")?;
    Ok(true)
}

#[derive(Deserialize, Serialize)]
struct Check {
    block: String,
    item: Item,
}

#[derive(Deserialize, Serialize)]
struct Observation {
    main: String,
    definition: String,
    verdict: probe::Verdict,
}

#[derive(Deserialize)]
struct Repair {
    version: u32,
    key: String,
    main: String,
    candidate: Option<String>,
    origin: String,
    flaky: bool,
    checks: Vec<Check>,
    assigned: bool,
    checked: Option<Observation>,
}

fn directory(repo: &Repo) -> PathBuf {
    repo.data_dir.join("test/repair")
}

pub fn recheck(repo: &Repo, request: Value) -> Result<Value> {
    let mut job: Repair = serde_json::from_value(request)?;
    if job.version != 1 || job.key.is_empty() || job.checks.is_empty() {
        return crate::err("protocol", "复查需要版本 1、问题编号和检查项");
    }
    let _lock = WorkerLock::acquire_blocking(&directory(repo))?;
    let mut probes = probe::Probes::new(repo, Config::load(repo)?)?;
    let main = job.main.clone();
    let verdict = probes.observe(&mut job, &main)?;
    let state = |v| match v {
        probe::Verdict::Good => "gone",
        probe::Verdict::Bad => "present",
        probe::Verdict::Unknown => "unknown",
    };
    let mut result = json!({"ok":true,"state":state(verdict),"checked":job.checked});
    if verdict == probe::Verdict::Bad {
        if let Some(candidate) = &job.candidate {
            result["candidate"] = json!(state(probes.judge(&job, candidate, true)?))
        } else if !job.flaky && !job.assigned {
            result["also"] = json!(probes.interaction(&job)?);
        }
    }
    Ok(result)
}

fn enabled(repo: &Repo) -> Result<bool> {
    Ok(repo.config_local("aigit-dispatch.guard.fix")?.as_deref() == Some("v1"))
}

fn next_seq(repo: &Repo) -> Result<u64> {
    let path = repo.data_dir.join("test/fix-seq");
    let _lock = fsutil::lock_exclusive(&path.with_extension("lock"))?;
    let seq = match fs::read(&path) {
        Ok(raw) => serde_json::from_slice::<u64>(&raw)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e.into()),
    } + 1;
    fsutil::write_private_atomic(&path, &serde_json::to_vec(&seq)?, false, true)?;
    Ok(seq)
}

fn send(repo: &Repo, seq: u64, main: &str, items: Vec<Value>, failures: Vec<Value>) -> Result<()> {
    let data = serde_json::to_vec(
        &json!({"version":1,"seq":seq,"main":main,"items":items,"failures":failures}),
    )?;
    let out = aigit::run(
        &repo.common_dir,
        &["fix", "sync", "--source", "test", "--json"],
        Some(&data),
    )
    .ok_or_else(|| crate::Error::new("aigit", "无法运行 aigit fix sync"))?;
    let answer: Value = serde_json::from_slice(&out.stdout)?;
    if answer["error"] != "plugin_not_found" {
        center::checked(answer, "aigit fix sync", &out.stderr)?;
    }
    Ok(())
}

pub(crate) fn reset(repo: &Repo) -> Result<()> {
    if enabled(repo)?
        && let Some(main) = repo.main_commit()?
    {
        send(repo, next_seq(repo)?, &main, vec![], vec![])?;
    }
    Ok(())
}

pub(crate) fn checking(repo: &Repo, db: &StateDb, config: &Config) -> Result<()> {
    if let Some(main) = repo.main_commit()? {
        report(repo, db, config, &main, &BTreeSet::new(), true)?;
    }
    Ok(())
}

pub(crate) fn sync(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    main: &str,
    unverified: &BTreeSet<String>,
) -> Result<()> {
    report(repo, db, config, main, unverified, false)
}

fn report(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    main: &str,
    unverified: &BTreeSet<String>,
    checking: bool,
) -> Result<()> {
    if !enabled(repo)? {
        return Ok(());
    }
    // Order snapshots before reading. Fast and full share one source and one sequence.
    let seq = next_seq(repo)?;
    let tx = db.conn().unchecked_transaction()?;
    let failures = db.list_failures()?;
    if checking && failures.is_empty() {
        return Ok(());
    }
    let blocks: BTreeMap<String, BlockRecord> = db
        .list_blocks()?
        .into_iter()
        .map(|b| (b.block_key.clone(), b))
        .collect();
    let gone = db.list_gone_alarms(crate::now() - i64::from(config.gone_days) * 86400)?;
    tx.commit()?;
    let mut issues = vec![];
    for g in gone {
        let text = notify::format_gone_text(
            &g.display_name,
            &g.commit_sha,
            &g.gone_tests,
            &g.skipped_tests,
            &g.added_tests,
        );
        issues.push(json!({
            "key": notify::gone_key(&g.display_name),
            "about": {"landing":g.commit_sha},
            "need": "know",
            "text": text,
            "paths": g.paths,
            "runner": config.runner.is_some(),
            "block": g.block_key, "display": g.display_name
        }));
    }
    let failures = status::group_failures(failures);
    for row in failures.values().flatten() {
        if row.state == "flaky" && probe::can_repeat(config, &row.block_key, &row.item) {
            let key = aigit_plugin_kit::hash::sha256_hex(
                format!(
                    "flaky\n{}\n{}\n{}",
                    row.since_commit,
                    row.block_key,
                    row.item.key()
                )
                .as_bytes(),
            );
            issues.push(json!({
                "key": key,
                "about": {"landing":row.since_commit},
                "need": "fix",
                "flaky": true,
                "checking": checking,
                "text": format!("同一提交 {} 上时好时坏，请修复 {}",row.since_commit,row.item.display_name(&row.block_key)),
                "paths": [],
                "recheck": !config.receives(),
                "checks": [{"block":row.block_key,"item":row.item}]
            }));
        }
    }
    let mut grouped: BTreeMap<(String, String), Vec<&FailureRow>> = BTreeMap::new();
    for row in failures.values().flatten() {
        if row.state != "failing" {
            continue;
        }
        let Some(culprit) = &row.culprit_commit else {
            continue;
        };
        grouped
            .entry((row.block_key.clone(), culprit.clone()))
            .or_default()
            .push(row);
    }

    let mut changed_paths = BTreeMap::new();

    for ((block_key, culprit), rows) in grouped {
        let tell_key = notify::failure_key(&block_key, &culprit);
        let block = blocks.get(&block_key);
        let display_name = block
            .map(|b| b.display_name.clone())
            .unwrap_or_else(|| status::display_name_for(&block_key));
        let items: Vec<&Item> = rows.iter().map(|r| &r.item).collect();
        let timed_out = block.is_some_and(|b| b.timed_out);
        let output_tail = block.map(|b| b.output_tail.as_str()).unwrap_or("");
        let text = notify::format_grouped_failure_text(
            &display_name,
            &culprit,
            &items,
            timed_out,
            config.timeout_secs,
            output_tail,
        );
        let paths = changed_paths
            .entry(culprit.clone())
            .or_insert_with(|| repo.commit_paths(&culprit).unwrap_or_default());
        let paths = build_tell_paths(config, &block_key, paths.clone(), &items);

        let anchor = if unverified.contains(&block_key) {
            block
                .and_then(|b| b.last_tested_commit.as_deref())
                .unwrap_or(main)
        } else {
            main
        };
        let checks: Vec<_> = items
            .iter()
            .map(|item| json!({"block":block_key,"item":item}))
            .collect();
        issues.push(json!({
            "key": tell_key,
            "about": {"landing":culprit},
            "need": "fix",
            "text": text,
            "paths": paths,
            "checks": checks,
            "recheck": !config.receives(),
            "checking": checking,
            "runner": config.runner.is_some(),
            "block": block_key, "display": display_name,
            "anchor": anchor
        }));
    }
    let summary = watch_failures(config, &blocks, &failures, unverified, checking);
    send(repo, seq, main, issues, summary)
}

fn watch_failures(
    config: &Config,
    blocks: &BTreeMap<String, BlockRecord>,
    failures: &BTreeMap<String, Vec<FailureRow>>,
    unverified: &BTreeSet<String>,
    checking: bool,
) -> Vec<Value> {
    // A confirmed failure may still lack a culprit. Keep it visible to rules.
    let mut summary = Vec::new();
    for (name, key) in status::ordered_blocks(config, blocks, failures) {
        let block = blocks.get(&key);
        let rows = failures.get(&key).map(Vec::as_slice).unwrap_or_default();
        if rows.is_empty() && !block.is_some_and(BlockRecord::is_problem) {
            continue;
        }
        let derived = derive_block_summary(None, rows);
        let (state, since) = status::failure_start(block, rows, derived.culprit_commit.as_deref());
        summary.push(json!({
            "block_key":key, "block":name, "state":state, "since_commit":since,
            "timed_out":block.is_some_and(|b| b.timed_out),
            "unverified": checking || unverified.contains(&key), "failed_tests":derived.failed_tests
        }));
    }
    summary
}

fn build_tell_paths(
    config: &Config,
    block_key: &str,
    mut paths: Vec<String>,
    items: &[&Item],
) -> Vec<String> {
    narrow_to_block(config, block_key, &mut paths);
    for item in items {
        if let Some(p) = item.path()
            && !p.is_empty()
        {
            paths.push(p.to_string());
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

pub(crate) fn narrow_to_block(config: &Config, block_key: &str, paths: &mut Vec<String>) {
    // A single commit may contain edits by several actors. Prefer changed
    // files explicitly associated with this block when they exist.
    if let Some(name) = block_key.strip_prefix("block:")
        && let Some(block) = config.blocks.get(name)
    {
        let belongs = |path: &String| crate::glob::matches_any(&block.paths, path);
        if paths.iter().any(belongs) {
            paths.retain(belongs);
        }
    }
}

#[derive(Deserialize)]
pub struct TellRow {
    pub target_dir: String,
    pub tell_key: String,
    pub confirmed_main: String,
    pub block_key: String,
    pub culprit_commit: String,
}

/// One desired failure todo that could not currently be delivered locally.
#[derive(Deserialize)]
pub struct HeldTellRow {
    pub tell_key: String,
    pub block_key: String,
    pub display_name: String,
    pub culprit_commit: String,
    pub culprit_change: Option<String>,
    pub dir: Option<String>,
    pub paths: Vec<String>,
    pub text: String,
    pub reason: String,
    pub since: i64,
    pub todo: bool,
}

#[derive(Default, Deserialize)]
pub(crate) struct Progress {
    pub notifications: Vec<TellRow>,
    pub held: Vec<HeldTellRow>,
    jobs: BTreeMap<String, Value>,
}

pub(crate) fn status(repo: &Repo) -> Result<Progress> {
    if !enabled(repo)? {
        return Ok(Progress::default());
    }
    match center::command_json(&repo.common_dir, &["fix", "status", "--source", "test"]) {
        Ok(v) => Ok(serde_json::from_value(v)?),
        Err(e) if e.code == "plugin_not_found" => Ok(Progress::default()),
        Err(e) => Err(e),
    }
}

pub(crate) fn works_on(repo: &Repo, card: &str) -> Result<bool> {
    Ok(status(repo)?
        .jobs
        .values()
        .any(|j| j["card"] == card && !j["resolved"].as_bool().unwrap_or(false)))
}
