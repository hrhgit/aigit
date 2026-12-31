//! 仓库与中心状态：只读探测、`aigit init`、`--purge` 清理中心。

use crate::{Error, Result, err, platform};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::git::{self, Git};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// 当前运行目录所处的仓库上下文（只读探测，绝不建仓库或建中心）。
#[derive(Debug, Clone)]
pub struct RepoContext {
    pub start: PathBuf,
    pub git: Option<Git>,
    pub worktree_root: Option<PathBuf>,
    pub bare: bool,
}

impl RepoContext {
    /// 从 `start` 只读探测 git 仓库、公共目录、工作目录顶层和是否裸仓。
    pub fn inspect(start: &Path) -> Result<Self> {
        let start = std::path::absolute(start)?;
        if !start.is_dir() {
            return err("io", format!("目录不存在：{}", start.display()));
        }
        let dirs = match git::discover_dirs(&start, false) {
            Ok(d) => Some(d),
            Err(e) if e.code == "not_a_repo" => None,
            Err(e) => return Err(e),
        };
        let Some(dirs) = dirs else {
            return Ok(Self {
                start,
                git: None,
                worktree_root: None,
                bare: false,
            });
        };
        let data_dir = dirs.data_dir();
        let git = Git {
            common_dir: dirs.common_dir,
            data_dir,
            config_error: Some("config"),
        };
        let in_linked_worktree = dirs.worktree.is_some() && dirs.git_dir != git.common_dir;
        let bare = !in_linked_worktree && is_bare(&git);
        let worktree_root = if bare { None } else { dirs.worktree };
        Ok(Self {
            start,
            git: Some(git),
            worktree_root,
            bare,
        })
    }

    /// 供需要仓库顶层的操作（项目级宿主 hook）使用的目录；非工作目录返回 `None`。
    pub fn project_dir(&self) -> Option<&Path> {
        if self.bare {
            None
        } else {
            self.worktree_root.as_deref()
        }
    }

    /// 跑 `aigit` 命令时的工作目录：优先工作目录顶层，否则仓库公共目录，最后起始目录。
    pub fn aigit_cwd(&self) -> &Path {
        self.worktree_root
            .as_deref()
            .or_else(|| self.git.as_ref().map(|g| g.common_dir.as_path()))
            .unwrap_or(&self.start)
    }
}

fn is_bare(g: &Git) -> bool {
    g.run(&["rev-parse", "--is-bare-repository"])
        .is_ok_and(|o| o.code == 0 && o.text() == "true")
}

/// 中心状态（`--check` 与规划共用）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct CenterState {
    pub ok: bool,
    pub git_repo: bool,
    pub initialized: bool,
    pub bare: bool,
    pub main: Option<String>,
    pub branch: Option<String>,
    pub machine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
    pub problem: Option<String>,
    pub hint: Option<String>,
}

/// 只读检查中心是否已初始化：经 `aigit request {"op":"main"}`，不探内核私有文件名。
pub fn inspect_center(ctx: &RepoContext) -> CenterState {
    let mut state = CenterState {
        git_repo: ctx.git.is_some(),
        bare: ctx.bare,
        ..Default::default()
    };
    let Some(g) = &ctx.git else {
        state.error = Some("not_a_repo");
        state.problem = Some("当前目录还不是 git 仓库，也没有 aigit 中心".into());
        state.hint = Some("运行 aigit setup 会自动初始化 git 仓库并建立中心".into());
        return state;
    };
    let out = aigit::run(
        &g.common_dir,
        &["request"],
        Some(br#"{"protocol":2,"op":"main"}"#),
    );
    let Some(out) = out else {
        state.error = Some("aigit_not_found");
        state.problem = Some("无法运行 aigit（未在 PATH 或 AIGIT_EXE 找到）".into());
        state.hint = Some("请先安装 aigit 并将其所在目录加入 PATH".into());
        return state;
    };
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && val["ok"] == true {
        state.ok = true;
        state.initialized = true;
        state.main = val["main"].as_str().map(str::to_string);
        state.branch = val["branch"].as_str().map(str::to_string);
        state.machine = val["machine"].as_str().map(str::to_string);
        return state;
    }
    let code = map_error_code(val["error"].as_str());
    state.error = Some(code);
    state.problem = Some(extract_error_message(&val, &out.stderr, "查询中心状态失败"));
    state.hint = Some(
        match code {
            "not_initialized" => "运行 aigit setup（或 aigit init）建立中心",
            "db" => "先保留中心数据和所有工作目录，检查存储错误。已确认的数据损坏时，请从同一中心的一致备份恢复。Git 主干只能补全落地记录。",
            "format" => {
                "保留原仓库并在新克隆中运行 aigit setup，或运行 aigit setup --remove --purge 清除旧中心数据后重跑 aigit setup"
            }
            _ => "请先检查仓库状态并重新运行 aigit init",
        }
        .into(),
    );
    state
}

/// 在规划写操作前拒绝不支持的中心，避免把它当作未初始化的仓库重建或清除。
pub(crate) fn center_for_update(ctx: &RepoContext) -> Result<CenterState> {
    let state = inspect_center(ctx);
    if let Some(code @ ("format" | "db")) = state.error {
        return err(
            code,
            state.problem.unwrap_or_else(|| "无法读取中心数据".into()),
        );
    }
    Ok(state)
}

/// 运行 `aigit init` 之前的只读预检，用于判断 `aigit init` 是否会新建 git 仓库或补建初始空提交。
#[derive(Debug, Clone)]
pub struct InitPrecheck {
    pub git_repo: bool,
    pub has_target_commit: bool,
    pub target_branch: Option<String>,
}

/// 探测运行 `aigit init` 之前是否已有 git 仓库、目标分支名以及目标分支是否已有提交。
pub fn inspect_init_precheck(ctx: &RepoContext, main_branch: Option<&str>) -> InitPrecheck {
    let Some(g) = &ctx.git else {
        return InitPrecheck {
            git_repo: false,
            has_target_commit: false,
            target_branch: main_branch.map(str::to_string),
        };
    };
    let head_branch = g
        .run(&["symbolic-ref", "--quiet", "HEAD"])
        .ok()
        .filter(|o| o.code == 0)
        .and_then(|o| o.text().strip_prefix("refs/heads/").map(str::to_string));
    let target_branch = main_branch
        .map(str::to_string)
        .or_else(|| {
            g.config("aigit.main")
                .ok()
                .flatten()
                .filter(|s| !s.trim().is_empty())
        })
        .or(head_branch);
    let has_target_commit = match &target_branch {
        Some(b) => g
            .commit(&format!("refs/heads/{b}"))
            .ok()
            .flatten()
            .is_some(),
        None => g.commit("HEAD").ok().flatten().is_some(),
    };
    InitPrecheck {
        git_repo: true,
        has_target_commit,
        target_branch,
    }
}

/// 该按哪个提交看仓库设置：有中心的看主干，还没建的看将要用的分支。
pub fn settings_revision(ctx: &RepoContext, main_branch: Option<&str>) -> Result<Option<String>> {
    let Some(git) = &ctx.git else {
        return Ok(None);
    };
    if let Some(main) = git.main_commit()? {
        return Ok(Some(main));
    }
    let branch = inspect_init_precheck(ctx, main_branch).target_branch;
    let reference = branch.map_or_else(|| "HEAD".into(), |name| format!("refs/heads/{name}"));
    git.commit(&reference)
}

/// 生成 `aigit init` 完成后的补充说明（新建了 git 仓库或补建了初始空提交时照实说清）。
pub fn format_init_note(
    precheck: &InitPrecheck,
    branch: Option<&str>,
    commit: Option<&str>,
) -> Option<String> {
    let branch = branch
        .filter(|s| !s.is_empty())
        .or(precheck.target_branch.as_deref());
    let short = commit.map(aigit_plugin_kit::short_id);
    if !precheck.git_repo {
        Some(match (branch, short) {
            (Some(b), Some(c)) => format!("已自动新建 git 仓库（分支 {b}）并创建初始空提交 {c}"),
            (Some(b), None) => format!("已自动新建 git 仓库（分支 {b}）并创建初始空提交"),
            (None, Some(c)) => format!("已自动新建 git 仓库并创建初始空提交 {c}"),
            (None, None) => "已自动新建 git 仓库并创建初始空提交".into(),
        })
    } else if !precheck.has_target_commit {
        Some(match (branch, short) {
            (Some(b), Some(c)) => format!("分支 {b} 尚无提交，已自动创建初始空提交 {c}"),
            (Some(b), None) => format!("分支 {b} 尚无提交，已自动创建初始空提交"),
            (None, Some(c)) => format!("当前分支尚无提交，已自动创建初始空提交 {c}"),
            (None, None) => "当前分支尚无提交，已自动创建初始空提交".into(),
        })
    } else {
        None
    }
}

/// 运行 `aigit init [--main <分支>] --json`（保留稳定软链路径，避免在 `post-commit` 中固化版本号）。
pub fn run_init(dir: &Path, main_branch: Option<&str>) -> Result<Value> {
    let mut args = vec!["init"];
    if let Some(branch) = main_branch {
        args.push("--main");
        args.push(branch);
    }
    args.push("--json");
    let Some(exe) = crate::program::find_runnable_aigit() else {
        return err(
            "aigit_not_found",
            "无法运行 aigit：请确认 aigit 已安装并在 PATH 中",
        );
    };
    let mut cmd = aigit::command_with(dir, Some(exe.as_os_str()));
    cmd.env("AIGIT_EXE", &exe).args(&args);
    let Some(out) = aigit::output(&mut cmd, None) else {
        return err(
            "aigit_not_found",
            "无法运行 aigit：请确认 aigit 已安装并在 PATH 中",
        );
    };
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && val["ok"] != false {
        return Ok(val);
    }
    let code = map_error_code(val["error"].as_str());
    let msg = extract_error_message(&val, &out.stderr, "aigit init 失败");
    Err(Error::new(code, msg))
}

/// 删除中心（仅 `--remove --purge` 调用）：恢复/删除 aigit 安装的 git 钩子、删 `<common>/aigit/`、
/// 删 `refs/aigit/*` 引用、清本地 `aigit.main`。返回是否实际改动了内容。
pub fn purge_center(g: &Git) -> Result<bool> {
    let mut changed = crate::main_hook::remove_post_commit(g)?;
    if g.data_dir.exists() {
        fs::remove_dir_all(&g.data_dir)
            .map_err(|e| Error::new("io", format!("删除 {} 失败：{e}", g.data_dir.display())))?;
        changed = true;
    }
    for refname in g.list_refs("refs/aigit/")?.into_keys() {
        g.delete_ref(&refname)?;
        changed = true;
    }
    if g.unset_local_config("aigit.main")? {
        changed = true;
    }
    Ok(changed)
}

/// 检查 `aigit` 主程序是否在 `PATH` 上。
pub fn find_aigit_on_path() -> Option<PathBuf> {
    platform::find_program("aigit")
}

/// 安装范围为主检出、显式运行 setup 的目录和已接入的工作目录。
/// `aigit dirs` 不一定列出尚未接入的主检出。其余普通 Git 工作树不动。
pub fn list_workdirs(ctx: &RepoContext) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut push_unique = |p: PathBuf| {
        if !p.is_dir() {
            return;
        }
        let p = if p.is_absolute() {
            p
        } else {
            std::path::absolute(&p).unwrap_or(p)
        };
        let p = platform::strip_verbatim(p);
        let key = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(key) {
            dirs.push(p);
        }
    };
    let mut live_worktrees: HashSet<PathBuf> = HashSet::new();
    if let Some(git) = &ctx.git
        && let Ok(worktrees) = git.worktrees()
    {
        let common = fs::canonicalize(&git.common_dir).unwrap_or_else(|_| git.common_dir.clone());
        for wt in &worktrees {
            if wt.path.is_dir() {
                let key = fs::canonicalize(&wt.path).unwrap_or_else(|_| wt.path.clone());
                if key != common {
                    live_worktrees.insert(key);
                }
            }
        }
        if let Some(main) = worktrees.iter().find(|wt| wt.is_main)
            && let Some(path) = resolve_worktree_path(git, main, &common)
        {
            push_unique(path);
        }
    }
    if let Some(root) = ctx.project_dir() {
        push_unique(root.to_path_buf());
    }
    // 经 `aigit request`（`on_disk: true`）只读获取已接入的工作目录，绝不触发 `aigit dirs` 的主干对齐写入；
    // 并与本仓 live `git worktree list` 取交集，避免碰到普通未接入工作树或已删目录。
    if let Some(git) = &ctx.git
        && !live_worktrees.is_empty()
        && let Some(out) = aigit::run(
            &git.common_dir,
            &["request"],
            Some(
                br#"{"protocol":2,"op":"changes","all":true,"on_disk":true,"with":["dir"],"events":{"kinds":["dir_connected"],"limit":100000,"on_disk":true}}"#,
            ),
        )
        && out.status.success()
        && let Ok(val) = serde_json::from_slice::<Value>(&out.stdout)
        && val["ok"] == true
    {
        let mut add_if_live = |raw: &str| {
            let p = PathBuf::from(raw);
            if !p.is_dir() {
                return;
            }
            let key = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if live_worktrees.contains(&key) {
                push_unique(p);
            }
        };
        for ev in val["events"].as_array().into_iter().flatten() {
            if let Some(dir) = ev["data"]["dir"].as_str().filter(|s| !s.is_empty()) {
                add_if_live(dir);
            }
        }
        for ch in val["changes"].as_array().into_iter().flatten() {
            if let Some(dir) = ch["dir"]["path"].as_str().filter(|s| !s.is_empty()) {
                add_if_live(dir);
            }
        }
    }
    dirs
}

/// 将 `git worktree list` 的一条记录解析为工作目录路径：
/// 主检出若配置了 `core.worktree` 则优先解析该路径，同时避免 `--separate-git-dir`
/// 布局下把 git 公共目录当成工作目录。
fn resolve_worktree_path(git: &Git, wt: &git::WorktreeInfo, common_key: &Path) -> Option<PathBuf> {
    if let Some(configured) = configured_main_worktree(git, common_key) {
        return Some(configured);
    }
    let wt_key = fs::canonicalize(&wt.path).unwrap_or_else(|_| wt.path.clone());
    (wt_key != common_key).then(|| wt.path.clone())
}

fn configured_main_worktree(git: &Git, common_key: &Path) -> Option<PathBuf> {
    let raw = git.config_local("core.worktree").ok().flatten()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        git.common_dir.join(path)
    };
    let key = fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
    (key != common_key).then(|| platform::strip_verbatim(key))
}

/// 从 JSON 回答或 stderr 提取人类可读错误信息。
pub fn extract_error_message(val: &Value, stderr: &[u8], fallback: &str) -> String {
    if let Some(m) = val["message"].as_str().filter(|s| !s.trim().is_empty()) {
        return m.trim().to_string();
    }
    let err_text = String::from_utf8_lossy(stderr);
    let err_text = err_text.trim();
    if !err_text.is_empty() {
        return err_text.to_string();
    }
    fallback.to_string()
}

/// 将子命令 JSON 里的常见错误码映射为静态错误码。
pub fn map_error_code(raw: Option<&str>) -> &'static str {
    match raw {
        Some("not_a_repo") => "not_a_repo",
        Some("not_initialized") => "not_initialized",
        Some("format") => "format",
        Some("db") => "db",
        Some("no_branch") => "no_branch",
        Some("plugin_not_found") => "plugin_not_found",
        Some("taken") => "taken",
        Some("config") => "config",
        Some("usage") => "usage",
        Some("exists") => "exists",
        _ => "command_failed",
    }
}

#[cfg(test)]
#[path = "repo_tests.rs"]
mod tests;
