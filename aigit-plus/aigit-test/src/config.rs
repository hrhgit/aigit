//! Configuration parsing (`aigit-test.*` in git config) and test-unit selection.

use crate::git::Repo;
use crate::{Result, err, glob, platform};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const DEFAULT_TIMEOUT_SECS: u64 = 1800;
pub const DEFAULT_ALERT_AFTER: u32 = 3;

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

/// One configured test block (`aigit-test.block.<name>.cmd` / `.paths`).
#[derive(Debug, Clone)]
pub struct BlockConfig {
    pub name: String,
    pub cmd: String,
    pub paths: Vec<String>,
}

/// Complete `aigit-test.*` configuration loaded from git config.
#[derive(Debug, Clone)]
pub struct Config {
    pub mode: Mode,
    pub cmd: Option<String>,
    pub blocks: BTreeMap<String, BlockConfig>,
    pub globals: Vec<String>,
    pub timeout_secs: u64,
    pub jobs: usize,
    pub dir: PathBuf,
    pub alert_after: u32,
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
}

/// Selection outcome for a single main commit.
#[derive(Debug, Clone)]
pub struct Plan {
    pub units: Vec<TestUnit>,
    pub full_run: bool,
    pub reason: String,
}

impl Config {
    /// Load `aigit-test.*` configuration strictly from git config (never from checked-out files).
    pub fn load(repo: &Repo) -> Result<Self> {
        let entries = repo.config_regexp(r"^aigit-test\.")?;
        let mut mode = Mode::Part;
        let mut cmd: Option<String> = None;
        let mut globals: Vec<String> = Vec::new();
        let mut timeout_secs = DEFAULT_TIMEOUT_SECS;
        let mut jobs = platform::default_jobs();
        let mut dir = repo.state_dir.join("work");
        let mut alert_after = DEFAULT_ALERT_AFTER;

        let mut block_cmds: BTreeMap<String, String> = BTreeMap::new();
        let mut block_paths: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for (raw_key, raw_val) in entries {
            let val = raw_val.trim();
            if let Some(rest) = raw_key.strip_prefix("aigit-test.block.") {
                parse_block_entry(rest, val, &mut block_cmds, &mut block_paths)?;
                continue;
            }
            match raw_key.to_ascii_lowercase().as_str() {
                "aigit-test.mode" => mode = parse_mode(val)?,
                "aigit-test.cmd" => cmd = (!val.is_empty()).then(|| val.to_string()),
                "aigit-test.global" if !val.is_empty() => globals.push(val.to_string()),
                "aigit-test.timeout" => {
                    timeout_secs = parse_positive_u64("aigit-test.timeout", val)?
                }
                "aigit-test.jobs" => jobs = parse_positive_u64("aigit-test.jobs", val)? as usize,
                "aigit-test.dir" if !val.is_empty() => {
                    let p = PathBuf::from(val);
                    dir = if p.is_absolute() {
                        p
                    } else {
                        repo.repo_root.join(p)
                    };
                }
                "aigit-test.alertafter" => {
                    alert_after = parse_positive_u64("aigit-test.alertAfter", val)? as u32;
                }
                _ => {}
            }
        }

        let blocks = build_blocks(block_cmds, block_paths)?;

        Ok(Self {
            mode,
            cmd,
            blocks,
            globals,
            timeout_secs,
            jobs,
            dir,
            alert_after,
        })
    }

    /// True if either `aigit-test.cmd` or at least one block command is configured.
    pub fn is_configured(&self) -> bool {
        self.cmd.is_some() || !self.blocks.is_empty()
    }

    /// Check whether `test` is currently registered in `aigit.onEvent`.
    pub fn is_installed(repo: &Repo) -> Result<bool> {
        let names = repo.config_get_all("aigit.onEvent")?;
        Ok(names.iter().any(|n| n == "test"))
    }

    /// Build the full-suite execution plan: `aigit-test.cmd` if set, otherwise all blocks.
    pub fn full_plan(&self, reason: impl Into<String>, force_whole_tree: bool) -> Plan {
        let units = if let Some(cmd) = &self.cmd {
            vec![TestUnit {
                key: "@all".to_string(),
                name: "all".to_string(),
                cmd: cmd.clone(),
                whole_tree: true,
                paths: vec![],
            }]
        } else {
            self.blocks
                .values()
                .map(|b| TestUnit {
                    key: block_key(&b.name),
                    name: b.name.clone(),
                    cmd: b.cmd.clone(),
                    whole_tree: force_whole_tree || b.paths.is_empty(),
                    paths: b.paths.clone(),
                })
                .collect()
        };
        Plan {
            units,
            full_run: true,
            reason: reason.into(),
        }
    }

    /// Decide which units to run for `main_commit`, given optional `changed_paths`
    /// since `last_tested` (`None` when never tested before or history was rewritten).
    pub fn select_plan(&self, force_all: bool, changed_paths: Option<&[String]>) -> Plan {
        if force_all {
            return self.full_plan("--all", true);
        }
        if self.mode == Mode::All {
            return self.full_plan("mode=all", false);
        }
        if self.blocks.is_empty() {
            return self.full_plan("no-blocks", true);
        }
        let Some(paths) = changed_paths else {
            return self.full_plan("initial-or-rewritten", false);
        };
        if paths.is_empty() {
            return Plan {
                units: vec![],
                full_run: false,
                reason: "no-changes".to_string(),
            };
        }

        let mut hit_blocks = BTreeMap::new();
        for path in paths {
            if glob::matches_any(&self.globals, path) {
                return self.full_plan(format!("global:{path}"), false);
            }
            let mut matched_any = false;
            for (name, block) in &self.blocks {
                if glob::matches_any(&block.paths, path) {
                    matched_any = true;
                    hit_blocks.insert(name.clone(), block);
                }
            }
            if !matched_any {
                return self.full_plan(format!("unmatched:{path}"), true);
            }
        }

        let units = hit_blocks
            .into_values()
            .map(|b| TestUnit {
                key: block_key(&b.name),
                name: b.name.clone(),
                cmd: b.cmd.clone(),
                whole_tree: b.paths.is_empty(),
                paths: b.paths.clone(),
            })
            .collect();
        Plan {
            units,
            full_run: false,
            reason: "part".to_string(),
        }
    }

    /// Look up the `TestUnit` for an existing `block_key` (used during bisect).
    pub fn unit_by_key(&self, key: &str, whole_tree: bool) -> Option<TestUnit> {
        if key == "@all" {
            let cmd = self.cmd.as_ref()?;
            return Some(TestUnit {
                key: "@all".to_string(),
                name: "all".to_string(),
                cmd: cmd.clone(),
                whole_tree: true,
                paths: vec![],
            });
        }
        let name = key.strip_prefix("block:")?;
        let block = self.blocks.get(name)?;
        Some(TestUnit {
            key: key.to_string(),
            name: block.name.clone(),
            cmd: block.cmd.clone(),
            whole_tree: whole_tree || block.paths.is_empty(),
            paths: block.paths.clone(),
        })
    }
}

pub fn block_key(name: &str) -> String {
    format!("block:{name}")
}

fn parse_block_entry(
    rest: &str,
    val: &str,
    block_cmds: &mut BTreeMap<String, String>,
    block_paths: &mut BTreeMap<String, Vec<String>>,
) -> Result<()> {
    if let Some(name) = rest.strip_suffix(".cmd") {
        validate_block_name(name)?;
        if !val.is_empty() {
            block_cmds.insert(name.to_string(), val.to_string());
        }
    } else if let Some(name) = rest.strip_suffix(".paths") {
        validate_block_name(name)?;
        if !val.is_empty() {
            block_paths
                .entry(name.to_string())
                .or_default()
                .push(val.to_string());
        }
    }
    Ok(())
}

fn build_blocks(
    block_cmds: BTreeMap<String, String>,
    mut block_paths: BTreeMap<String, Vec<String>>,
) -> Result<BTreeMap<String, BlockConfig>> {
    for name in block_paths.keys() {
        if !block_cmds.contains_key(name) {
            return err(
                "config",
                format!("配置错误：块 {name} 配了 paths，但没有配 aigit-test.block.{name}.cmd"),
            );
        }
    }
    let mut blocks = BTreeMap::new();
    for (name, cmd) in block_cmds {
        let paths = block_paths.remove(&name).unwrap_or_default();
        blocks.insert(name.clone(), BlockConfig { name, cmd, paths });
    }
    Ok(blocks)
}

fn validate_block_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return err("config", "配置错误：块名不能为空");
    }
    Ok(())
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

fn parse_positive_u64(key: &str, raw: &str) -> Result<u64> {
    match raw.parse::<u64>() {
        Ok(v) if v > 0 => Ok(v),
        _ => err(
            "config",
            format!("配置错误：{key} 必须是正整数（当前：{raw:?}）"),
        ),
    }
}
