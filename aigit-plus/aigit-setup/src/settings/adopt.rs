//! 采用主干上的仓库设置：内容没变只查一次 git，变了就整份校验、写新文件、换引用。

use super::{MANIFEST, declared, include, manifest};
use crate::plan::{Action, PlannedStep};
use crate::repo::{self, CenterState, RepoContext};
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

/// 让本机用上主干现在的设置，返回有没有动本机的配置。`force`：不管上次算过没有都重算。
/// 设置写坏了就保留上一份、记下原因并报错。
pub fn refresh(git: &Git, start: &Path, force: bool) -> Result<bool> {
    let Some(main) = git.main_commit()? else {
        return Ok(false);
    };
    let registered = include::registered(git)?;
    let sources = manifest::sources(git, &main)?;
    if registered.is_empty() && !sources.contains_key(MANIFEST) {
        let state = dir(git).join("state.json");
        // 设置文件写坏后又删掉了，旧的警报跟着撤下。
        return match fs::remove_file(state) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(false),
        };
    }
    let state = load_state(git);
    let seen = Seen::read(git)?;
    if !force && state.problem.is_none() && state.stamp == seen.stamp(&sources) {
        let name = current(&registered);
        if name.is_some_and(|name| seen.uses(Some(name))) {
            return Ok(false);
        }
    }
    fs::create_dir_all(dir(git))?;
    let _lock = fsutil::lock_exclusive(&dir(git).join("lock"))?;
    let result = adopt(git, start);
    let state = match &result {
        Ok((_, stamp)) => State {
            stamp: stamp.clone(),
            problem: None,
        },
        Err(e) => {
            let text = format!("没采用主干上的仓库设置，继续用上一份。{}", e.message);
            let same = state.problem.filter(|p| p.text == text);
            let since = same.map_or_else(aigit_plugin_kit::now, |p| p.since);
            State {
                stamp: String::new(),
                problem: Some(Problem { text, since }),
            }
        }
    };
    save_state(git, &state)?;
    result.map(|(changed, _)| changed)
}

/// 拿到锁以后按那时的主干做，后来的不会被先来的旧内容盖掉。
fn adopt(git: &Git, start: &Path) -> Result<(bool, String)> {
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
    Ok((changed, seen.stamp(&sources)))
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
pub(crate) fn step(
    ctx: &RepoContext,
    center: &CenterState,
    main_branch: Option<&str>,
) -> Result<Option<PlannedStep>> {
    let Some(git) = &ctx.git else {
        return Ok(None);
    };
    let revision = match &center.main {
        Some(main) => Some(main.clone()),
        None => {
            let precheck = repo::inspect_init_precheck(ctx, main_branch);
            let reference = precheck
                .target_branch
                .map_or_else(|| "HEAD".into(), |branch| format!("refs/heads/{branch}"));
            git.commit(&reference)?
        }
    };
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
