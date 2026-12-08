//! Configuration parsing (`aigit-test.*` in git config) and test-unit selection.

use crate::git::Repo;
use crate::{Result, err, glob, platform};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const DEFAULT_TIMEOUT_SECS: u64 = 1800;
pub const DEFAULT_ALARM_AFTER: u32 = 3;
pub const DEFAULT_GONE_DAYS: u32 = 14;

/// `aigit-test.mode`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Part,
    All,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Part => "part",
            Mode::All => "all",
        }
    }
}

/// One configured test block (`aigit-test.block.<name>.cmd` / `.paths` / `.report`).
#[derive(Debug, Clone)]
pub struct BlockConfig {
    pub name: String,
    pub cmd: String,
    pub paths: Vec<String>,
    pub report: Vec<String>,
}

/// Complete `aigit-test.*` configuration loaded from git config.
#[derive(Debug, Clone)]
pub struct Config {
    pub mode: Mode,
    pub cmd: Option<String>,
    pub report: Vec<String>,
    pub blocks: BTreeMap<String, BlockConfig>,
    pub globals: Vec<String>,
    pub timeout_secs: u64,
    pub jobs: usize,
    pub dir: PathBuf,
    pub alarm_after: u32,
    pub gone_days: u32,
    /// `aigit-test.readSet`: record what blocks read through `aigit-readfs`.
    pub read_set: bool,
    /// `aigit-test.graphCheck`: check blocks against the dependency graph.
    pub graph_check: bool,
}

/// A testable unit: either the whole-repo command (`aigit-test.cmd`) or a named block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestUnit {
    /// Internal stable key: `"@all"` for `aigit-test.cmd`, or `"block:<name>"` for a block.
    pub key: String,
    /// Human / JSON display name: `"all"` or `<name>`.
    pub name: String,
    /// Shell command to execute via `sh -c`.
    pub cmd: String,
    /// When true, cache key uses the entire tree OID instead of `paths + globals`.
    pub whole_tree: bool,
    /// Block dependency glob patterns (empty when `whole_tree` is true).
    pub paths: Vec<String>,
    /// JUnit XML report path globs relative to the test checkout directory (empty if unused).
    pub report: Vec<String>,
}

impl BlockConfig {
    /// The block as a unit. A block without paths depends on everything.
    fn unit(&self, whole_tree: bool) -> TestUnit {
        TestUnit {
            key: block_key(&self.name),
            name: self.name.clone(),
            cmd: self.cmd.clone(),
            whole_tree: whole_tree || self.paths.is_empty(),
            paths: self.paths.clone(),
            report: self.report.clone(),
        }
    }
}

/// How much of main changed since the last test run, for `Config::select`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectScope<'a> {
    /// First test run (no `last_tested`) or `--fresh`: run all blocks under their own cache keys.
    Initial,
    /// History was rewritten (`last_tested` is not on main's first-parent line): key on whole tree.
    Rewritten,
    /// Incremental diff along the first-parent line since `last_tested`.
    Changed(&'a [String]),
}

impl Config {
    /// Load `aigit-test.*` configuration strictly from git config (never from checked-out files).
    pub fn load(repo: &Repo) -> Result<Self> {
        let mut config = Config {
            mode: Mode::Part,
            cmd: None,
            report: Vec::new(),
            blocks: BTreeMap::new(),
            globals: Vec::new(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            jobs: platform::default_jobs(),
            dir: repo.state_dir.join("work"),
            alarm_after: DEFAULT_ALARM_AFTER,
            gone_days: DEFAULT_GONE_DAYS,
            read_set: true,
            graph_check: true,
        };
        let mut block_paths: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut block_reports: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (key, val) in repo.config_regexp(r"^aigit-test\.")? {
            let val = val.trim();
            if let Some(rest) = key.strip_prefix("aigit-test.block.") {
                let Some((name, raw_field)) = rest.rsplit_once('.') else {
                    continue;
                };
                let field = raw_field.to_ascii_lowercase();
                if !matches!(field.as_str(), "cmd" | "paths" | "report") {
                    continue;
                }
                if name.is_empty() {
                    return err("config", "配置错误：块名不能为空");
                }
                let (name, val) = (name.to_string(), val.to_string());
                if val.is_empty() {
                    continue;
                }
                match field.as_str() {
                    "cmd" => {
                        let block = BlockConfig {
                            name: name.clone(),
                            cmd: val,
                            paths: vec![],
                            report: vec![],
                        };
                        config.blocks.insert(name, block);
                    }
                    "paths" => block_paths.entry(name).or_default().push(val),
                    _ => block_reports.entry(name).or_default().push(val),
                }
                continue;
            }
            let positive = |key: &str| match val.parse::<u64>() {
                Ok(v) if v > 0 => Ok(v),
                _ => err(
                    "config",
                    format!("配置错误：{key} 必须是正整数（当前：{val:?}）"),
                ),
            };
            match key.to_ascii_lowercase().as_str() {
                "aigit-test.mode" => config.mode = parse_mode(val)?,
                "aigit-test.cmd" => config.cmd = (!val.is_empty()).then(|| val.to_string()),
                "aigit-test.report" if !val.is_empty() => config.report.push(val.to_string()),
                "aigit-test.global" if !val.is_empty() => config.globals.push(val.to_string()),
                "aigit-test.timeout" => config.timeout_secs = positive("aigit-test.timeout")?,
                "aigit-test.jobs" => config.jobs = positive("aigit-test.jobs")? as usize,
                "aigit-test.dir" if !val.is_empty() => config.dir = repo.repo_root.join(val),
                "aigit-test.alarmafter" => {
                    config.alarm_after = positive("aigit-test.alarmAfter")? as u32;
                }
                "aigit-test.readset" => config.read_set = parse_bool("aigit-test.readSet", val)?,
                "aigit-test.graphcheck" => {
                    config.graph_check = parse_bool("aigit-test.graphCheck", val)?;
                }
                "aigit-test.gonedays" => {
                    config.gone_days = positive("aigit-test.goneDays")? as u32;
                }
                _ => {}
            }
        }
        for (name, paths) in block_paths {
            let Some(block) = config.blocks.get_mut(&name) else {
                return err(
                    "config",
                    format!("配置错误：块 {name} 配了 paths，但没有配 aigit-test.block.{name}.cmd"),
                );
            };
            block.paths = paths;
        }
        for (name, report) in block_reports {
            let Some(block) = config.blocks.get_mut(&name) else {
                return err(
                    "config",
                    format!(
                        "配置错误：块 {name} 配了 report，但没有配 aigit-test.block.{name}.cmd"
                    ),
                );
            };
            block.report = report;
        }
        Ok(config)
    }

    /// True if either `aigit-test.cmd` or at least one block command is configured.
    pub fn is_configured(&self) -> bool {
        self.cmd.is_some() || !self.blocks.is_empty()
    }

    /// Whether landings get tested in the background: configured and not `mode=off`.
    pub fn is_active(&self) -> bool {
        self.mode != Mode::Off && self.is_configured()
    }

    /// Whether `block_key` (`"@all"` or `"block:<name>"`) is still present in
    /// the current git configuration.
    pub fn has_unit_key(&self, key: &str) -> bool {
        if key == "@all" {
            self.cmd.is_some()
        } else if let Some(name) = key.strip_prefix("block:") {
            self.blocks.contains_key(name)
        } else {
            false
        }
    }

    /// The full suite: `aigit-test.cmd` if set, otherwise all blocks.
    fn full(&self, whole_tree: bool) -> Vec<TestUnit> {
        let Some(cmd) = &self.cmd else {
            return self.blocks.values().map(|b| b.unit(whole_tree)).collect();
        };
        vec![TestUnit {
            key: "@all".to_string(),
            name: "all".to_string(),
            cmd: cmd.clone(),
            whole_tree: true,
            paths: vec![],
            report: self.report.clone(),
        }]
    }

    /// Decide which units to run for a main commit. Units are keyed on the
    /// whole tree whenever `force_all`, `mode=all`, history was rewritten,
    /// no blocks are configured, or a changed path falls outside all blocks.
    pub fn select(&self, force_all: bool, scope: SelectScope<'_>) -> Vec<TestUnit> {
        if force_all || self.blocks.is_empty() || self.mode == Mode::All {
            return self.full(true);
        }
        let paths = match scope {
            SelectScope::Initial => return self.full(false),
            SelectScope::Rewritten => return self.full(true),
            SelectScope::Changed(paths) => paths,
        };
        let mut hit = BTreeMap::new();
        for path in paths {
            if glob::matches_any(&self.globals, path) {
                return self.full(false);
            }
            let mut matched = false;
            for (name, block) in &self.blocks {
                if glob::matches_any(&block.paths, path) {
                    matched = true;
                    hit.insert(name, block);
                }
            }
            if !matched {
                return self.full(true);
            }
        }
        hit.into_values().map(|b| b.unit(false)).collect()
    }
}

pub fn block_key(name: &str) -> String {
    format!("block:{name}")
}

/// A git config boolean (`git config --type=bool` reads the same words).
fn parse_bool(key: &str, raw: &str) -> Result<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Ok(true),
        "false" | "no" | "off" | "0" => Ok(false),
        _ => err(
            "config",
            format!("配置错误：{key} 要写 true 或 false（当前：{raw:?}）"),
        ),
    }
}

fn parse_mode(raw: &str) -> Result<Mode> {
    match raw.to_ascii_lowercase().as_str() {
        "off" => Ok(Mode::Off),
        "part" => Ok(Mode::Part),
        "all" => Ok(Mode::All),
        other => err(
            "config",
            format!("配置错误：aigit-test.mode 不能是 {other:?}（只支持 off、part、all）"),
        ),
    }
}
