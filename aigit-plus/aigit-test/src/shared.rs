//! 主干测试的 v2 事实。每个接收机自己解析归因、
//! 定位自己的目录、组织提示和 notes，收到的结论永不参加本机的选块、缓存和二分。
mod detail;
mod gone;
use crate::config::Config;
use crate::deliver;
use crate::engine::{RunOpts, RunReport, UnitSummary};
use crate::git::Repo;
use crate::round_commit::{self, RoundPlan};
use crate::state::{BlockRecord, StateDb, WorkerLock};
use crate::{Error, Result, err, evidence, notify};
pub(crate) use detail::ACTIVE_ROUND;
pub(crate) use detail::Item;
pub(crate) use detail::Snapshot;
pub(crate) use gone::Received;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

const RUNNER: &str = "aigit-test.runner";
const ENVIRONMENT: &str = "aigit-test.environment";
const POINT: &str = "aigit-multi.fact.test";
const REF: &str = "refs/aigit/facts/test";
pub(crate) const PENDING_FACT: &str = "pending_fact";

pub(crate) fn parse_runner(value: &str) -> Result<Option<String>> {
    match value {
        "local" => Ok(None),
        "self" => Ok(Some(value.into())),
        id if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Ok(Some(id.to_ascii_lowercase()))
        }
        _ => err(
            "config",
            "aigit-test.runner 需要 self、local 或运行机的完整 32 位机器号",
        ),
    }
}

pub fn configure(repo: &Repo, runner: &str, environment: Option<&str>) -> Result<bool> {
    let selected = parse_runner(runner)?;
    if environment.is_some_and(|env| env.trim().is_empty() || selected.is_none()) {
        return err("config", "--environment 需要非空标签，且只用于共享主干测试");
    }
    if selected.is_some() && !repo.config_bool("aigit-multi.versions", true)? {
        return err(
            "config",
            "本仓库只共用主干。共享测试需要能收发现状单，请先核对 aigit multi status",
        );
    }
    // 沿用前台结算锁。切换时先撤掉上一来源送出的话，避免旧轮次在切换后又投递。
    let _lock = WorkerLock::acquire_blocking(&repo.state_dir)?;
    let old = repo.config_local(RUNNER)?;
    let changed_source =
        old != selected || repo.config_local(ENVIRONMENT)?.as_deref() != environment;
    let was_receiver = old.as_deref().is_some_and(|s| s != "self" && s != "local");
    let receiving = selected.as_deref().is_some_and(|s| s != "self");
    if changed_source && was_receiver {
        let dir = repo.state_dir.join("received");
        if dir.join("state.db").is_file() {
            discard_received(repo, &StateDb::open(&dir)?)?;
        }
    } else if receiving
        && !was_receiver
        && let Some(db) = StateDb::open_if_exists(&repo.state_dir)?
    {
        clear_notifications(repo, &db)?;
    }
    let mut changed = false;
    let capability = selected.as_deref().map(|id| {
        if id == "self" {
            "v1:publish"
        } else {
            "v1:receive"
        }
    });
    let environment = selected.as_ref().and(environment);
    for (key, wanted) in [
        (RUNNER, selected.as_deref()),
        (ENVIRONMENT, environment),
        (POINT, capability),
    ] {
        if repo.config_local(key)?.as_deref() == wanted {
            continue;
        }
        if let Some(value) = wanted {
            repo.set_local_config(key, value)?;
        } else {
            repo.unset_local_config(key)?;
        }
        changed = true;
    }
    if changed_source && let Some(db) = StateDb::open_if_exists(&repo.state_dir)? {
        db.conn()
            .execute("DELETE FROM meta WHERE key=?1", [PENDING_FACT])?;
    }
    if (changed_source || runner != "self") && repo.read_ref(REF)?.is_some() {
        repo.delete_ref(REF)?;
        changed = true;
    }
    Ok(changed)
}

fn clear_notifications(repo: &Repo, db: &StateDb) -> Result<()> {
    let mut keys = BTreeSet::new();
    for b in db.list_blocks()? {
        if let Some(target) = deliver::target(&b) {
            keys.insert(target);
        }
    }
    for alarm in db.list_gone_alarms(0)? {
        if let Some(dir) = alarm.told_dir {
            keys.insert((dir, notify::gone_key(&alarm.display_name)));
        }
    }
    for pending in deliver::list_pending_tells(db)? {
        keys.insert((pending.target_dir, pending.tell_key));
    }
    for (dir, key) in keys {
        notify::clear_key(repo, &dir, &key);
    }
    Ok(())
}

/// 仅在接收库上撤下旧快照。下次接入即使还是同一提交，也由最新的归属机单子重新结算。
fn discard_received(repo: &Repo, db: &StateDb) -> Result<()> {
    clear_notifications(repo, db)?;
    let tx = db.immediate_tx()?;
    tx.execute_batch(
        "DELETE FROM block_state;
         DELETE FROM gone_alarms;
         DELETE FROM pending_tells;
         DELETE FROM meta WHERE key <> 'format' AND key NOT LIKE 'history/%' AND key NOT LIKE 'sequence/%';",
    )?;
    tx.commit()?;
    Ok(())
}

/// 测试事实中的命令只用于查阅，日志另取。
#[derive(Serialize, Deserialize)]
pub(crate) struct Conclusion {
    format: u32,
    sequence: u64,
    commit: String,
    definition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    comparison_config: Option<String>,
    environment: String,
    settings: detail::Settings,
    items: Vec<Item>,
    pub(crate) attempts: Vec<crate::records::Attempt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous: Vec<Conclusion>,
    checksum: String,
    // 未结算的轮次也覆盖旧结果，同一个主干重测超时时不能继续报绿。
    settled: bool,
    problems: Vec<Problem>,
    gone: Vec<gone::Fact>,
}

#[derive(Serialize, Deserialize)]
struct Problem {
    key: String,
    state: String,
    culprit: Option<String>,
    since: Option<String>,
    last_good: Option<String>,
    count: u32,
    tests: Vec<String>,
    files: Vec<String>,
}

pub(crate) fn begin(repo: &Repo, db: &StateDb, config: &Config, main: &str) -> Result<u64> {
    // A killed re-test must not leave an earlier green result authoritative.
    if config.runner.as_deref() == Some("self") && repo.read_ref(REF)?.is_some() {
        let mut fact = Conclusion::new(config, main, detail::next(db)?);
        fact.checksum = fact.digest()?;
        db.set_meta(PENDING_FACT, &serde_json::to_string(&fact)?)?;
        publish(repo, db)?;
    }
    let seq = detail::next(db)?;
    let mut fact = Conclusion::new(config, main, seq);
    for item in &mut fact.items {
        item.state = "unfinished".into();
    }
    db.set_meta(detail::ACTIVE_ROUND, &serde_json::to_string(&fact)?)?;
    Ok(seq)
}

pub(crate) fn finish_interrupted(repo: &Repo, db: &StateDb, config: &Config) -> Result<()> {
    let Some(data) = db.get_meta(detail::ACTIVE_ROUND)? else {
        return Ok(());
    };
    let mut fact: Conclusion = serde_json::from_str(&data)?;
    fact.attempts = crate::records::local_attempts(repo, Some(&fact.commit))?
        .into_iter()
        .filter(|a| a.sequence == fact.sequence)
        .collect();
    for attempt in &mut fact.attempts {
        if attempt.log_sha256.is_none() {
            let path = repo
                .state_dir
                .join("attempts")
                .join(&attempt.id)
                .join("output.log");
            let mut file = std::fs::File::open(path)?;
            attempt.finish(&repo.state_dir, &mut file, "interrupted", None)?;
        }
    }
    for item in &mut fact.items {
        if let Some(attempt) = fact
            .attempts
            .iter()
            .rev()
            .find(|a| a.blocks.contains(&item.key) && a.phase == "testing")
        {
            item.state = attempt.state.clone();
            item.complete = attempt.complete;
            item.attempt = Some(attempt.id.clone());
        }
    }
    let tx = db.immediate_tx()?;
    let publish = config.runner.as_deref() == Some("self")
        && fact.definition == evidence::config_def_for(config);
    fact.save(&tx, publish)?;
    tx.commit()?;
    Ok(())
}

/// 结论和本轮数据一起提交。写引用失败时保留原来的结论，重试不必重跑测试。
pub(crate) fn stage(
    tx: &rusqlite::Transaction<'_>,
    db: &StateDb,
    config: &Config,
    main: &str,
    round: &RoundPlan,
) -> Result<()> {
    if config.receives() {
        return Ok(());
    }
    let mut settled = config.is_active()
        && round.unverified.is_empty()
        && round.note_text.is_some()
        && !evidence::round_due(db, config, main)?;
    let mut problems = Vec::new();
    for b in db.list_blocks()? {
        if !config.has_unit_key(&b.block_key) || b.state == "ok" {
            continue;
        }
        if b.timed_out {
            settled = false;
        }
        problems.push(Problem {
            key: b.block_key,
            state: b.state,
            culprit: b.culprit_commit,
            since: b.first_failed_commit,
            last_good: b.last_good_commit,
            count: b.subsequent_failures,
            tests: b.failed_tests,
            files: b.failed_files,
        });
    }
    let mut fact = Conclusion::new(config, main, round.sequence);
    fact.settled = settled && round.passed == problems.is_empty();
    fact.problems = problems;
    fact.gone = gone::snapshot(db, config)?;
    fact.fill(db, round)?;
    fact.save(tx, config.runner.as_deref() == Some("self"))
}

pub(crate) fn publish(repo: &Repo, db: &StateDb) -> Result<()> {
    let Some(data) = db.get_meta(PENDING_FACT)? else {
        return Ok(());
    };
    let oid = repo
        .run_input(&["hash-object", "-w", "--stdin"], Some(data.as_bytes()))?
        .checked(|| "写测试结论".into())?
        .text();
    repo.update_ref(REF, &oid)?;
    db.conn()
        .execute("DELETE FROM meta WHERE key=?1", [PENDING_FACT])?;
    Ok(())
}

pub(crate) fn db_dir(repo: &Repo, config: &Config) -> PathBuf {
    if config.receives() {
        repo.state_dir.join("received")
    } else {
        repo.state_dir.clone()
    }
}

fn binding(config: &Config) -> Result<String> {
    Ok(serde_json::to_string(&(
        &config.runner,
        &config.environment,
        evidence::config_def_for(config),
    ))?)
}

pub(crate) fn matches(db: &StateDb, config: &Config) -> Result<bool> {
    Ok(!config.receives()
        || db.get_meta(evidence::META_CONFIG_DEF)?.as_deref() == Some(&binding(config)?))
}

/// An idle multi daemon can skip importing an unchanged fact. Check the
/// receiver's saved delivery state independently of remote activity.
pub(crate) fn delivery_due(repo: &Repo, config: &Config, main: &str) -> Result<bool> {
    let Some(db) = StateDb::open_if_exists(&db_dir(repo, config))? else {
        return Ok(false);
    };
    Ok(matches(&db, config)?
        && db.get_meta("last_tested")?.as_deref() == Some(main)
        && (round_commit::has_pending_note(&db)?
            || deliver::has_pending_tells(&db)?
            || db.list_blocks()?.iter().any(deliver::is_retryable_held)))
}

/// Called under the same worker lock as importing a new shared test fact.
pub(crate) fn resume_delivery(repo: &Repo, config: &Config) -> Result<()> {
    if config.is_active()
        && let Some(main) = repo.main_commit()?
        && delivery_due(repo, config, &main)?
    {
        let db = StateDb::open(&db_dir(repo, config))?;
        round_commit::flush_pending_note(repo, &db)?;
        deliver::flush_pending_tells(repo, &db, config)?;
        deliver::retry_held(repo, &db, config, &main)?;
    }
    Ok(())
}

fn validate_id(value: &str) -> Result<()> {
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return err("format", "测试事实里的对象号无效");
    }
    Ok(())
}

pub fn receive(repo: &Repo, request: Value) -> Result<Value> {
    if request["protocol"] != 1 || request["op"] != "receive" {
        return err("protocol", "需要 multi-facts v1 receive");
    }
    let Some(_lock) = WorkerLock::try_acquire(&repo.state_dir)? else {
        return err("busy", "测试正在结算，下一轮同步再收");
    };
    let config = Config::load(repo)?;
    let result = apply(repo, &config, &request)?;
    Ok(json!({"ok":true,"protocol":1,"op":"receive","result":result}))
}

fn apply(repo: &Repo, config: &Config, request: &Value) -> Result<&'static str> {
    let Some(runner) = config
        .runner
        .as_deref()
        .filter(|_| config.receives() && config.is_active())
    else {
        return Ok("inactive");
    };
    let Some(main) = repo.main_commit()? else {
        return Ok("no_main");
    };
    if request["main"] != main {
        return Ok("other_main");
    }
    let db = StateDb::open(&db_dir(repo, config))?;
    if let Some(previous) = db.get_meta(evidence::META_CONFIG_DEF)?
        && previous != binding(config)?
    {
        discard_received(repo, &db)?;
    }
    round_commit::flush_pending_note(repo, &db)?;
    deliver::flush_pending_tells(repo, &db, config)?;
    let Some(blob) = request["sources"][runner].as_str() else {
        return waiting(repo, &db, &main, "waiting");
    };
    if validate_id(blob).is_err() {
        return waiting(repo, &db, &main, "unverified");
    }
    let data = repo.run(&["cat-file", "blob", blob])?;
    let Ok(raw) = serde_json::from_slice::<Value>(&data.stdout) else {
        return waiting(repo, &db, &main, "unverified");
    };
    if data.code != 0
        || raw["commit"]
            .as_str()
            .is_none_or(|c| validate_id(c).is_err())
    {
        return waiting(repo, &db, &main, "unverified");
    }
    if raw["format"] != detail::FORMAT {
        waiting(repo, &db, &main, "unverified")?;
        return err("format", "不支持的测试事实格式");
    }
    let previous = db.get_meta("received_oid")?;
    if raw["commit"] != main {
        archive_other_main(repo, &db, runner, raw)?;
        if db.get_meta("received_for")?.as_deref() == Some(&main) && previous.is_some() {
            return Ok("other_main");
        }
        return waiting(repo, &db, &main, "other_main");
    }
    let seq_key = format!("sequence/{runner}");
    let seq = raw["sequence"].as_u64().unwrap_or_default();
    let seen = db
        .get_meta(&seq_key)?
        .map(|s| serde_json::from_str::<(u64, String)>(&s))
        .transpose()?;
    if seq == 0 {
        return waiting(repo, &db, &main, "unverified");
    }
    if seen
        .as_ref()
        .is_some_and(|(last, oid)| seq < *last || seq == *last && blob != oid)
    {
        return Ok("stale");
    }
    if seen.is_none_or(|(last, _)| seq > last) {
        db.set_meta(&seq_key, &serde_json::to_string(&(seq, blob))?)?;
    }
    let Ok(mut result) = serde_json::from_value::<Conclusion>(raw) else {
        return waiting(repo, &db, &main, "unverified");
    };
    if result.digest()? != result.checksum {
        return waiting(repo, &db, &main, "unverified");
    }
    if result.environment != config.environment {
        return waiting(repo, &db, &main, "different_environment");
    }
    if result.definition != evidence::config_def_for(config) {
        return waiting(repo, &db, &main, "different_suite");
    }
    if !result.valid(config) {
        return waiting(repo, &db, &main, "unverified");
    }
    if previous.as_deref() == Some(blob)
        && db.get_meta("received_status")?.as_deref() == Some("settled")
    {
        deliver::retry_held(repo, &db, config, &main)?;
        return Ok("unchanged");
    }
    let entries = match result.snapshots(runner) {
        Ok(entries) => entries,
        Err(e) if e.code == "format" => return waiting(repo, &db, &main, "unverified"),
        Err(e) => return Err(e),
    };
    let snapshot = Snapshot { entries };
    if !result.settled {
        let tx = db.immediate_tx()?;
        snapshot.store(&tx)?;
        crate::state::set_meta_tx(&tx, "received_oid", blob)?;
        crate::state::set_meta_tx(&tx, "received_status", "unverified")?;
        crate::state::set_meta_tx(&tx, "received_for", &main)?;
        tx.commit()?;
        deliver::mark_checking(repo, db.list_blocks()?.iter());
        return Ok("unverified");
    }
    let mut plan = plan_result(repo, &db, config, result, blob)?;
    plan.received_snapshot = Some(snapshot);
    if repo.main_commit()?.as_ref() != Some(&main) {
        return Ok("other_main");
    }
    round_commit::commit_round(&db, config, &plan, &main, 0)?;
    round_commit::flush_pending_note(repo, &db)?;
    deliver::flush_pending_tells(repo, &db, config)?;
    Ok("settled")
}

fn archive_other_main(repo: &Repo, db: &StateDb, runner: &str, raw: Value) -> Result<()> {
    let Ok(mut fact) = serde_json::from_value::<Conclusion>(raw) else {
        return Ok(());
    };
    if fact.sequence == 0
        || fact.digest()? != fact.checksum
        || repo.commit(&fact.commit)?.as_ref() != Some(&fact.commit)
    {
        return Ok(());
    }
    let entries = match fact.snapshots(runner) {
        Ok(entries) => entries,
        Err(e) if e.code == "format" => return Ok(()),
        Err(e) => return Err(e),
    };
    let tx = db.immediate_tx()?;
    Snapshot { entries }.store(&tx)?;
    tx.commit()?;
    Ok(())
}

fn waiting(repo: &Repo, db: &StateDb, main: &str, why: &'static str) -> Result<&'static str> {
    if db.get_meta("received_status")?.as_deref() != Some(why)
        || db.get_meta("received_for")?.as_deref() != Some(main)
    {
        deliver::mark_checking(repo, db.list_blocks()?.iter());
        let tx = db.immediate_tx()?;
        crate::state::set_meta_tx(&tx, "received_status", why)?;
        crate::state::set_meta_tx(&tx, "received_for", main)?;
        tx.commit()?;
    }
    Ok(why)
}

fn plan_result(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    result: Conclusion,
    blob: &str,
) -> Result<RoundPlan> {
    let mut plan = RoundPlan {
        config_def: binding(config)?,
        received: Some(gone::changes(
            repo,
            db,
            config,
            &result.commit,
            result.gone,
            blob,
        )?),
        passed: result.problems.is_empty(),
        ..RoundPlan::default()
    };
    let units: BTreeMap<_, _> = config
        .units()
        .into_iter()
        .map(|u| (u.key, u.name))
        .collect();
    let old = db.list_blocks()?;
    for p in result.problems {
        let Some(name) = units.get(&p.key) else {
            return err("format", "结论引用了未配置的测试块");
        };
        if !matches!(p.state.as_str(), "failing" | "flaky") || plan.upserts.contains_key(&p.key) {
            return err("format", "测试块重复或结论无效");
        }
        let mut rec = BlockRecord::new_ok(p.key.clone(), name.clone());
        rec.state = p.state;
        rec.first_failed_commit = p.since;
        rec.last_good_commit = p.last_good;
        rec.last_tested_commit = Some(result.commit.clone());
        rec.failed_tests = p.tests;
        rec.failed_files = p.files;
        rec.subsequent_failures = p.count;
        rec.culprit_commit = p.culprit.clone();
        if let Some(culprit) = p.culprit {
            validate_id(&culprit)?;
            if rec.state != "failing" || !repo.is_ancestor(&culprit, &result.commit)? {
                return err("format", "归因提交不属于该主干");
            }
            deliver::stage_failure_delivery(repo, config, &mut rec, &culprit);
        }
        round_commit::maybe_set_alarm(&mut rec, config.alarm_after);
        plan.upserts.insert(p.key, rec);
    }
    plan.pending_tells = deliver::plan_failures(
        old.iter(),
        plan.upserts.values(),
        &result.commit,
        &plan.unverified,
        |_| true,
    );
    plan.pruned_keys = old
        .into_iter()
        .map(|b| b.block_key)
        .filter(|k| !plan.upserts.contains_key(k))
        .collect();
    plan.note_text = Some(notify::build_note(
        &[],
        &plan.upserts.values().collect::<Vec<_>>(),
    ));
    Ok(plan)
}

#[derive(Debug, Clone, Serialize)]
pub struct SharedStatus {
    pub runner: String,
    pub environment: String,
    pub state: String,
}

pub(crate) fn status(
    db: Option<&StateDb>,
    config: &Config,
    main: Option<&str>,
) -> Result<Option<SharedStatus>> {
    let Some(runner) = &config.runner else {
        return Ok(None);
    };
    let state = if !config.receives() {
        "publishing".into()
    } else if let Some(db) = db
        && db.get_meta("received_for")?.as_deref() == main
    {
        let state = db
            .get_meta("received_status")?
            .unwrap_or_else(|| "waiting".into());
        if state == "settled" && !matches(db, config)? {
            "different_suite".into()
        } else {
            state
        }
    } else {
        "waiting".into()
    };
    Ok(Some(SharedStatus {
        runner: runner.clone(),
        environment: config.environment.clone(),
        state,
    }))
}

pub(crate) fn report(repo: &Repo, config: &Config, main: &str, opts: RunOpts) -> Result<RunReport> {
    if opts.force_all || opts.fresh {
        return err(
            "usage",
            "本机只接收测试结论。请在运行机执行 --all 或 --fresh",
        );
    }
    let db = StateDb::open_if_exists(&db_dir(repo, config))?;
    let shared = status(db.as_ref(), config, Some(main))?
        .ok_or_else(|| Error::new("config", "需要指定测试运行机"))?;
    let Some(db) = db.filter(|_| shared.state == "settled") else {
        return Ok(RunReport {
            ok: true,
            skipped: true,
            passed: false,
            commit: Some(main.into()),
            units: Vec::new(),
            note: None,
            notice: Some(format!(
                "等待 {} 的当前主干测试结论（{}）",
                shared.runner, shared.state
            )),
            shared: Some(shared),
        });
    };
    let units: Vec<_> = db
        .list_blocks()?
        .into_iter()
        .map(|rec| UnitSummary {
            block: rec.display_name,
            state: rec.state,
            cached: true,
            timed_out: false,
            culprit: rec.culprit_commit,
            failed_tests: rec.failed_tests,
            report_error: None,
            unverified: false,
        })
        .collect();
    Ok(RunReport {
        ok: true,
        skipped: false,
        passed: units.is_empty(),
        commit: Some(main.into()),
        units,
        note: None,
        notice: None,
        shared: Some(shared),
    })
}
