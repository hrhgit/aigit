//! 跑 git：找仓库、跑命令、统一 diff、批量读对象、读写配置。各插件在这上面加自己要的查询。

mod config;
mod diff;
mod discover;
mod ignored;
#[cfg(feature = "git-lib")]
mod inside;
mod objects;
mod ops;
mod read;
mod watch;

pub use aigit_git_env::local_config_unchanged;
pub(crate) use config::config_regexp_in_dirs;
pub use config::{clear_queries, config_regexp_in, drop_cleared, parse_bool};
pub use diff::{
    ConfigOriginEntry, DiffEntry, DiffHunk, cat_file_batch, cat_file_batch_at, cat_file_batch_cmd,
    config_list_with_origin_at, diff_names, diff_names_at, diff_raw_hunks, diff_raw_hunks_at,
};
pub use discover::{
    GIT_BUSY_MARKERS, RepoDirs, command_at, command_for, discover_dirs, git_busy, is_reftable,
    lookup_packed_ref, normalize_repo_path, resolve_ref_fast,
};
pub use ignored::filter_leaf_entries;
pub use ops::split_log_records;
pub use watch::ConfigWatch;

use crate::{Error, Result, err, platform};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 让此程序编入进程内的 Git 查询。其他插件与它一起打包时仍能保持较小的程序。
#[cfg(feature = "git-lib")]
pub fn enable_git_lib() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let _ = config::IN_PROCESS.set(inside::config);
    inside::enable_reads();
}

/// 主干：中心自己的引用。
pub const MAIN_REF: &str = "refs/aigit/main";

/// 会让 git 去别处找仓库的环境变量（与内核及 `docs/plugins/environment.md` 同一份 7 项清单）。
/// 插件跑 git 时一律去掉，只看给它的目录。
pub const LOCATION_VARS: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
];

/// 一个仓库：git 的公共目录（配置在这里，各个工作目录共用）和 aigit 的数据目录。
#[derive(Debug, Clone)]
pub struct Git {
    pub common_dir: PathBuf,
    pub data_dir: PathBuf,
    /// 读配置时 git 出错（退出码 2 以上）报的错误码；`None`：当作没有配置。
    /// 默认 `config`，各插件照自己原来的错误码改。
    pub config_error: Option<&'static str>,
}

/// 一条 git 命令的结果。
pub struct Out {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Out {
    /// 从标准库 [`std::process::Output`] 构造 [`Out`]。
    pub fn from_output(out: std::process::Output) -> Self {
        Self {
            code: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// 标准输出，去掉末尾的空白。
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim_end().to_string()
    }

    /// 标准输出里以 NUL 分开的各项（空的不要）。
    pub fn records(&self) -> Vec<String> {
        let records = self.stdout.split(|&b| b == 0).filter(|r| !r.is_empty());
        records
            .map(|r| String::from_utf8_lossy(r).into_owned())
            .collect()
    }

    /// 退出码是 0 时的自己，不然报 `git` 错，说 `what` 失败了。
    pub fn checked(self, what: impl FnOnce() -> String) -> Result<Self> {
        if self.code != 0 {
            return err("git", format!("{} 失败：{}", what(), self.stderr.trim()));
        }
        Ok(self)
    }
}

/// 在 `cwd` 里跑 git，去掉指向别处仓库的环境变量和 `AIGIT_DIR`。
/// 路径照原样给出不转义；忽略 `git replace` 对象（与内核口径一致，防缓存污染）且禁用交互提示。
pub fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(platform::git_program());
    cmd.args(["-c", "core.quotePath=false"]).current_dir(cwd);
    for var in LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd.env_remove("AIGIT_DIR")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    cmd
}

/// 跑起来等它结束；`input` 写进它的标准输入（与 `aigit::output` 共用同一份写线程实现）。
pub fn output(cmd: &mut Command, input: Option<&[u8]>) -> Result<Out> {
    let writes_config = cmd.get_args().any(|arg| arg == "config")
        && !cmd.get_args().any(|arg| {
            matches!(
                arg.to_str(),
                Some(
                    "--get"
                        | "--get-all"
                        | "--get-regexp"
                        | "--list"
                        | "--name-only"
                        | "--get-urlmatch"
                )
            )
        });
    let result = crate::util::spawn_with_input(cmd, input);
    if writes_config {
        clear_queries();
    }
    let out = result.map_err(|e| Error::new("git", format!("无法启动 git：{e}")))?;
    Ok(Out {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

impl Git {
    /// 从 `start` 找仓库。`keep_env`：环境里的 `GIT_DIR` 这类照用（git 叫合并驱动、或内核叫
    /// `pre-land` 时设了它，运行的目录不一定在工作目录里）。数据目录固定为 `<common_dir>/aigit`
    /// （与内核一致，`AIGIT_DIR` 仅是内核传给脚本 hook 的只读提示，不作覆盖开关）。
    pub fn discover(start: &Path, keep_env: bool) -> Result<Self> {
        let dirs = discover_dirs(start, keep_env)?;
        let data_dir = dirs.data_dir();
        Ok(Self {
            common_dir: dirs.common_dir,
            data_dir,
            config_error: Some("config"),
        })
    }

    /// 在公共目录跑 git 的命令，还没加参数。
    pub fn command(&self) -> Command {
        let mut cmd = command(&self.common_dir);
        cmd.env("GIT_DIR", &self.common_dir);
        cmd
    }

    /// 跑一条 git，退出码交给调用的人看。
    pub fn run(&self, args: &[&str]) -> Result<Out> {
        self.run_input(args, None)
    }

    /// 跑一条 git，`input` 写进它的标准输入。
    pub fn run_input(&self, args: &[&str], input: Option<&[u8]>) -> Result<Out> {
        output(self.command().args(args), input)
    }

    /// 跑一条 git，退出码不是 0 就算出错。
    pub fn checked(&self, args: &[&str]) -> Result<Out> {
        self.run(args)?
            .checked(|| format!("git {}", args.join(" ")))
    }

    /// 跑一条 git，失败就报错，输出去掉末尾的空白。
    pub fn ok(&self, args: &[&str]) -> Result<String> {
        Ok(self.checked(args)?.text())
    }

    /// 认得出就给完整的提交号，不然 `None`。
    pub fn commit(&self, name: &str) -> Result<Option<String>> {
        let name = format!("{name}^{{commit}}");
        if let Some(id) = self.verify_in_process(&name) {
            return Ok(Some(id));
        }
        let out = self.run(&["rev-parse", "--verify", "--quiet", &name])?;
        let id = out.text();
        Ok((out.code == 0 && !id.is_empty()).then_some(id))
    }

    /// 主干现在的提交；还没有主干时是 `None`。
    pub fn main_commit(&self) -> Result<Option<String>> {
        self.commit(MAIN_REF)
    }

    /// 插件 `name` 登记在 `aigit.onEvent` 里没有。
    pub fn on_event(&self, name: &str) -> Result<bool> {
        let names = self.config_all("aigit.onEvent")?;
        Ok(names.iter().any(|n| n.trim() == name))
    }

    /// 经 `aigit plugin add|remove` 把插件 `name` 登记到 `aigit.onEvent`（`on`）或撤掉，
    /// 给出 `{"ok", "installed", "changed"}`：`changed` 是改没改配置。
    pub fn set_on_event(&self, name: &str, on: bool) -> Result<serde_json::Value> {
        crate::aigit::set_on_event(&self.common_dir, name, on)
    }

    /// 插件 `name` 是否已登记在指定钩子点上。
    pub fn has_point(&self, point: crate::aigit::Point, name: &str) -> Result<bool> {
        let names = self.config_all(point.config_key())?;
        Ok(names.iter().any(|n| n.trim() == name))
    }

    /// 插件 `name` 是否已登记在 `points` 清单的全部钩子点上。
    pub fn has_all_points(&self, points: &[crate::aigit::Point], name: &str) -> Result<bool> {
        for &p in points {
            if !self.has_point(p, name)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 插件 `name` 是否已登记在 `points` 清单的任一钩子点上。
    pub fn has_any_point(&self, points: &[crate::aigit::Point], name: &str) -> Result<bool> {
        for &p in points {
            if self.has_point(p, name)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 经 `aigit plugin add|remove` 把插件 `name` 登记到 `points` 清单或撤掉，
    /// 给出 `{"ok", "installed", "changed"}`。
    pub fn set_registered_points(
        &self,
        name: &str,
        points: &[crate::aigit::Point],
        on: bool,
    ) -> Result<serde_json::Value> {
        crate::aigit::set_registered_points(&self.common_dir, name, points, on)
    }

    /// 经 `aigit plugin add|remove` 把插件 `name` 登记到这几个点（`--on-event`、
    /// `--pre-land`、`--status`）或撤掉，给出 `{"ok", "installed", "changed"}`。
    pub fn set_points(&self, name: &str, points: &[&str], on: bool) -> Result<serde_json::Value> {
        crate::aigit::set_points(&self.common_dir, name, points, on)
    }

    /// 核对插件 `name` 在 `points` 清单上的每一处登记，缺哪处报哪处并带上补齐命令。
    pub fn check_points(
        &self,
        name: &str,
        points: &[crate::aigit::Point],
        fix: &str,
    ) -> Result<crate::registration::RegistrationReport> {
        crate::registration::check_points(self, name, points, fix)
    }

    /// 按统一规则核对插件的全部登记项（插件点、git 配置、属性文件等）。
    pub fn check_registration(
        &self,
        spec: &crate::registration::RegistrationSpec<'_>,
    ) -> Result<crate::registration::RegistrationReport> {
        crate::registration::check_registration(self, spec)
    }
}

/// 一条非裸、非可清理（`prunable`）的 git 工作树记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub branch: Option<String>,
    /// 是否是主检出（`git worktree list` 第一段且非裸仓）。
    pub is_main: bool,
    /// 是否被 `git worktree lock` 锁住。
    pub locked: bool,
    /// 锁定说明（`git worktree lock --reason` 填写的内容，没有时为 `None`）。
    pub lock_reason: Option<String>,
}

/// 解析 `git worktree list --porcelain -z` 输出，跳过 `bare` 与 `prunable` 工作树。
pub fn parse_worktrees_porcelain_z(stdout: &[u8]) -> Vec<WorktreeInfo> {
    parse_worktrees(stdout, false)
}

fn parse_worktrees(stdout: &[u8], include_prunable: bool) -> Vec<WorktreeInfo> {
    let mut out = Vec::new();
    let mut stanza_idx = 0usize;
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_branch: Option<String> = None;
    let mut bare = false;
    let mut prunable = false;
    let mut locked = false;
    let mut lock_reason: Option<String> = None;
    let mut flush = |stanza_idx: &mut usize,
                     path: &mut Option<PathBuf>,
                     branch: &mut Option<String>,
                     bare: &mut bool,
                     prunable: &mut bool,
                     locked: &mut bool,
                     lock_reason: &mut Option<String>| {
        if let Some(p) = path.take() {
            let b = branch.take();
            let reason = lock_reason.take();
            let is_main = *stanza_idx == 0;
            *stanza_idx += 1;
            if !*bare && (include_prunable || !*prunable) {
                out.push(WorktreeInfo {
                    path: p,
                    branch: b,
                    is_main,
                    locked: *locked,
                    lock_reason: reason,
                });
            }
        } else {
            *branch = None;
            *lock_reason = None;
        }
        *bare = false;
        *prunable = false;
        *locked = false;
    };
    for rec in stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            flush(
                &mut stanza_idx,
                &mut cur_path,
                &mut cur_branch,
                &mut bare,
                &mut prunable,
                &mut locked,
                &mut lock_reason,
            );
            continue;
        }
        let s = String::from_utf8_lossy(rec);
        if let Some(p) = s.strip_prefix("worktree ") {
            cur_path = Some(PathBuf::from(p));
        } else if let Some(b) = s.strip_prefix("branch ") {
            cur_branch = Some(b.to_string());
        } else if s == "bare" {
            bare = true;
        } else if s == "prunable" || s.starts_with("prunable ") {
            prunable = true;
        } else if s == "locked" {
            locked = true;
            lock_reason = None;
        } else if let Some(reason) = s.strip_prefix("locked ") {
            locked = true;
            let trimmed = reason.trim();
            lock_reason = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
    }
    flush(
        &mut stanza_idx,
        &mut cur_path,
        &mut cur_branch,
        &mut bare,
        &mut prunable,
        &mut locked,
        &mut lock_reason,
    );
    out
}

impl Git {
    /// 列出本仓库所有非裸、非 `prunable` 的工作树（经 `git worktree list --porcelain -z`）。
    pub fn worktrees(&self) -> Result<Vec<WorktreeInfo>> {
        self.list_worktrees(false)
    }

    /// 列出非裸工作树。需要区分路径缺失和读不到时，保留 Git 标为 prunable 的条目。
    pub fn list_worktrees(&self, include_prunable: bool) -> Result<Vec<WorktreeInfo>> {
        let out = self.run(&["worktree", "list", "--porcelain", "-z"])?;
        if out.code != 0 {
            return err(
                "git",
                format!(
                    "git worktree list --porcelain -z 失败：{}",
                    out.stderr.trim()
                ),
            );
        }
        Ok(parse_worktrees(&out.stdout, include_prunable))
    }

    /// 找出当前检出 `branch_ref`（如 `refs/heads/main`）的非裸、非 `prunable` 工作树路径。
    pub fn worktree_on_branch(&self, branch_ref: &str) -> Result<Option<PathBuf>> {
        Ok(self
            .worktrees()?
            .into_iter()
            .find(|w| w.branch.as_deref() == Some(branch_ref))
            .map(|w| w.path))
    }
}

/// 读取提交说明末段里所有 `键: 值` 行的值（与内核 `aigit-core::git::trailers` 规则完全一致）：
/// 只看最后一个非空段落，严格区分大小写、不允许前导缩进、要求 `"{key}: "`（冒号后带空格）。
/// 末段以外（正文引用等）不算说明行。
pub fn trailers(message: &str, key: &str) -> Vec<String> {
    let prefix = format!("{key}: ");
    let lines: Vec<&str> = message.trim_end().lines().collect();
    let start = lines
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |blank| blank + 1);
    lines[start..]
        .iter()
        .filter_map(|l| l.strip_prefix(&prefix))
        .map(|v| v.trim().to_string())
        .collect()
}

#[cfg(test)]
mod tests;
