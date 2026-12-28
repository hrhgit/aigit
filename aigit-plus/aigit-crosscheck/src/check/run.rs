//! 分析只读快照；短持 `check.lock` 复核输入、合并状态并预持久化待发键后立即放锁，
//! 再按工作目录分别串行送话与条件写回回执。

use crate::aigit::{self, OpenChange};
use crate::git::Repo;
use crate::locks;
use crate::state::{self, Hit, Loaded, State};
use crate::{NAME, Result, tell, unique};
use aigit_plugin_kit::git::{drop_cleared, parse_bool};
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
        for (key, value) in drop_cleared(pairs) {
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

/// 检查插件当前是否仍登记在 `aigit.onevent` 中（供外移投递前短持 `check.lock` 复核）。
pub(crate) fn is_installed(repo: &Repo) -> Result<bool> {
    let pairs = repo.config_regexp_opt(r"^aigit\.onevent$")?;
    Ok(pairs
        .into_iter()
        .any(|(_, value)| value.is_some_and(|v| v.trim() == NAME)))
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
    // 入口仅做无锁重入核对（不触碰任何排他锁），保证普通并发检查完全并行分析、安装期间不吞事件。
    locks::check_no_reentry(repo)?;
    let generation = state::generation(repo)?;
    let initial = Config::read(repo)?;
    if event && !initial.installed {
        return Ok(None);
    }
    let mut inputs = Inputs::read(repo, initial.rules)?;
    let mut orphans: Option<Vec<(String, String)>> = None;
    for attempt in 0..MAX_ANALYSIS_ATTEMPTS {
        let (found, problems) = inputs.analyze(repo)?;
        let (plan, report) = match commit_analysis(
            repo,
            event,
            generation,
            initial.installed,
            attempt,
            &mut inputs,
            &mut orphans,
            found,
            problems,
        )? {
            CommitStep::Retry => continue,
            CommitStep::Aborted => return Ok(None),
            CommitStep::Ready(plan, report) => (plan, report),
        };
        // `check.lock` 已在 `commit_analysis` 返回前释放，按目录分别串行投递。
        tell::deliver(repo, &plan, &[])?;
        return Ok(Some(report));
    }
    unreachable!("有界分析循环总会返回或达到重试上限")
}

enum CommitStep {
    Retry,
    Aborted,
    Ready(tell::DeliveryPlan, CheckReport),
}

#[allow(clippy::too_many_arguments)]
fn commit_analysis(
    repo: &Repo,
    event: bool,
    generation: u64,
    was_installed: bool,
    attempt: usize,
    inputs: &mut Inputs,
    orphans: &mut Option<Vec<(String, String)>>,
    found: Vec<Hit>,
    problems: Vec<String>,
) -> Result<CommitStep> {
    loop {
        // 损坏恢复查孤儿键放在 `check.lock` 之外，避免持锁等外部 `aigit agent status`。
        if orphans.is_none() && matches!(state::inspect(repo)?, Loaded::Corrupt(_)) {
            *orphans = Some(aigit::agent_held_keys(repo, &[], tell::KEY_PREFIX));
        }
        let writer = state::lock(repo)?;
        // 在已串行的 `check.lock` 内非阻塞探测 `uninstall.lock`：绝不反向阻塞等待，
        // 也不与普通并发检查或 `install` 互斥，仅在卸载进行期间阻止新提交与投递。
        if locks::is_uninstalling(repo)? {
            return if event {
                Ok(CommitStep::Aborted)
            } else {
                crate::err("changed", "插件正在卸载，已放弃本次检查")
            };
        }
        if writer.generation != generation {
            return if event {
                Ok(CommitStep::Aborted)
            } else {
                crate::err("changed", "插件在检查期间卸载，已丢弃旧分析")
            };
        }
        let config = Config::read(repo)?;
        if was_installed && !config.installed {
            return if event {
                Ok(CommitStep::Aborted)
            } else {
                crate::err("changed", "插件在检查期间卸载，已丢弃旧分析")
            };
        }
        let current = Inputs::read(repo, config.rules)?;
        if current != *inputs {
            if attempt + 1 == MAX_ANALYSIS_ATTEMPTS {
                return crate::err(
                    "changed",
                    format!("检查输入连续变化，已重算 {MAX_ANALYSIS_ATTEMPTS} 次"),
                );
            }
            // 直接用复核读到的新快照，下一轮回到锁外重算。
            *inputs = current;
            return Ok(CommitStep::Retry);
        }
        let (mut st, corrupt_why) = match state::inspect(repo)? {
            Loaded::Missing => (State::default(), None),
            Loaded::Valid(st) => (st, None),
            Loaded::Corrupt(why) => {
                if orphans.is_none() {
                    drop(writer);
                    continue;
                }
                (
                    State {
                        recovered: true,
                        ..State::default()
                    },
                    Some(why),
                )
            }
        };
        let tell_enabled = parse_bool("aigit-crosscheck.tell", config.tell.as_deref())?;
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
        let recipients = if tell_enabled {
            inputs.changes.as_slice()
        } else {
            &[]
        };
        let orphan_slice = corrupt_why
            .as_ref()
            .map(|_| orphans.as_deref().unwrap_or(&[]));
        let draft = tell::Draft::prepare(&st, recipients, orphan_slice);
        if let Some(why) = corrupt_why.as_deref() {
            state::quarantine(repo, why);
        }
        let plan = tell::commit(&writer, &mut st, draft, orphan_slice, was_installed, true)?;
        let report = CheckReport {
            ok: true,
            main: inputs.main.clone(),
            changes: inputs.changes.len(),
            active: st.hits.iter().filter(|h| h.active).count(),
            new: new.len(),
            problems,
        };
        return Ok(CommitStep::Ready(plan, report));
    }
}
