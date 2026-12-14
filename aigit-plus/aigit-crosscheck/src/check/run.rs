//! 分析只读快照，写者在同一把锁内复核输入、合并历史、送话并记回执。

use crate::aigit::{self, OpenChange};
use crate::git::Repo;
use crate::state::{self, Hit};
use crate::{NAME, Result, tell, unique};
use aigit_plugin_kit::git::parse_bool;
use serde::Serialize;
use std::collections::HashSet;

const MAX_ANALYSIS_ATTEMPTS: usize = 3;

#[derive(Debug, Serialize)]
pub struct CheckReport {
    pub ok: bool,
    pub main: Option<String>,
    pub changes: usize,
    pub active: usize,
    /// 这次新出现的命中数。
    pub new: usize,
    pub problems: Vec<String>,
}

struct Config {
    installed: bool,
    tell: Option<String>,
    rules: Vec<(String, String)>,
}

impl Config {
    fn read(repo: &Repo) -> Result<Self> {
        let pairs =
            repo.config_regexp_opt(r"^(aigit\.onevent$|aigit-crosscheck\.(tell$|unique\.))")?;
        let mut installed = false;
        let mut tell = None;
        let mut rules = Vec::new();
        for (key, value) in pairs {
            match key.as_str() {
                "aigit.onevent" => installed |= value.is_some_and(|v| v.trim() == NAME),
                "aigit-crosscheck.tell" => tell = value,
                _ => rules.push((key, value.unwrap_or_default())),
            }
        }
        Ok(Self {
            installed,
            tell,
            rules,
        })
    }
}

#[derive(PartialEq, Eq)]
struct Inputs {
    main: Option<String>,
    changes: Vec<OpenChange>,
    rules: Vec<(String, String)>,
}

impl Inputs {
    fn read(repo: &Repo, rules: Vec<(String, String)>) -> Result<Self> {
        let (main, changes) = aigit::snapshot(repo)?;
        Ok(Self {
            main,
            changes,
            rules,
        })
    }

    fn analyze(&self, repo: &Repo) -> Result<(Vec<Hit>, Vec<String>)> {
        let Some(main) = &self.main else {
            return Ok((vec![], vec![]));
        };
        let (rules, problems) = unique::parse_rules(&self.rules);
        Ok((super::find(repo, main, &self.changes, &rules)?, problems))
    }
}

/// 手动检查允许在未安装时单独运行。
pub fn run(repo: &Repo) -> Result<CheckReport> {
    run_inner(repo, false)?.ok_or_else(|| crate::Error::new("changed", "检查期间插件已卸载"))
}

/// 迟到的事件在卸载后直接结束。
pub fn run_if_installed(repo: &Repo) -> Result<Option<CheckReport>> {
    run_inner(repo, true)
}

fn run_inner(repo: &Repo, event: bool) -> Result<Option<CheckReport>> {
    let generation = state::generation(repo)?;
    let initial = Config::read(repo)?;
    if event && !initial.installed {
        return Ok(None);
    }
    let mut inputs = Inputs::read(repo, initial.rules)?;
    for attempt in 0..MAX_ANALYSIS_ATTEMPTS {
        let (found, problems) = inputs.analyze(repo)?;
        let writer = state::lock(repo)?;
        if writer.generation != generation {
            return if event {
                Ok(None)
            } else {
                crate::err("changed", "插件在检查期间卸载，已丢弃旧分析")
            };
        }
        let config = Config::read(repo)?;
        if initial.installed && !config.installed {
            return if event {
                Ok(None)
            } else {
                crate::err("changed", "插件在检查期间卸载，已丢弃旧分析")
            };
        }
        let current = Inputs::read(repo, config.rules)?;
        if current != inputs {
            if attempt + 1 == MAX_ANALYSIS_ATTEMPTS {
                return crate::err(
                    "changed",
                    format!("检查输入连续变化，已重算 {MAX_ANALYSIS_ATTEMPTS} 次"),
                );
            }
            // 直接用复核读到的新快照，下一轮回到锁外重算。
            inputs = current;
            continue;
        }
        // 开关只影响送话，取提交时的值。到这里才隔离坏文件，避免重算吞掉孤儿清理。
        let (mut st, quarantined) = state::load(repo, true)?;
        let new = state::merge(&mut st, found);
        let now = crate::now();
        st.checked_main = inputs.main.clone();
        st.checked_at = Some(now);
        let active_problems: HashSet<_> = problems.iter().collect();
        st.problem_since.retain(|p, _| active_problems.contains(p));
        for p in &problems {
            st.problem_since.entry(p.clone()).or_insert(now);
        }
        st.problems = problems.clone();
        // tell 和 clear 按键无条件替换。卸载与其他写者须等到这一批回执落盘。
        let tell_enabled = parse_bool("aigit-crosscheck.tell", config.tell.as_deref())?;
        let recipients = if tell_enabled {
            inputs.changes.as_slice()
        } else {
            &[]
        };
        tell::sync(&writer, &mut st, recipients, quarantined)?;
        return Ok(Some(CheckReport {
            ok: true,
            main: inputs.main,
            changes: inputs.changes.len(),
            active: st.hits.iter().filter(|h| h.active).count(),
            new: new.len(),
            problems,
        }));
    }
    unreachable!("有界分析循环总会返回或达到重试上限")
}
