//! Whether a unit's recorded result still stands for the main under test.
//!
//! One rule decides it: a result stands only on an evaluation of the unit's
//! current definition whose inputs have not changed since. The definition is
//! what decides the outcome besides the files: command, paths, globals,
//! report globs and the dependency strategy. Each concluded evaluation records
//! it in `unit_defs`, in the same transaction as the block state. So:
//!
//! - a unit the mode needs that is new, redefined or recorded by an older
//!   aigit-test runs this round, even when main has not moved; a passing
//!   `@all` is no evidence for it;
//! - a failure of a whole-tree unit (`@all`) whose tree changed is not carried
//!   onto the new main: it is rechecked once, in this round;
//! - in `part` mode a passing `@all` stands in for named blocks only by the
//!   global convention (their own results stand, their inputs changed only
//!   through what sent the round to the suite); their records are not
//!   rewritten, and a named failure it did not test is rechecked;
//! - `--all` and `mode=all` verify the suite command only: named blocks are
//!   neither run nor rewritten, and the next `part` round selects against the
//!   last `part` round (`meta['part_tested']`), so what changed meanwhile is
//!   checked then;
//! - a recheck that times out concludes nothing: the old failure stays on its
//!   own commit, the unit is listed as unverified and its time-out is not
//!   cached, so the next round on any main rechecks it for real.

use crate::Result;
use crate::config::{Config, Mode, TestUnit};
use crate::engine::RunOpts;
use crate::git::Repo;
use crate::hash::{push_field, sha256_hex};
use crate::state::{BlockRecord, StateDb};
use rusqlite::{Transaction, params};
use std::collections::{BTreeMap, BTreeSet};

/// Bump when what makes up a definition changes (every unit reruns once).
const DEF_VERSION: &str = "def1";
/// Fingerprint of the whole configuration the last committed round ran under.
pub(crate) const META_CONFIG_DEF: &str = "config_def";
/// JSON list of unit keys whose failure the last round did not confirm.
pub(crate) const META_UNVERIFIED: &str = "unverified";
/// The main of the last round that settled every named block (`part` mode).
pub(crate) const META_PART_TESTED: &str = "part_tested";

/// Current and recorded definitions for one round, plus the units it reruns
/// only to verify a failure.
pub struct Evidence {
    defs: BTreeMap<String, String>,
    recorded: BTreeMap<String, String>,
    prev_unverified: BTreeSet<String>,
    mode: Mode,
    /// Units run only to recheck a failure: a time-out there concludes nothing.
    pub rechecks: BTreeSet<String>,
}

impl Evidence {
    pub fn load(db: &StateDb, config: &Config) -> Result<Self> {
        let defs = config_unit_defs(config);
        let mut stmt = db.conn().prepare("SELECT block_key, def FROM unit_defs")?;
        let recorded = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            defs,
            recorded,
            prev_unverified: unverified(db)?,
            mode: config.mode,
            rechecks: BTreeSet::new(),
        })
    }

    /// The current definition of `key`, recorded once it concludes this round.
    pub fn def(&self, key: &str) -> Option<&String> {
        self.defs.get(key)
    }

    /// No concluded result of the current definition.
    pub fn missing(&self, key: &str) -> bool {
        self.recorded.get(key) != self.defs.get(key)
    }

    /// Concluded under another definition: its bisect and JUnit baselines
    /// belong to that definition, not to this one.
    pub fn redefined(&self, key: &str) -> bool {
        self.recorded.contains_key(key) && self.missing(key)
    }

    /// The whole configuration's fingerprint: a round is due when it changed.
    pub fn config_def(&self) -> String {
        hash_config_def(self.mode, &self.defs)
    }

    /// True when a one-off `--all` run executes only `@all` under `mode=part`
    /// while named blocks have not yet been settled on `main`.
    pub fn part_unsettled(
        &self,
        config: &Config,
        part_tested: Option<&str>,
        main: &str,
        force_all: bool,
    ) -> bool {
        if !(force_all && config.mode == Mode::Part && config.suite_only(force_all)) {
            return false;
        }
        part_tested != Some(main)
            || config
                .all_blocks(false)
                .iter()
                .any(|u| self.missing(&u.key))
    }

    /// Add to `units` what this round must also run: a stale whole-tree or
    /// previously unverified failure, units required by `--fresh`, and units
    /// the mode needs that lack standing evidence.
    #[allow(clippy::too_many_arguments)]
    pub fn plan(
        &mut self,
        repo: &Repo,
        config: &Config,
        existing: &BTreeMap<String, BlockRecord>,
        units: &mut Vec<TestUnit>,
        main: &str,
        opts: RunOpts,
        cold_start: bool,
    ) -> Result<()> {
        let mut needed = config.required(opts.force_all);
        if cold_start && config.auto_blocks && !config.suite_only(opts.force_all) {
            for u in &mut needed {
                if u.key != "@all" {
                    u.whole_tree = true;
                }
            }
        }
        let suite_unsettled = existing.get("@all").is_some_and(|r| r.state != "ok");
        if suite_unsettled && let Some(suite) = config.suite() {
            needed.insert(0, suite);
        }
        for unit in needed {
            let already_planned = units.iter().any(|u| u.key == unit.key);
            let Some(rec) = existing.get(&unit.key).filter(|_| !self.missing(&unit.key)) else {
                if !already_planned {
                    units.push(unit);
                }
                continue;
            };
            let failing = rec.state != "ok";
            if already_planned {
                if failing {
                    self.rechecks.insert(unit.key.clone());
                }
                continue;
            }
            if opts.fresh {
                if failing {
                    self.rechecks.insert(unit.key.clone());
                }
                units.push(unit);
                continue;
            }
            if failing
                && (self.prev_unverified.contains(&unit.key)
                    || (unit.whole_tree && tree_changed(repo, rec, main)?))
            {
                self.rechecks.insert(unit.key.clone());
                units.push(unit);
            }
        }
        Ok(())
    }

    /// After `@all` passed: named failures not evaluated this round, to recheck.
    pub fn after_suite_pass(
        &mut self,
        config: &Config,
        existing: &BTreeMap<String, BlockRecord>,
        evaluated: &[TestUnit],
        cold_start: bool,
    ) -> Vec<TestUnit> {
        let unsettled = |u: &TestUnit| {
            !evaluated.iter().any(|e| e.key == u.key) && !no_failure(existing.get(&u.key))
        };
        let units: Vec<TestUnit> = config
            .all_blocks(cold_start && config.auto_blocks)
            .into_iter()
            .filter(unsettled)
            .collect();
        self.rechecks.extend(units.iter().map(|u| u.key.clone()));
        units
    }
}

fn config_unit_defs(config: &Config) -> BTreeMap<String, String> {
    config
        .units()
        .iter()
        .map(|u| (u.key.clone(), unit_def(config, u)))
        .collect()
}

fn hash_config_def(mode: Mode, defs: &BTreeMap<String, String>) -> String {
    let mut buf = Vec::new();
    push_field(&mut buf, mode.as_str());
    for (key, def) in defs {
        push_field(&mut buf, key);
        push_field(&mut buf, def);
    }
    sha256_hex(&buf)
}

/// Fingerprint of `config` without opening `state.db`.
pub(crate) fn config_def_for(config: &Config) -> String {
    hash_config_def(config.mode, &config_unit_defs(config))
}

/// Whether a block has no failure of its own on record.
fn no_failure(rec: Option<&BlockRecord>) -> bool {
    rec.is_none_or(|r| r.state == "ok")
}

/// Whether a round is due for `main`: it was not tested yet, a `part` round
/// has not yet settled `main`, or the configuration changed since the last round.
pub fn round_due(db: &StateDb, config: &Config, main: &str) -> Result<bool> {
    if db.get_meta("last_tested")?.as_deref() != Some(main) {
        return Ok(true);
    }
    if config.mode == Mode::Part
        && !config.blocks.is_empty()
        && db.get_meta(META_PART_TESTED)?.as_deref() != Some(main)
    {
        return Ok(true);
    }
    let ev = Evidence::load(db, config)?;
    Ok(db.get_meta(META_CONFIG_DEF)?.as_deref() != Some(ev.config_def().as_str()))
}

/// Unit keys left unverified by the last round.
pub fn unverified(db: &StateDb) -> Result<BTreeSet<String>> {
    let raw = db.get_meta(META_UNVERIFIED)?;
    Ok(raw
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

/// Persist one round's definitions, configuration fingerprint and
/// unverified units inside the round's transaction.
pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    defs: &BTreeMap<String, String>,
    pruned: &[String],
    config_def: &str,
    unverified: &BTreeSet<String>,
    part_tested: Option<&str>,
) -> Result<()> {
    if let Some(main) = part_tested {
        crate::state::set_meta_tx(tx, META_PART_TESTED, main)?;
    }
    for (key, def) in defs {
        tx.execute(
            "INSERT OR REPLACE INTO unit_defs(block_key, def) VALUES(?1, ?2)",
            params![key, def],
        )?;
    }
    for key in pruned {
        tx.execute("DELETE FROM unit_defs WHERE block_key=?1", [key])?;
    }
    crate::state::set_meta_tx(tx, META_CONFIG_DEF, config_def)?;
    if unverified.is_empty() {
        tx.execute("DELETE FROM meta WHERE key=?1", [META_UNVERIFIED])?;
    } else {
        let list = serde_json::to_string(unverified)?;
        crate::state::set_meta_tx(tx, META_UNVERIFIED, &list)?;
    }
    Ok(())
}

/// The definition fingerprint of `unit` (also part of its cache key).
pub(crate) fn unit_def(config: &Config, unit: &TestUnit) -> String {
    let mut buf = Vec::new();
    for field in [DEF_VERSION, &unit.key, &unit.cmd] {
        push_field(&mut buf, field);
    }
    let lists: [(&str, &[String]); 3] = if unit.key == "@all" {
        [("report", &unit.report), ("paths", &[]), ("global", &[])]
    } else {
        [
            ("report", &unit.report),
            ("paths", &unit.paths),
            ("global", &config.globals),
        ]
    };
    for (name, items) in lists {
        push_field(&mut buf, name);
        for item in items {
            push_field(&mut buf, item);
        }
    }
    if unit.key != "@all" {
        let strategy = match (config.auto_blocks, config.graph_check) {
            (false, _) => "paths",
            (true, false) => "auto",
            (true, true) => "auto+graph",
        };
        push_field(&mut buf, strategy);
    }
    sha256_hex(&buf)
}

fn tree_changed(repo: &Repo, rec: &BlockRecord, main: &str) -> Result<bool> {
    let Some(seen) = rec.last_tested_commit.as_deref() else {
        return Ok(true);
    };
    if seen == main {
        return Ok(false);
    }
    // A commit that is gone (history rewritten) has no tree to compare: changed.
    Ok(repo.tree_of(seen).ok() != Some(repo.tree_of(main)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BlockConfig;

    fn config() -> Config {
        let block = BlockConfig {
            name: "a".to_string(),
            cmd: "true".to_string(),
            paths: vec!["a/**".to_string()],
            report: vec![],
        };
        Config {
            mode: Mode::Part,
            cmd: Some("make test".to_string()),
            report: vec![],
            blocks: BTreeMap::from([("a".to_string(), block)]),
            globals: vec![],
            timeout_secs: 1800,
            jobs: 1,
            dir: "work".into(),
            alarm_after: 3,
            gone_days: 14,
            read_set: true,
            graph_check: true,
            auto_blocks: false,
            read_set_refresh_days: 7,
            read_set_refresh_runs: 50,
        }
    }

    fn defs(c: &Config) -> Vec<String> {
        c.units().iter().map(|u| unit_def(c, u)).collect()
    }

    #[test]
    fn definition_covers_what_decides_a_result_and_nothing_else() {
        let base = config();
        let [suite, block] = defs(&base).try_into().unwrap();
        let mut c = base.clone();
        (c.timeout_secs, c.jobs, c.alarm_after, c.read_set) = (5, 8, 1, false);
        c.mode = Mode::All;
        assert_eq!(
            defs(&c),
            [suite.clone(), block.clone()],
            "how it runs is not a definition"
        );

        let changed: [fn(&mut Config); 5] = [
            |c| c.blocks.get_mut("a").unwrap().cmd = "false".into(),
            |c| c.blocks.get_mut("a").unwrap().paths.push("b/**".into()),
            |c| c.blocks.get_mut("a").unwrap().report.push("r.xml".into()),
            |c| c.globals.push("Cargo.lock".into()),
            |c| c.auto_blocks = true,
        ];
        for change in changed {
            let mut c = base.clone();
            change(&mut c);
            let [s, b] = defs(&c).try_into().unwrap();
            assert_eq!(s, suite, "the suite does not depend on block settings");
            assert_ne!(b, block);
        }
        let mut c = base.clone();
        c.cmd = Some("make check".into());
        assert_ne!(defs(&c)[0], suite);
        assert_eq!(defs(&c)[1], block);
    }
}
