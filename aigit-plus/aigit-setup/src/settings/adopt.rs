//! 采用主干上的仓库设置：内容没变只查一次 git，变了就整份校验、写新文件、换引用。

use super::{MANIFEST, declared, include, machines, manifest, plugins};
use crate::plan::{Action, PlannedStep};
use crate::program;
use crate::repo::{self, RepoContext};
use crate::steps::{StepRecord, StepStatus};
use crate::{Result, VERSION};
use aigit_plugin_kit::git::{ConfigOriginEntry, Git, RepoDirs, config_list_with_origin_at};
use aigit_plugin_kit::{fsutil, platform, util, version};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 换版后旧文件再留一阵：正在读配置的进程可能刚读到旧的引用。
const KEEP_OLD: Duration = Duration::from_secs(3600);

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    /// 上次采用时看过的主干内容、本机配置键和程序版本。都没变就不用再算。
    stamp: String,
    problem: Option<Problem>,
    /// 现在用的是主干上哪一份 `.aigit/config`（对象号），没有是 `None`。
    #[serde(default)]
    adopted: Option<String>,
    /// 设置用上了，插件没照着装好。
    #[serde(default)]
    plugins: Option<Problem>,
    /// 仓库要装、这台机器上没有程序的插件。
    #[serde(default)]
    missing: Vec<String>,
}

/// 主干上的设置没能采用，本机还在用上一份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub text: String,
    pub since: i64,
}

fn dir(git: &Git) -> PathBuf {
    git.data_dir.join("settings")
}

fn load_state(git: &Git) -> State {
    let bytes = fs::read(dir(git).join("state.json")).unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_state(git: &Git, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(state)?;
    fsutil::write_atomic(&dir(git).join("state.json"), &bytes, false, false)?;
    Ok(())
}

pub fn problem(git: &Git) -> Option<Problem> {
    load_state(git).problem
}

/// 这台机器采用到哪、有什么没做成。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub adopted: Option<String>,
    pub refused: Option<Problem>,
    pub plugins: Option<Problem>,
    pub missing: Vec<String>,
}

pub fn standing(git: &Git) -> Standing {
    let state = load_state(git);
    Standing {
        adopted: state.adopted,
        refused: state.problem,
        plugins: state.plugins,
        missing: state.missing,
    }
}

/// 同一件事一直没好，记的是最早那次的时间。
fn noted(text: String, before: Option<Problem>) -> Problem {
    let same = before.filter(|p| p.text == text);
    let since = same.map_or_else(aigit_plugin_kit::now, |p| p.since);
    Problem { text, since }
}

/// 这个仓库此刻的全部配置，按 git 读的顺序，生成的和别处写的分得开。
struct Seen {
    entries: Vec<ConfigOriginEntry>,
    registered: Vec<String>,
}

impl Seen {
    fn read(git: &Git) -> Result<Self> {
        let dirs = RepoDirs {
            worktree: None,
            git_dir: git.common_dir.clone(),
            common_dir: git.common_dir.clone(),
        };
        Ok(Self {
            entries: config_list_with_origin_at(&dirs)?,
            registered: include::registered(git)?,
        })
    }

    fn outside(&self) -> Vec<ConfigOriginEntry> {
        let entries = self.entries.iter();
        let kept = entries.filter(|e| !include::from_generated(e));
        kept.cloned().collect()
    }

    /// 只登记了这一份，而且后面没有人再写同名的键。
    fn uses(&self, name: Option<&str>) -> bool {
        let wanted: Vec<_> = name.map(include::value).into_iter().collect();
        if self.registered != wanted {
            return false;
        }
        let mut ours = HashSet::new();
        for entry in &self.entries {
            if include::from_generated(entry) {
                ours.insert(&entry.key);
            } else if entry.scope == "local" && ours.contains(&entry.key) {
                return false;
            }
        }
        name.is_none() || !ours.is_empty()
    }

    fn stamp(&self, sources: &manifest::Sources) -> String {
        let outside = self.outside();
        let keys: BTreeSet<_> = outside
            .iter()
            .map(|e| e.key.as_str())
            .filter(|key| key.starts_with("aigit"))
            .collect();
        let all = format!("{VERSION} {} {sources:?} {keys:?}", version::COMMIT);
        format!("{:016x}", util::fnv1a64(all.as_bytes()))
    }
}

/// 让本机用上主干现在的设置，再照插件清单装上或撤掉，返回有没有动本机。
/// 设置写坏了就保留上一份、记下原因并报错。插件没装好只记下，设置照用，下次再试。
pub fn refresh(git: &Git, start: &Path) -> Result<bool> {
    let Some(sources) = to_follow(git)? else {
        return Ok(false);
    };
    if is_done(git, start, &sources)? {
        return Ok(false);
    }
    let _lock = lock(git)?;
    let before = load_state(git).plugins;
    let (mut changed, sources) = follow(git, start)?;
    let synced = plugins::sync(git, start);
    let mut state = load_state(git);
    match synced {
        Ok((moved, missing)) => {
            changed |= moved;
            state.missing = missing;
            state.plugins = None;
        }
        Err(e) => state.plugins = Some(noted(e.message, before)),
    }
    finish(git, state, &sources)?;
    Ok(changed)
}

/// `aigit setup` 里的这一步：插件由它后面的步骤装。
pub(crate) fn from_setup(git: &Git, start: &Path) -> Result<bool> {
    if to_follow(git)?.is_none() {
        return Ok(false);
    }
    let _lock = lock(git)?;
    let (changed, sources) = follow(git, start)?;
    finish(git, load_state(git), &sources)?;
    Ok(changed)
}

fn lock(git: &Git) -> Result<fsutil::FileLock> {
    fs::create_dir_all(dir(git))?;
    Ok(fsutil::lock_exclusive(&dir(git).join("lock"))?)
}

/// 主干上现在的设置。主干上没有、本机也没登记过时是 `None`。
fn to_follow(git: &Git) -> Result<Option<manifest::Sources>> {
    let Some(main) = git.main_commit()? else {
        return Ok(None);
    };
    let sources = manifest::sources(git, &main)?;
    if !include::registered(git)?.is_empty() || sources.contains_key(MANIFEST) {
        return Ok(Some(sources));
    }
    // 设置文件写坏后又删掉了，旧的警报跟着撤下。
    match fs::remove_file(dir(git).join("state.json")) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => Ok(None),
    }
}

/// 照这份做完过，没有要再试的。
fn is_done(git: &Git, start: &Path, sources: &manifest::Sources) -> Result<bool> {
    let state = load_state(git);
    let seen = Seen::read(git)?;
    // 缺的程序后来装上了，要补登记。
    let arrived = |name: &String| {
        let found = program::resolve_at(Some(git), name, Some(start));
        found.is_ok_and(|p| p.can_run())
    };
    Ok(state.problem.is_none()
        && state.plugins.is_none()
        && state.stamp == seen.stamp(sources)
        && current(&include::registered(git)?).is_some_and(|name| seen.uses(Some(name)))
        && !state.missing.iter().any(arrived))
}

/// 换上设置，返回动没动本机和照的是哪几个文件。`stamp` 先空着，由 [`finish`] 写：
/// 中途停了，或者同时有人来看，都算没做完。
fn follow(git: &Git, start: &Path) -> Result<(bool, manifest::Sources)> {
    let result = adopt(git, start);
    let mut state = load_state(git);
    state.stamp.clear();
    match &result {
        Ok((_, sources)) => {
            state.adopted = sources.get(MANIFEST).cloned();
            state.problem = None;
        }
        Err(e) => {
            let text = format!("没采用主干上的仓库设置，继续用上一份。{}", e.message);
            state.problem = Some(noted(text, state.problem));
        }
    }
    save_state(git, &state)?;
    if result.is_err() {
        machines::publish(git)?;
    }
    result
}

/// 装卸会改本机的键，所以最后才算。照刚采用的那份算：这期间主干又变了的话，下次会再做。
fn finish(git: &Git, mut state: State, sources: &manifest::Sources) -> Result<()> {
    state.stamp = Seen::read(git)?.stamp(sources);
    save_state(git, &state)?;
    machines::publish(git)
}

/// 拿到锁以后按那时的主干做，后来的不会被先来的旧内容盖掉。
fn adopt(git: &Git, start: &Path) -> Result<(bool, manifest::Sources)> {
    let main = git.main_commit()?.unwrap_or_default();
    let sources = manifest::sources(git, &main)?;
    let seen = Seen::read(git)?;
    let plan = manifest::plan(
        git,
        start,
        &declared(git, start)?,
        &sources,
        &seen.outside(),
    )?;
    let mut changed = false;
    if let Some(plan) = &plan {
        changed |= write_files(git, plan)?;
    }
    let name = plan.as_ref().map(|plan| plan.name.as_str());
    if !seen.uses(name) {
        include::replace(git, name.map(include::value).as_deref())?;
        changed = true;
    }
    prune(git, name);
    Ok((changed, sources))
}

fn current(registered: &[String]) -> Option<&str> {
    let [only] = registered else {
        return None;
    };
    Path::new(only).file_stem()?.to_str()
}

fn write_files(git: &Git, plan: &manifest::Plan) -> Result<bool> {
    let mut changed = false;
    for (path, oid) in &plan.scripts {
        let bytes = git.checked(&["cat-file", "blob", oid])?.stdout;
        let parent = path.parent().expect("script parent");
        let name = path.file_name().expect("script name").to_string_lossy();
        if fs::read(path).is_ok_and(|now| now == bytes)
            && platform::find_in_dir(parent, &name).as_ref() == Some(path)
        {
            continue;
        }
        fs::create_dir_all(parent)?;
        let tmp = fsutil::temp_path(path);
        let written = fs::write(&tmp, &bytes)
            .and_then(|()| platform::set_executable(&tmp))
            .and_then(|()| fsutil::rename_with_retry(&tmp, path));
        if let Err(e) = written {
            let _ = fs::remove_file(tmp);
            return Err(e.into());
        }
        changed = true;
    }
    let path = git.common_dir.join(include::value(&plan.name));
    if !fs::read(&path).is_ok_and(|now| now == plan.text.as_bytes()) {
        fsutil::write_atomic(&path, plan.text.as_bytes(), false, false)?;
        changed = true;
    }
    // 让 git 自己读一遍，写法有错就停在换引用之前。
    let file = path.to_string_lossy();
    let read = git.checked(&["config", "--file", &file, "--null", "--list"])?;
    let expected: Vec<_> = plan
        .entries
        .iter()
        .map(|(k, v)| format!("{k}\n{v}"))
        .collect();
    if read.records() != expected {
        return crate::err("internal", format!("生成的设置读回来不一样：{file}"));
    }
    Ok(changed)
}

fn prune(git: &Git, keep: Option<&str>) {
    for entry in fs::read_dir(dir(git)).into_iter().flatten().flatten() {
        let path = entry.path();
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > KEEP_OLD));
        if old
            && path.extension().is_some_and(|ext| ext == "gitconfig")
            && path.file_stem().and_then(|s| s.to_str()) != keep
        {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn is_registered(git: &Git) -> Result<bool> {
    Ok(!include::registered(git)?.is_empty())
}

pub fn unregister(git: &Git) -> Result<bool> {
    let registered = is_registered(git)?;
    if registered {
        include::replace(git, None)?;
    }
    let _ = fs::remove_file(dir(git).join("state.json"));
    Ok(registered)
}

/// `aigit setup` 里的这一步。中心还没建时按将要用的分支看。
pub(crate) fn step(ctx: &RepoContext, main_branch: Option<&str>) -> Result<Option<PlannedStep>> {
    let Some(git) = &ctx.git else {
        return Ok(None);
    };
    let revision = repo::settings_revision(ctx, main_branch)?;
    let sources = match &revision {
        Some(revision) => manifest::sources(git, revision)?,
        None => manifest::Sources::new(),
    };
    if !sources.contains_key(MANIFEST) && !is_registered(git)? {
        return Ok(None);
    }
    let seen = Seen::read(git)?;
    let start = ctx.aigit_cwd();
    let plan = manifest::plan(
        git,
        start,
        &declared(git, start)?,
        &sources,
        &seen.outside(),
    )?;
    let mut affects = vec![".git/config".into()];
    let (current, command) = match &plan {
        Some(plan) => {
            let path = git.common_dir.join(include::value(&plan.name));
            let files = plan.scripts.iter().map(|(path, _)| path).chain([&path]);
            affects.extend(files.clone().map(|p| p.display().to_string()));
            let current = seen.uses(Some(&plan.name)) && files.clone().all(|p| p.is_file());
            (current, "采用主干上的仓库设置")
        }
        None => (false, "主干上没有仓库设置了，撤掉登记"),
    };
    let status = if current {
        StepStatus::Skip
    } else {
        StepStatus::Planned
    };
    Ok(Some(PlannedStep {
        record: StepRecord::simple("settings", "settings", MANIFEST, status, command)
            .with_affects(affects),
        action: (!current).then_some(Action::Settings),
        disclose_global: false,
    }))
}
