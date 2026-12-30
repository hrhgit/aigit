//! Whether a unit's recorded result still stands for the main under test.
//!
//! One rule decides it: a result stands only on an evaluation of the unit's
//! current definition whose inputs have not changed since. The definition is
//! what decides the outcome besides the files: command, paths, globals,
//! report globs and the dependency strategy. Each concluded evaluation records
//! it in `unit_defs`, in the same transaction as the block state. So:
//!
//! - a required unit with no evidence for its current definition runs this
//!   round, even when main has not moved; a passing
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
/// The main and definition whose completed automatic supplement used the budget.
pub(crate) const META_AUTO_RETRY: &str = "auto_retry";

pub(crate) fn retry_identity(main: &str, config: &Config) -> String {
    let mut buf = Vec::new();
    push_field(&mut buf, main);
    push_field(&mut buf, &config_def_for(config));
    for (k, v) in &config.env {
        push_field(&mut buf, k);
        push_field(&mut buf, v);
    }
    sha256_hex(&buf)
}

/// The main of the last round that settled every named block (`part` mode).
pub(crate) const META_PART_TESTED: &str = "part_tested";

/// Current and recorded definitions for one round, plus the units it reruns
/// only to verify a failure.
pub struct Evidence {
    defs: BTreeMap<String, String>,
    recorded: BTreeMap<String, String>,
    prev_unverified: BTreeSet<String>,
    pending_blocks: BTreeSet<String>,
    part_tested: Option<String>,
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
        let mut pstmt = db.conn().prepare(
            "SELECT DISTINCT block_key FROM failures WHERE source='full' AND searched=0",
        )?;
        let pending_blocks: BTreeSet<String> = pstmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            defs,
            recorded,
            prev_unverified: unverified(db)?,
            pending_blocks,
            part_tested: db.get_meta(META_PART_TESTED)?,
            mode: config.mode,
            rechecks: BTreeSet::new(),
        })
    }

    /// The main commit settled by the last `part` round (`meta['part_tested']`), if any.
    pub fn part_tested(&self) -> Option<&str> {
        self.part_tested.as_deref()
    }

    /// The current definition of `key`, recorded once it concludes this round.
    pub fn def(&self, key: &str) -> Option<&String> {
        self.defs.get(key)
    }

    /// No concluded result of the current definition.
    pub fn missing(&self, key: &str) -> bool {
        self.recorded.get(key) != self.defs.get(key)
    }

    /// The whole configuration's fingerprint: a round is due when it changed.
    pub fn config_def(&self) -> String {
        hash_config_def(self.mode, &self.defs)
    }

    /// True if any unit required by this round's scope lacks standing evidence
    /// for its current definition.
    pub fn required_missing(&self, config: &Config, force_all: bool) -> bool {
        config
            .required(force_all)
            .iter()
            .any(|u| self.missing(&u.key))
    }

    /// True when `part` mode's named-block scope has not yet been settled on
    /// `main`: either no `part` round has settled `main` yet, or some named
    /// block lacks standing evidence for its current definition.
    pub fn part_scope_unsettled(&self, config: &Config, main: &str) -> bool {
        config.mode == Mode::Part
            && !config.blocks.is_empty()
            && (self.part_tested.as_deref() != Some(main) || self.required_missing(config, false))
    }

    /// True when a one-off `--all` run executes only `@all` under `mode=part`
    /// while the `part` scope on `main` is still unsettled.
    pub fn part_unsettled(&self, config: &Config, main: &str, force_all: bool) -> bool {
        force_all && config.suite_only(force_all) && self.part_scope_unsettled(config, main)
    }

    /// Whether an unrun named block's recorded conclusion stands on `main`:
    /// its current definition has evidence, it was not left unverified by the
    /// previous round, and either it ran directly on `main` or a `part` round
    /// settled `main` (carrying unchanged blocks forward).
    pub fn block_stands_on(&self, rec: &BlockRecord, main: &str) -> bool {
        !self.missing(&rec.block_key)
            && !self.prev_unverified.contains(&rec.block_key)
            && (rec.last_tested_commit.as_deref() == Some(main)
                || self.part_tested.as_deref() == Some(main))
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
        if suite_unsettled
            && !needed.iter().any(|u| u.key == "@all")
            && let Some(suite) = config.suite()
        {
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
            if self.prev_unverified.contains(&unit.key)
                || self.pending_blocks.contains(&unit.key)
                || (failing
                    && (rec.timed_out || (unit.whole_tree && tree_changed(repo, rec, main)?)))
            {
                if failing {
                    self.rechecks.insert(unit.key.clone());
                }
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

/// Whether a background round is due for `main`: it was not tested yet, a `part`
/// round has not yet settled `main`, any required unit lacks current-definition
/// evidence, or the configuration changed since the last round.
pub fn round_due(db: &StateDb, config: &Config, main: &str) -> Result<bool> {
    if db.get_meta("last_tested")?.as_deref() != Some(main) {
        return Ok(true);
    }
    if db.any_pending_full_failures(config)? {
        return Ok(true);
    }
    let ev = Evidence::load(db, config)?;
    if ev.part_scope_unsettled(config, main) || ev.required_missing(config, false) {
        return Ok(true);
    }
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
    // The runner's cache and the receiving machine must agree on the environment.
    if config.runner.is_some() {
        push_field(&mut buf, "environment");
        push_field(&mut buf, &config.environment);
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
    if let Some(rerun) = &unit.rerun {
        push_field(&mut buf, "rerun");
        push_field(&mut buf, rerun);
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
            rerun: None,
            merge: None,
        };
        Config {
            global_fast_blocks: BTreeSet::new(),
            fast_commands: BTreeMap::new(),
            share_fast: false,
            isolate_fast_cargo: false,
            fingerprint: String::new(),
            comparison_config: String::new(),
            runner: None,
            environment: String::new(),
            mode: Mode::Part,
            cmd: Some("make test".to_string()),
            report: vec![],
            rerun: None,
            blocks: BTreeMap::from([("a".to_string(), block)]),
            globals: vec![],
            ignores: vec![],
            timeout_secs: 1800,
            jobs: 1,
            env: vec![],
            packages_cmd: String::new(),
            dir: "work".into(),
            alarm_after: 3,
            gone_days: 14,
            rest_hours: 0,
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
        c.rest_hours = 6;
        c.mode = Mode::All;
        assert_eq!(
            defs(&c),
            [suite.clone(), block.clone()],
            "how it runs is not a definition"
        );

        let changed: [fn(&mut Config); 6] = [
            |c| c.blocks.get_mut("a").unwrap().cmd = "false".into(),
            |c| c.blocks.get_mut("a").unwrap().paths.push("b/**".into()),
            |c| c.blocks.get_mut("a").unwrap().report.push("r.xml".into()),
            |c| c.blocks.get_mut("a").unwrap().rerun = Some("run {name}".into()),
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

    fn temp_db(tag: &str) -> (std::path::PathBuf, StateDb) {
        let dir = std::env::temp_dir().join(format!("aigit-test-ev-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = StateDb::open(&dir).unwrap();
        (dir, db)
    }

    #[test]
    fn round_due_matches_mode_scope_without_looping() {
        let (dir, db) = temp_db("round-due");
        let base = config();
        let main = "c1";
        let ev0 = Evidence::load(&db, &base).unwrap();
        let tx = db.immediate_tx().unwrap();
        let all_def = BTreeMap::from([("@all".to_string(), ev0.def("@all").unwrap().clone())]);
        commit_tx(
            &tx,
            &all_def,
            &[],
            &ev0.config_def(),
            &BTreeSet::new(),
            Some(main),
        )
        .unwrap();
        crate::state::set_meta_tx(&tx, "last_tested", main).unwrap();
        tx.commit().unwrap();

        // `part` needs `block:a`, even though `last_tested`, `part_tested`, and `config_def` match.
        assert!(round_due(&db, &base, main).unwrap());

        // `mode=all` only needs `@all`, so missing `block:a` must NOT re-trigger `_worker`.
        let mut all_mode = base.clone();
        all_mode.mode = Mode::All;
        let all_cfg = config_def_for(&all_mode);
        db.set_meta(META_CONFIG_DEF, &all_cfg).unwrap();
        assert!(!round_due(&db, &all_mode, main).unwrap());

        // `mode=part` only needs named blocks, so missing `@all` must NOT re-trigger `_worker`.
        let tx = db.immediate_tx().unwrap();
        let blk_def =
            BTreeMap::from([("block:a".to_string(), ev0.def("block:a").unwrap().clone())]);
        commit_tx(
            &tx,
            &blk_def,
            &["@all".to_string()],
            &ev0.config_def(),
            &BTreeSet::new(),
            Some(main),
        )
        .unwrap();
        tx.commit().unwrap();
        assert!(!round_due(&db, &base, main).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn block_stands_on_requires_current_def_verified_and_settled_main() {
        let base = config();
        let defs = config_unit_defs(&base);
        let mut rec = BlockRecord::new_ok("block:a".into(), "a".into());
        rec.state = "failing".into();
        rec.last_tested_commit = Some("c1".into());

        let mut ev = Evidence {
            defs: defs.clone(),
            recorded: defs,
            prev_unverified: BTreeSet::new(),
            pending_blocks: BTreeSet::new(),
            part_tested: Some("c2".into()),
            mode: Mode::Part,
            rechecks: BTreeSet::new(),
        };
        assert!(ev.block_stands_on(&rec, "c1"), "directly tested on c1");
        assert!(
            ev.block_stands_on(&rec, "c2"),
            "carried over via part_tested=c2"
        );
        assert!(!ev.block_stands_on(&rec, "c3"), "unsettled c3");

        ev.prev_unverified.insert("block:a".into());
        assert!(
            !ev.block_stands_on(&rec, "c2"),
            "prior timeout stays unverified"
        );
        ev.prev_unverified.clear();

        ev.recorded.remove("block:a");
        assert!(!ev.block_stands_on(&rec, "c1"), "missing definition");
        assert!(!ev.block_stands_on(&rec, "c2"), "redefined block");
    }
}
