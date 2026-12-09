//! `aigit upstream reset`：一次把本机 `main` 分支和本机主干（`refs/aigit/main`）对齐到
//! 上次拉回的服务器主干（`refs/aigit/upstream/main`），并清掉分叉警报（`rewound`/`main_conflict`
//! 及过渡残留的 `apart`）。
//!
//! 用于服务器主干被 git 退回（`rewound`）或本机主干分叉/带违规落地提交后，
//! 代替手工分步运行 `git reset` 与额外 `aigit` 命令。

use crate::Result;
use crate::config::Config;
use crate::local::State;
use crate::run::Runner;
use crate::up::UPSTREAM_MAIN;
use aigit_plugin_kit::git::{Git, MAIN_REF};
use serde_json::{Value, json};

/// 把本机主干退回到上次拉回的服务器主干（`refs/aigit/upstream/main`）。
pub fn reset(git: &Git) -> Result<Value> {
    let cfg = Config::load(git)?;
    reset_with_config(git, &cfg)
}

/// 同 [`reset`]，复用单次读出的配置快照。
pub fn reset_with_config(git: &Git, cfg: &Config) -> Result<Value> {
    crate::role::check(cfg, crate::role::Need::Client)?;
    let _lock = crate::machine::acquire_pass_lock(&git.data_dir)?;

    let run = Runner::new(&git.common_dir);
    let Some(target) = run.rev(UPSTREAM_MAIN)? else {
        return crate::err(
            "no_upstream_main",
            "还没有拉回过服务器主干，先运行 aigit upstream",
        );
    };
    let previous = run.rev(MAIN_REF)?;
    let branch = &cfg.main_branch;
    let branch_ref = format!("refs/heads/{branch}");

    // 先处理检出 main 分支的非裸、非 prunable 工作树：若有未提交且冲突的修改，
    // git reset --keep 会直接拒绝，不动 refs/aigit/main。
    if let Some(wt) = git.worktree_on_branch(&branch_ref)? {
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

    let said = match previous.as_deref() {
        Some(expect) => run.request(&json!({
            "op": "set_main",
            "to": target,
            "expect": expect,
            "why": "aigit upstream reset",
        })),
        None => run.request(&json!({"op": "main"})),
    };
    crate::machine::checked(said)?;
    crate::compat::delete_legacy_seen_ref(&run);

    let state = State::open(&git.data_dir)?;
    for kind in crate::alarms::divergence_kinds() {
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
    format!("本机分支 {branch} 与主干已对齐到服务器主干 {main}")
}
