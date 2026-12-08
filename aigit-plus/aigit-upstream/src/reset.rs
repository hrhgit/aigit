//! `aigit upstream reset`：一次把本机 `main` 分支、本机主干（`refs/aigit/main`）和
//! 已见服务器主干（`refs/aigit/upstream/seen`）对齐到上次拉回的服务器主干
//! （`refs/aigit/upstream/main`），并清掉 `rewound`/`apart`/`main_conflict` 警报。
//!
//! 用于服务器主干被 git 退回（`rewound`）或本机主干分叉/带违规落地提交后，
//! 代替手工分步运行 `git reset` 与额外 `aigit` 命令，且原子更新 `SEEN_MAIN` 避免
//! reset 到下次同步之间服务器再次退回时漏检。

use crate::Result;
use crate::local::State;
use crate::mainline::SEEN_MAIN;
use crate::run::Runner;
use crate::up::UPSTREAM_MAIN;
use aigit_plugin_kit::git::{Git, MAIN_REF};
use serde_json::{Value, json};
use std::path::PathBuf;

/// 把本机主干退回到上次拉回的服务器主干（`refs/aigit/upstream/main`）。
pub fn reset(git: &Git) -> Result<Value> {
    let lock_dir = git.data_dir.join("upstream");
    std::fs::create_dir_all(&lock_dir)?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_dir.join("pass.lock"))?;
    lock.lock()?;

    let run = Runner::new(&git.common_dir);
    let Some(target) = run.rev(UPSTREAM_MAIN)? else {
        return crate::err(
            "no_upstream_main",
            "还没有拉回过服务器主干，先运行 aigit upstream",
        );
    };
    let previous = run.rev(MAIN_REF)?;
    let branch = git
        .config("aigit.main")?
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "main".to_string());
    let branch_ref = format!("refs/heads/{branch}");

    // 先处理检出 main 分支的工作树：若有未提交且冲突的修改，git reset --keep 会直接拒绝，
    // 不动 refs/aigit/main 和 SEEN_MAIN。
    if let Some(wt) = worktree_on_branch(&run, &branch_ref)? {
        let out = run.at(&wt).git(&["reset", "--keep", &target])?;
        if out.code != 0 {
            return crate::err(
                "git",
                format!(
                    "无法在 {} 把分支 {branch} 退回到 {}：{}",
                    wt.display(),
                    aigit_plugin_kit::short_id(&target),
                    out.stderr.trim()
                ),
            );
        }
    } else if run.rev(&branch_ref)?.is_some() {
        run.git_ok(&["update-ref", &branch_ref, &target])?;
    }

    run.git_ok(&["update-ref", MAIN_REF, &target])?;
    let said = run.request(&json!({"op": "main"}));
    crate::machine::checked(said)?;
    run.git_ok(&["update-ref", SEEN_MAIN, &target])?;

    let state = State::open(&git.data_dir)?;
    for kind in ["rewound", "apart", "main_conflict"] {
        state.clear_alarm(kind)?;
    }

    Ok(json!({
        "ok": true,
        "main": target,
        "branch": branch,
        "previous": previous,
    }))
}

pub fn render(v: &Value) -> String {
    let main = v["main"].as_str().map_or("-", aigit_plugin_kit::short_id);
    let branch = v["branch"].as_str().unwrap_or("main");
    format!("本机分支 {branch}、主干与已见位置已对齐到服务器主干 {main}")
}

/// 找出当前检出 `branch_ref`（如 `refs/heads/main`）的工作树路径。
fn worktree_on_branch(run: &Runner, branch_ref: &str) -> Result<Option<PathBuf>> {
    let out = run.git(&["worktree", "list", "--porcelain"])?;
    if out.code != 0 {
        return Ok(None);
    }
    let text = out.text();
    let mut cur_path: Option<PathBuf> = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            cur_path = Some(PathBuf::from(path));
        } else if let Some(branch) = line.strip_prefix("branch ") {
            if branch == branch_ref
                && let Some(path) = cur_path.take()
            {
                return Ok(Some(path));
            }
        } else if line.trim().is_empty() {
            cur_path = None;
        }
    }
    Ok(None)
}
