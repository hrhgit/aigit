//! Configuration parsing (`aigit-test.*` in git config) and test-unit selection.

use crate::auto::AutoSelection;
use crate::git::Repo;
use crate::{Result, err, glob, platform};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const DEFAULT_TIMEOUT_SECS: u64 = 1800;
pub const DEFAULT_ALARM_AFTER: u32 = 3;
pub const DEFAULT_GONE_DAYS: u32 = 14;
pub const DEFAULT_READ_SET_REFRESH_DAYS: u32 = 7;
pub const DEFAULT_READ_SET_REFRESH_RUNS: u64 = 50;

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
    /// Optional command prefix (`aigit-test.block.<name>.merge`) shared across blocks
    /// to combine passing runs into a single command invocation.
    pub merge: Option<String>,
}

/// Complete `aigit-test.*` configuration loaded from git config.
#[derive(Debug, Clone)]
pub struct Config {
    pub(crate) fast_commands: BTreeMap<String, String>,
    pub(crate) fingerprint: String,
    pub(crate) comparison_config: String,
    pub mode: Mode,
    pub runner: Option<String>,
    pub environment: String,
    pub cmd: Option<String>,
    pub report: Vec<String>,
    pub blocks: BTreeMap<String, BlockConfig>,
    pub globals: Vec<String>,
    /// `aigit-test.ignore`: path globs skipped when unmatched by globals and block paths.
    pub ignores: Vec<String>,
    pub timeout_secs: u64,
    pub jobs: usize,
    /// `aigit-test.env`: extra variables for the test commands on this machine.
    pub env: Vec<(String, String)>,
    pub dir: PathBuf,
    pub alarm_after: u32,
    pub gone_days: u32,
    /// `aigit-test.readSet`: record what blocks read through `aigit-readfs`.
    pub read_set: bool,
    /// `aigit-test.graphCheck`: check blocks against the dependency graph.
    pub graph_check: bool,
    /// `aigit-test.autoBlocks`: auto-select blocks & key cache using read sets + graph.
    pub auto_blocks: bool,
    /// `aigit-test.readSetRefreshDays`: max days between clean-build read-set rebuilds (`0` off).
    pub read_set_refresh_days: u32,
    /// `aigit-test.readSetRefreshRuns`: max incremental rounds between clean rebuilds (`0` off).
    pub read_set_refresh_runs: u64,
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
    /// Optional `(prefix, args)` for combining compatible blocks into one invocation.
    pub merge: Option<(String, String)>,
}

impl BlockConfig {
    /// The block as a unit. When `auto_blocks` is off, a block without paths
    /// depends on everything; when on, its read set & graph define its scope.
    fn unit(&self, whole_tree: bool, auto_blocks: bool) -> TestUnit {
        let merge = self.merge.as_deref().and_then(|prefix| {
            self.cmd
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix(|c: char| c.is_ascii_whitespace()))
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|args| (prefix.to_string(), args.to_string()))
        });
        TestUnit {
            key: block_key(&self.name),
            name: self.name.clone(),
            cmd: self.cmd.clone(),
            whole_tree: whole_tree || (!auto_blocks && self.paths.is_empty()),
            paths: self.paths.clone(),
            report: self.report.clone(),
            merge,
        }
    }
}

/// How much of main changed since the last test run, for `Config::select`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectScope<'a> {
    /// First test run (no `last_tested`) or `--fresh`: run all blocks under their own cache keys.
    Initial,
    /// History was rewritten (`last_tested` is not an ancestor of main): key on whole tree.
    Rewritten,
    /// Incremental diff since `last_tested` (an ancestor of main).
    Changed(&'a [String]),
}

impl Config {
    pub fn receives(&self) -> bool {
        self.runner.as_deref().is_some_and(|id| id != "self")
    }

    /// Load `aigit-test.*` configuration strictly from git config (never from checked-out files).
    pub fn load(repo: &Repo) -> Result<Self> {
        let fields = repo.config_regexp(r"^aigit-test\.")?;
        let mut config = Config {
            fast_commands: BTreeMap::new(),
            fingerprint: aigit_plugin_kit::diagnostics::fingerprint(&fields)?,
            comparison_config: aigit_plugin_kit::diagnostics::fingerprint(
                &fields
                    .iter()
                    .filter(|(key, _)| {
                        !matches!(key.as_str(), "aigit-test.runner" | "aigit-test.dir")
                    })
                    .cloned()
                    .collect::<Vec<_>>(),
            )?,
            mode: Mode::Part,
            runner: None,
            environment: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            cmd: None,
            report: Vec::new(),
            blocks: BTreeMap::new(),
            globals: Vec::new(),
            ignores: Vec::new(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            jobs: platform::default_jobs(),
            env: Vec::new(),
            dir: repo.state_dir.join("work"),
            alarm_after: DEFAULT_ALARM_AFTER,
            gone_days: DEFAULT_GONE_DAYS,
            read_set: true,
            graph_check: true,
            auto_blocks: false,
            read_set_refresh_days: DEFAULT_READ_SET_REFRESH_DAYS,
            read_set_refresh_runs: DEFAULT_READ_SET_REFRESH_RUNS,
        };
        let mut environment = None;
        let mut block_paths: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut block_reports: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut block_merges: BTreeMap<String, String> = BTreeMap::new();
        for (key, val) in fields {
            let val = val.trim();
            if let Some(rest) = key.strip_prefix("aigit-test.block.") {
                if let Some(name) = rest.strip_suffix(".fastcmd") {
                    config
                        .fast_commands
                        .insert(format!("block:{name}"), val.into());
                    continue;
                }
                parse_block_entry(
                    rest,
                    val,
                    &mut config.blocks,
                    &mut block_paths,
                    &mut block_reports,
                    &mut block_merges,
                )?;
                continue;
            }
            let positive = |key: &str| parse_u64(key, val, true);
            let non_negative = |key: &str| parse_u64(key, val, false);
            match key.to_ascii_lowercase().as_str() {
                "aigit-test.fastcmd" => {
                    config.fast_commands.insert("@all".into(), val.into());
                }
                "aigit-test.mode" => config.mode = parse_mode(val)?,
                "aigit-test.runner" => config.runner = crate::shared::parse_runner(val)?,
                "aigit-test.environment" if !val.is_empty() => environment = Some(val.to_string()),
                "aigit-test.cmd" => config.cmd = (!val.is_empty()).then(|| val.to_string()),
                "aigit-test.report" if !val.is_empty() => config.report.push(val.to_string()),
                "aigit-test.global" if !val.is_empty() => config.globals.push(val.to_string()),
                "aigit-test.ignore" if !val.is_empty() => config.ignores.push(val.to_string()),
                "aigit-test.timeout" => config.timeout_secs = positive("aigit-test.timeout")?,
                "aigit-test.jobs" => config.jobs = positive("aigit-test.jobs")? as usize,
                "aigit-test.env" => match val.split_once('=') {
                    Some((name, value)) if !name.trim().is_empty() => {
                        config.env.push((name.trim().into(), value.into()));
                    }
                    _ => {
                        return err(
                            "config",
                            format!("aigit-test.env 要写成 名字=值，不是 {val:?}"),
                        );
                    }
                },
                "aigit-test.dir" if !val.is_empty() => config.dir = repo.repo_root.join(val),
                "aigit-test.alarmafter" => {
                    config.alarm_after = positive("aigit-test.alarmAfter")? as u32;
                }
                "aigit-test.readset" => config.read_set = parse_bool("aigit-test.readSet", val)?,
                "aigit-test.graphcheck" => {
                    config.graph_check = parse_bool("aigit-test.graphCheck", val)?;
                }
                "aigit-test.autoblocks" => {
                    config.auto_blocks = parse_bool("aigit-test.autoBlocks", val)?;
                }
                "aigit-test.readsetrefreshdays" => {
                    config.read_set_refresh_days =
                        non_negative("aigit-test.readSetRefreshDays")? as u32;
                }
                "aigit-test.readsetrefreshruns" => {
                    config.read_set_refresh_runs = non_negative("aigit-test.readSetRefreshRuns")?;
                }
                "aigit-test.gonedays" => {
                    config.gone_days = positive("aigit-test.goneDays")? as u32;
                }
                _ => {}
            }
        }
        if let Some(runner) = config.runner.take() {
            let me = crate::shared::own_machine(repo)?;
            // 没写环境时用运行机的机器号，各机算出来的都一样。
            let (runner, id) = match runner == "self" || runner == me {
                true => ("self".into(), me),
                false => (runner.clone(), runner),
            };
            config.runner = Some(runner);
            config.environment = id;
        }
        if let Some(environment) = environment {
            config.environment = environment;
        }
        attach_block_lists(&mut config.blocks, block_paths, "paths")?;
        attach_block_lists(&mut config.blocks, block_reports, "report")?;
        attach_block_merges(&mut config.blocks, block_merges)?;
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

    /// All configured named blocks (used by auto-blocks cold start and clean refresh).
    pub fn all_blocks(&self, whole_tree: bool) -> Vec<TestUnit> {
        self.blocks
            .values()
            .map(|b| b.unit(whole_tree, self.auto_blocks))
            .collect()
    }

    /// The whole-suite unit `@all` (`aigit-test.cmd`), if configured.
    pub fn suite(&self) -> Option<TestUnit> {
        let cmd = self.cmd.as_ref()?;
        Some(TestUnit {
            key: "@all".to_string(),
            name: "all".to_string(),
            cmd: cmd.clone(),
            whole_tree: true,
            paths: vec![],
            report: self.report.clone(),
            merge: None,
        })
    }

    /// Every configured unit: `@all` if set, then each named block.
    pub fn units(&self) -> Vec<TestUnit> {
        let mut units: Vec<TestUnit> = self.suite().into_iter().collect();
        units.extend(self.all_blocks(false));
        units
    }

    /// The units whose results make up a conclusion: the full suite under
    /// `all`, `--all` or without blocks; every named block under `part`.
    pub fn required(&self, force_all: bool) -> Vec<TestUnit> {
        if force_all || self.blocks.is_empty() || self.mode == Mode::All {
            self.full(true)
        } else {
            self.all_blocks(false)
        }
    }

    /// `--all` or `mode=all` with both a suite command and named blocks: the
    /// round verifies the suite command only and leaves named blocks alone.
    pub fn suite_only(&self, force_all: bool) -> bool {
        (force_all || self.mode == Mode::All) && self.cmd.is_some() && !self.blocks.is_empty()
    }

    /// The full suite: `aigit-test.cmd` if set, otherwise all blocks.
    fn full(&self, whole_tree: bool) -> Vec<TestUnit> {
        match self.suite() {
            Some(suite) => vec![suite],
            None => self.all_blocks(whole_tree),
        }
    }

    /// Decide which units to run for a main commit (manual `paths` mode).
    pub fn select(&self, force_all: bool, scope: SelectScope<'_>) -> Vec<TestUnit> {
        self.select_with_auto(force_all, scope, None)
    }

    /// Decide which units to run for a main commit, optionally incorporating
    /// automatic dependency sets (`aigit-test.autoBlocks = true`).
    pub fn select_with_auto(
        &self,
        force_all: bool,
        scope: SelectScope<'_>,
        auto: Option<&AutoSelection>,
    ) -> Vec<TestUnit> {
        if force_all || self.blocks.is_empty() || self.mode == Mode::All {
            return self.full(true);
        }
        let is_auto = auto.is_some();
        let paths = match scope {
            SelectScope::Initial => {
                if let Some(a) = auto {
                    return self.all_blocks(a.cold_start);
                }
                return self.full(false);
            }
            SelectScope::Rewritten => {
                return if auto.is_some_and(|a| a.cold_start) {
                    self.all_blocks(true)
                } else {
                    self.full(true)
                };
            }
            SelectScope::Changed(paths) => paths,
        };
        if paths.is_empty() {
            return Vec::new();
        }
        if let Some(a) = auto {
            if a.cold_start {
                return self.all_blocks(true);
            }
            if a.has_unknown_change {
                return self.full(true);
            }
        }
        let mut hit = BTreeMap::new();
        for path in paths {
            if glob::matches_any(&self.globals, path) {
                return self.full(false);
            }
            let mut matched = false;
            for (name, block) in &self.blocks {
                let in_paths = glob::matches_any(&block.paths, path);
                let in_auto = auto
                    .and_then(|a| a.extra_deps.get(name))
                    .is_some_and(|deps| deps.contains(path));
                if in_paths || in_auto {
                    matched = true;
                    hit.insert(name, block);
                }
            }
            if !matched {
                if glob::matches_any(&self.ignores, path) {
                    continue;
                }
                return self.full(true);
            }
        }
        hit.into_values().map(|b| b.unit(false, is_auto)).collect()
    }

    /// True if `path` is ignored and not explicitly claimed by `globals` or any block's `paths`.
    pub fn is_ignored_only(&self, path: &str) -> bool {
        glob::matches_any(&self.ignores, path)
            && !glob::matches_any(&self.globals, path)
            && !self
                .blocks
                .values()
                .any(|b| glob::matches_any(&b.paths, path))
    }
}

fn parse_block_entry(
    rest: &str,
    val: &str,
    blocks: &mut BTreeMap<String, BlockConfig>,
    block_paths: &mut BTreeMap<String, Vec<String>>,
    block_reports: &mut BTreeMap<String, Vec<String>>,
    block_merges: &mut BTreeMap<String, String>,
) -> Result<()> {
    let Some((name, raw_field)) = rest.rsplit_once('.') else {
        return Ok(());
    };
    let field = raw_field.to_ascii_lowercase();
    if !matches!(field.as_str(), "cmd" | "paths" | "report" | "merge") {
        return Ok(());
    }
    if name.is_empty() {
        return err("config", "配置错误：块名不能为空");
    }
    if val.is_empty() {
        return Ok(());
    }
    let (name, val) = (name.to_string(), val.to_string());
    match field.as_str() {
        "cmd" => {
            blocks.insert(
                name.clone(),
                BlockConfig {
                    name,
                    cmd: val,
                    paths: vec![],
                    report: vec![],
                    merge: None,
                },
            );
        }
        "paths" => block_paths.entry(name).or_default().push(val),
        "merge" => {
            block_merges.insert(name, val);
        }
        _ => block_reports.entry(name).or_default().push(val),
    }
    Ok(())
}

fn attach_block_merges(
    blocks: &mut BTreeMap<String, BlockConfig>,
    merges: BTreeMap<String, String>,
) -> Result<()> {
    for (name, prefix) in merges {
        let Some(block) = blocks.get_mut(&name) else {
            return err(
                "config",
                format!("配置错误：块 {name} 配了 merge，但没有配 aigit-test.block.{name}.cmd"),
            );
        };
        let tail = block
            .cmd
            .strip_prefix(prefix.as_str())
            .and_then(|s| s.strip_prefix(|c: char| c.is_ascii_whitespace()))
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let Some(tail) = tail else {
            return err(
                "config",
                format!(
                    "配置错误：块 {name} 的 cmd（{:?}）必须以 merge（{prefix:?}）开头并带参数",
                    block.cmd
                ),
            );
        };
        if tail.contains([';', '|', '&', '>', '<', '`', '\n', '\r']) || tail.contains("$(") {
            return err(
                "config",
                format!(
                    "配置错误：块 {name} 的 cmd 参数含 shell 组合符号，不能用于 merge：{tail:?}"
                ),
            );
        }
        block.merge = Some(prefix);
    }
    Ok(())
}

fn attach_block_lists(
    blocks: &mut BTreeMap<String, BlockConfig>,
    lists: BTreeMap<String, Vec<String>>,
    field: &str,
) -> Result<()> {
    for (name, items) in lists {
        let Some(block) = blocks.get_mut(&name) else {
            return err(
                "config",
                format!("配置错误：块 {name} 配了 {field}，但没有配 aigit-test.block.{name}.cmd"),
            );
        };
        if field == "paths" {
            block.paths = items;
        } else {
            block.report = items;
        }
    }
    Ok(())
}

fn parse_u64(key: &str, val: &str, positive_only: bool) -> Result<u64> {
    match val.parse::<u64>() {
        Ok(v) if !positive_only || v > 0 => Ok(v),
        _ => {
            let kind = if positive_only {
                "正整数"
            } else {
                "非负整数"
            };
            err(
                "config",
                format!("配置错误：{key} 必须是{kind}（当前：{val:?}）"),
            )
        }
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
