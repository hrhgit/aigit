use super::{Conclusion, PENDING_FACT};
use crate::bisect::EvalResult;
use crate::config::{Config, TestUnit};
use crate::engine::UnitSummary;
use crate::records::{Attempt, valid_id};
use crate::round_commit::RoundPlan;
use crate::state::{StateDb, set_meta_tx};
use crate::{Result, err, evidence, hash::sha256_hex};
use aigit_plugin_kit::diagnostics::Check;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const FORMAT: u32 = 2;
pub(crate) const ACTIVE_ROUND: &str = "active_round";

#[derive(Serialize, Deserialize)]
pub(super) struct Settings {
    mode: String,
    jobs: usize,
    timeout_secs: u64,
    read_set: bool,
    auto_blocks: bool,
    graph_check: bool,
    global: Vec<String>,
    ignore: Vec<String>,
    env_names: Vec<String>,
    plugin_version: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Item {
    pub(super) key: String,
    command: String,
    paths: Vec<String>,
    report: Vec<String>,
    definition: String,
    required: bool,
    pub(super) state: String,
    pub(super) complete: bool,
    cached: bool,
    pub(super) attempt: Option<String>,
    first_bad: Option<String>,
    confidence: String,
    change: Option<String>,
}

impl Item {
    fn new(config: &Config, unit: &TestUnit, required: bool) -> Self {
        Self {
            key: unit.key.clone(),
            command: unit.cmd.clone(),
            paths: unit.paths.clone(),
            report: unit.report.clone(),
            definition: evidence::unit_def(config, unit),
            required,
            state: "not_selected".into(),
            complete: false,
            cached: false,
            attempt: None,
            first_bad: None,
            confidence: "unknown".into(),
            change: None,
        }
    }

    pub(crate) fn evaluated(config: &Config, unit: &TestUnit, eval: &EvalResult) -> Self {
        let mut item = Self::new(config, unit, false);
        item.cached = eval.cached;
        if let Some(attempt) = eval.outcome.attempt.as_ref() {
            item.state = attempt.state.clone();
            item.complete = attempt.complete;
            item.attempt = Some(attempt.id.clone());
        } else {
            let state = if eval.outcome.not_run {
                "not_run"
            } else if eval.outcome.timed_out {
                "timeout"
            } else if eval.outcome.passed {
                "pass"
            } else {
                "fail"
            };
            item.state = state.into();
            item.complete = matches!(state, "pass" | "fail");
        }
        item
    }

    pub(crate) fn failure(&mut self, summary: &UnitSummary, checks: &[Check]) {
        if !self.complete {
            return;
        }
        self.state = summary.state.clone();
        if let Some(commit) = &summary.culprit {
            self.first_bad = Some(commit.clone());
            self.confidence = if checks
                .iter()
                .any(|c| c.block == self.key && c.culprit.as_ref() == Some(commit))
            {
                "diagnostics"
            } else {
                "block_only"
            }
            .into();
        }
    }
}

pub(crate) fn sequence(db: &StateDb) -> Result<u64> {
    Ok(db
        .get_meta("round_sequence")?
        .unwrap_or_default()
        .parse::<u64>()
        .unwrap_or(0))
}

pub(super) fn next(db: &StateDb) -> Result<u64> {
    let seq = sequence(db)? + 1;
    db.set_meta("round_sequence", &seq.to_string())?;
    Ok(seq)
}

/// 只能返回持有本轮工作锁期间写下的测试。若还没建本轮记录就失败，
/// 不能把同一提交之前的日志误报为本轮执行的结果。
pub(crate) fn attempts_after(db: &StateDb, commit: &str, before: u64) -> Result<Vec<Attempt>> {
    let current = sequence(db)?;
    if current > before
        && let Some(data) = db.get_meta(&key("self", commit, current))?
    {
        return Ok(serde_json::from_str::<Conclusion>(&data)?.attempts);
    }
    Ok(Vec::new())
}

pub(super) fn key(source: &str, commit: &str, seq: u64) -> String {
    format!("history/{source}/{commit}/{seq:020}")
}

pub(crate) struct Snapshot {
    pub(super) entries: Vec<(String, String)>,
}

impl Snapshot {
    pub(crate) fn store(&self, tx: &rusqlite::Transaction<'_>) -> Result<()> {
        for (key, value) in &self.entries {
            tx.execute(
                "INSERT OR IGNORE INTO meta(key,value) VALUES(?1,?2)",
                [key, value],
            )?;
        }
        Ok(())
    }
}

impl Conclusion {
    pub(super) fn new(config: &Config, main: &str, sequence: u64) -> Self {
        let required: BTreeSet<_> = config.required(false).into_iter().map(|u| u.key).collect();
        let items = config
            .units()
            .iter()
            .map(|u| Item::new(config, u, required.contains(&u.key)))
            .collect();
        Self {
            format: FORMAT,
            sequence,
            commit: main.into(),
            definition: evidence::config_def_for(config),
            comparison_config: Some(config.comparison_config.clone()),
            environment: config.environment.clone(),
            settled: false,
            problems: Vec::new(),
            gone: Vec::new(),
            items,
            attempts: Vec::new(),
            previous: Vec::new(),
            checksum: String::new(),
            settings: Settings {
                mode: config.mode.as_str().into(),
                jobs: config.jobs,
                timeout_secs: config.timeout_secs,
                read_set: config.read_set,
                auto_blocks: config.auto_blocks,
                graph_check: config.graph_check,
                global: config.globals.clone(),
                ignore: config.ignores.clone(),
                env_names: config.env.iter().map(|(k, _)| k.clone()).collect(),
                plugin_version: env!("CARGO_PKG_VERSION").into(),
            },
        }
    }

    pub(super) fn digest(&mut self) -> Result<String> {
        let checksum = std::mem::take(&mut self.checksum);
        let data = serde_json::to_vec(self)?;
        self.checksum = checksum;
        Ok(sha256_hex(&data))
    }

    pub(super) fn save(&mut self, tx: &rusqlite::Transaction<'_>, publish: bool) -> Result<()> {
        self.checksum = self.digest()?;
        let data = serde_json::to_string(self)?;
        set_meta_tx(tx, &key("self", &self.commit, self.sequence), &data)?;
        tx.execute("DELETE FROM meta WHERE key=?1", [ACTIVE_ROUND])?;
        if publish {
            // A peer can miss any number of updates to the same ref. Keep only
            // individual rounds on disk, and include earlier rounds on the wire.
            let start = key("self", &self.commit, 0);
            let end = key("self", &self.commit, self.sequence);
            let mut stmt =
                tx.prepare("SELECT value FROM meta WHERE key >= ?1 AND key < ?2 ORDER BY key")?;
            let mut rows = stmt.query([start, end])?;
            while let Some(row) = rows.next()? {
                self.previous
                    .push(serde_json::from_str(&row.get::<_, String>(0)?)?);
            }
            self.checksum = self.digest()?;
            set_meta_tx(tx, PENDING_FACT, &serde_json::to_string(self)?)?;
        }
        Ok(())
    }

    pub(super) fn snapshots(&mut self, runner: &str) -> Result<Vec<(String, String)>> {
        let mut entries = Vec::new();
        let mut last = 0;
        for mut old in std::mem::take(&mut self.previous) {
            if old.sequence <= last
                || old.sequence >= self.sequence
                || old.commit != self.commit
                || !old.previous.is_empty()
                || old.format != FORMAT
                || old.digest()? != old.checksum
            {
                return err("format", "测试历史记录不完整或顺序错误");
            }
            last = old.sequence;
            entries.push((key(runner, &old.commit, last), serde_json::to_string(&old)?));
        }
        self.checksum = self.digest()?;
        entries.push((
            key(runner, &self.commit, self.sequence),
            serde_json::to_string(self)?,
        ));
        Ok(entries)
    }

    pub(super) fn fill(&mut self, db: &StateDb, round: &RoundPlan) -> Result<()> {
        let mut seen = BTreeSet::new();
        for a in &round.attempts {
            if seen.insert(a.id.clone()) {
                self.attempts.push((**a).clone());
            }
        }
        let blocks: BTreeMap<_, _> = db
            .list_blocks()?
            .into_iter()
            .map(|b| (b.block_key.clone(), b))
            .collect();
        for item in &mut self.items {
            let key = format!("last_attempt/{}", item.key);
            if let Some(current) = round.items.get(&item.key) {
                let required = item.required;
                *item = current.clone();
                item.required = required;
                if let Some(a) = self
                    .attempts
                    .iter()
                    .find(|a| Some(&a.id) == item.attempt.as_ref())
                {
                    db.set_meta(&key, &serde_json::to_string(&(item.clone(), a))?)?;
                }
            } else if let Some(previous) = db.get_meta(&key)? {
                let (previous, a): (Item, Attempt) = serde_json::from_str(&previous)?;
                if previous.definition == item.definition
                    && previous.complete
                    && blocks.contains_key(&item.key)
                    && !round.unverified.contains(&item.key)
                {
                    item.state = "carried".into();
                    item.complete = true;
                    item.attempt = previous.attempt;
                    item.first_bad = previous.first_bad;
                    item.confidence = previous.confidence;
                    if seen.insert(a.id.clone()) {
                        self.attempts.push(a);
                    }
                }
            }
            if let Some(first_bad) = item.first_bad.as_deref()
                && let Ok(rows) = db.list_block_failures(&item.key)
                && let Some(row) = rows
                    .iter()
                    .find(|r| r.culprit_commit.as_deref() == Some(first_bad))
            {
                item.change = row.culprit_change.clone();
            }
            if round.unverified.contains(&item.key) {
                item.complete = false;
            }
            if item.required
                && (!item.complete
                    || self.problems.is_empty()
                        && item.attempt.as_ref().is_some_and(|id| {
                            self.attempts
                                .iter()
                                .any(|a| a.id == *id && a.tests_status == "incomplete")
                        }))
            {
                self.settled = false;
            }
        }
        if self
            .attempts
            .iter()
            .any(|a| !a.complete && a.phase != "testing")
        {
            self.settled = false;
        }
        Ok(())
    }

    pub(super) fn valid(&self, config: &Config) -> bool {
        let expected = Self::new(config, &self.commit, self.sequence);
        if self.items.len() != expected.items.len() || self.settings.mode != expected.settings.mode
        {
            return false;
        }
        let attempts: BTreeMap<_, _> = self.attempts.iter().map(|a| (&a.id, a)).collect();
        if attempts.len() != self.attempts.len()
            || self.attempts.iter().any(|a| {
                !valid_id(&a.id)
                    || super::validate_id(&a.commit).is_err()
                    || super::validate_id(&a.main).is_err()
                    || a.command.is_empty()
                    || a.system.os.is_empty()
                    || a.system.arch.is_empty()
                    || a.log_sha256
                        .as_ref()
                        .is_none_or(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
                    || a.log_bytes.is_none()
            })
        {
            return false;
        }
        self.items
            .iter()
            .zip(expected.items)
            .all(|(item, expected)| {
                if item.key != expected.key
                    || item.command != expected.command
                    || item.definition != expected.definition
                    || item.paths != expected.paths
                    || item.report != expected.report
                    || item.required != expected.required
                {
                    return false;
                }
                if self.settled && item.required && !item.complete {
                    return false;
                }
                let Some(id) = &item.attempt else {
                    return !item.complete;
                };
                attempts.get(id).is_some_and(|a| {
                    (!item.complete || a.complete)
                        && (item.cached || item.state == "carried" || a.commit == self.commit)
                        && a.blocks.contains(&item.key)
                })
            })
    }
}

impl Conclusion {
    /// Only an actual single-block run of this exact commit can stand in
    /// for the local comparison. A settled round may still have skipped it.
    pub(crate) fn comparison(
        &self,
        config: &Config,
        unit: &TestUnit,
        command: &str,
        system: &aigit_plugin_kit::diagnostics::build::System,
    ) -> Option<Check> {
        if self.definition != evidence::config_def_for(config)
            || self.comparison_config.as_ref() != Some(&config.comparison_config)
            || self.environment != config.environment
        {
            return None;
        }
        let item = self.items.iter().find(|i| i.key == unit.key)?;
        if !item.complete
            || item.state == "carried"
            || item.command != unit.cmd
            || item.definition != evidence::unit_def(config, unit)
        {
            return None;
        }
        let attempt = self
            .attempts
            .iter()
            .find(|a| Some(&a.id) == item.attempt.as_ref())?;
        if attempt.commit != self.commit
            || attempt.main != self.commit
            || attempt.blocks != [unit.key.as_str()]
            || attempt.command != command
            || !attempt.complete
            || attempt.log_sha256.is_none()
            || attempt.log_bytes.is_none()
            || attempt.diagnostics.status != "complete"
            || attempt.report_error.is_some()
            || !system.matches(&attempt.system)
        {
            return None;
        }
        let (passed, diagnostics, culprit) = match attempt.state.as_str() {
            "pass" if item.state == "pass" && attempt.exit_code == Some(0) => {
                (true, Vec::new(), None)
            }
            "fail"
                if item.state == "failing"
                    && item.confidence == "diagnostics"
                    && attempt.exit_code.is_some_and(|c| c != 0)
                    && attempt.tests_status == "not_run" =>
            {
                (
                    false,
                    attempt.diagnostics.comparable.clone()?,
                    Some(item.first_bad.clone()?),
                )
            }
            _ => return None,
        };
        Some(Check {
            block: unit.key.clone(),
            command: command.into(),
            passed,
            diagnostics,
            culprit,
            ..Check::default()
        })
    }
}
