//! `aigit setup --remote` 动手前的远端与分支预检：
//!
//! 1. 本机目标主分支还没有任何提交（如刚 `git clone` 落到未出生的空分支）而远端已有其它分支或已接入机器时，
//!    在建中心、造空根提交之前停下说清；只有远端完全为空且本机无提交时才照常起头。
//! 2. 本机目标主分支已有提交，但远端已有其它分支且没有本机主分支时，同样在改动仓库之前停下。

use crate::remote::RemotePlan;
use crate::repo::{CenterState, RepoContext};
use aigit_plugin_kit::git::{self, Git};
use aigit_plugin_kit::platform::{self, TimedOutput};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

const DEFAULT_REMOTE_TIMEOUT_SECS: u64 = 120;

/// 预检发现不能直接动手时的阻断信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreflightBlock {
    pub code: &'static str,
    pub message: String,
    pub hint: String,
}

#[derive(Debug, Default)]
struct RemoteSnapshot {
    heads: BTreeMap<String, String>,
    machines: BTreeMap<String, String>,
}

/// 在 `aigit init` 与任何写操作之前核对本机主分支与远端状态。
pub(crate) fn check_remote_branch(
    ctx: &RepoContext,
    center: &CenterState,
    main_branch_opt: Option<&str>,
    rp: &RemotePlan,
) -> Option<PreflightBlock> {
    let (local_branch, local_unborn) = detect_local_branch(ctx, center, main_branch_opt)?;
    let snap = match ls_remote_snapshot(ctx, &rp.remote_target) {
        Ok(s) => s,
        Err(block) => return Some(block),
    };
    evaluate_preflight(
        ctx,
        center.initialized,
        rp,
        &local_branch,
        local_unborn,
        &snap,
    )
}

fn detect_local_branch(
    ctx: &RepoContext,
    center: &CenterState,
    main_branch_opt: Option<&str>,
) -> Option<(String, bool)> {
    if center.initialized {
        let branch = center
            .branch
            .clone()
            .or_else(|| {
                ctx.git
                    .as_ref()
                    .and_then(|g| g.config("aigit.main").ok().flatten())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "main".to_string());
        return Some((branch, false));
    }

    if let Some(git) = &ctx.git {
        let branch = main_branch_opt
            .map(str::to_string)
            .or_else(|| {
                git.config("aigit.main")
                    .ok()
                    .flatten()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| symbolic_head_branch(ctx.aigit_cwd()))?;
        let refname = format!("refs/heads/{branch}");
        let out = git
            .run(&["rev-parse", "--verify", "--quiet", &refname])
            .ok()?;
        let unborn = match out.code {
            0 => false,
            1 => true,
            _ => return None,
        };
        return Some((branch, unborn));
    }

    let branch = main_branch_opt
        .map(str::to_string)
        .or_else(|| default_init_branch(&ctx.start))
        .unwrap_or_else(|| "main".to_string());
    Some((branch, true))
}

fn symbolic_head_branch(dir: &Path) -> Option<String> {
    let mut cmd = git::command(dir);
    cmd.args(["symbolic-ref", "--quiet", "HEAD"]);
    let out = git::output(&mut cmd, None).ok()?;
    if out.code != 0 {
        return None;
    }
    let text = out.text();
    text.strip_prefix("refs/heads/")
        .filter(|b| !b.is_empty())
        .map(str::to_string)
}

fn default_init_branch(dir: &Path) -> Option<String> {
    let mut cmd = git::command(dir);
    cmd.args(["config", "--get", "init.defaultBranch"]);
    let out = git::output(&mut cmd, None).ok()?;
    if out.code != 0 {
        return None;
    }
    let text = out.text();
    (!text.is_empty()).then_some(text)
}

fn remote_timeout(git: Option<&Git>) -> Option<Duration> {
    let secs = git
        .and_then(|g| g.config("aigit-multi.remoteTimeout").ok().flatten())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_REMOTE_TIMEOUT_SECS);
    (secs > 0).then(|| Duration::from_secs(secs))
}

fn ls_remote_snapshot(
    ctx: &RepoContext,
    remote_target: &str,
) -> std::result::Result<RemoteSnapshot, PreflightBlock> {
    let mut cmd = match &ctx.git {
        Some(g) => g.command(),
        None => git::command(&ctx.start),
    };
    cmd.env("LC_ALL", "C")
        .env("LANG", "C")
        .env_remove("LANGUAGE")
        .args([
            "ls-remote",
            remote_target,
            "refs/heads/*",
            "refs/aigit/machines/*",
        ]);
    let timeout = remote_timeout(ctx.git.as_ref());
    let out = match platform::run_with_timeout(&mut cmd, None, timeout) {
        Ok(TimedOutput::Completed(o)) => git::Out::from_output(o),
        Ok(TimedOutput::TimedOut { elapsed }) => {
            let secs = elapsed.as_secs().max(timeout.map_or(0, |d| d.as_secs()));
            return Err(PreflightBlock {
                code: "timeout",
                message: format!(
                    "访问远端 {remote_target} 超时（已等 {secs} 秒）；已停止，未改动仓库"
                ),
                hint: format!(
                    "请检查网络连接和远端 {remote_target} 是否可达，修好后重跑同一条命令"
                ),
            });
        }
        Err(e) => {
            return Err(PreflightBlock {
                code: "remote_error",
                message: format!("无法启动 git 检查远端 {remote_target}：{e}"),
                hint: "请确认 git 可用后重跑同一条命令".into(),
            });
        }
    };
    if out.code != 0 {
        return Err(classify_ls_remote_error(remote_target, &out.stderr));
    }
    Ok(parse_ls_remote_snapshot(&out.text()))
}

fn parse_ls_remote_snapshot(stdout: &str) -> RemoteSnapshot {
    let mut snap = RemoteSnapshot::default();
    for line in stdout.lines() {
        let Some((oid, refname)) = line.split_once('\t') else {
            continue;
        };
        let oid = oid.trim();
        let refname = refname.trim();
        if oid.is_empty() || refname.is_empty() {
            continue;
        }
        if let Some(branch) = refname.strip_prefix("refs/heads/")
            && !branch.is_empty()
        {
            snap.heads.insert(branch.to_string(), oid.to_string());
        } else if let Some(machine) = refname.strip_prefix("refs/aigit/machines/")
            && !machine.is_empty()
            && !machine.contains('/')
        {
            snap.machines.insert(machine.to_string(), oid.to_string());
        }
    }
    snap
}

fn classify_ls_remote_error(remote_target: &str, stderr: &str) -> PreflightBlock {
    let trimmed = stderr.trim();
    let lower = trimmed.to_ascii_lowercase();
    let (code, hint) = if lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("host key verification failed")
        || lower.contains("repository not found")
        || lower.contains("access denied")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("http 401")
        || lower.contains("http 403")
    {
        (
            "auth",
            format!("请检查远端 {remote_target} 的访问权限、SSH 密钥或凭据，修好后重跑同一条命令"),
        )
    } else if lower.contains("could not resolve host")
        || lower.contains("failed to connect")
        || lower.contains("connection refused")
        || lower.contains("connection timed out")
        || lower.contains("network is unreachable")
        || lower.contains("no route to host")
        || lower.contains("does not appear to be a git repository")
        || lower.contains("no such file or directory")
    {
        (
            "offline",
            format!("请检查远端 {remote_target} 路径与网络连接，修好后重跑同一条命令"),
        )
    } else {
        (
            "remote_error",
            format!("请排查远端 {remote_target} 报错后重跑同一条命令"),
        )
    };
    let detail = if trimmed.is_empty() {
        "git ls-remote 失败"
    } else {
        trimmed
    };
    PreflightBlock {
        code,
        message: format!("无法访问远端 {remote_target}：{detail}；已停止，未改动仓库"),
        hint,
    }
}

fn evaluate_preflight(
    ctx: &RepoContext,
    center_initialized: bool,
    rp: &RemotePlan,
    local_branch: &str,
    local_unborn: bool,
    snap: &RemoteSnapshot,
) -> Option<PreflightBlock> {
    let remote_empty = snap.heads.is_empty() && snap.machines.is_empty();
    if remote_empty {
        return None;
    }
    let branches: Vec<&str> = snap.heads.keys().map(String::as_str).collect();
    let machines_note = if snap.machines.is_empty() {
        String::new()
    } else {
        format!("（以及 {} 台已接入机器）", snap.machines.len())
    };

    if local_unborn {
        if !branches.is_empty() && !snap.heads.contains_key(local_branch) {
            let (msg, hint) = if branches.len() == 1 {
                let target = branches[0];
                (
                    format!(
                        "本机分支 {local_branch} 还没有任何提交，而远端已有分支 {target}{machines_note}；已停止，未建中心、未造空提交"
                    ),
                    checkout_hint(ctx, rp, target, false),
                )
            } else {
                (
                    format!(
                        "本机分支 {local_branch} 还没有任何提交，而远端已有分支 {}{machines_note}；已停止，未建中心、未造空提交",
                        branches.join("、")
                    ),
                    "请先切到要共用的分支（例如 git checkout <分支>），再重跑同一条命令".into(),
                )
            };
            return Some(PreflightBlock {
                code: "branch_mismatch",
                message: msg,
                hint,
            });
        }
        if snap.heads.contains_key(local_branch) {
            return Some(PreflightBlock {
                code: "unborn_branch",
                message: format!(
                    "本机分支 {local_branch} 还没有任何提交，而远端已有分支 {local_branch}{machines_note}；已停止，未建中心、未造空提交"
                ),
                hint: checkout_hint(ctx, rp, local_branch, false),
            });
        }
        return Some(PreflightBlock {
            code: "unborn_branch",
            message: format!(
                "本机分支 {local_branch} 还没有任何提交，而远端已有 {} 台已接入机器；已停止，未建中心、未造空提交",
                snap.machines.len()
            ),
            hint: "请先确认远端主分支与状态后再重跑同一条命令".into(),
        });
    }

    if !branches.is_empty() && !snap.heads.contains_key(local_branch) {
        let (msg, hint) = if branches.len() == 1 {
            let target = branches[0];
            (
                format!(
                    "远端已有分支 {target}{machines_note}，没有 {local_branch}（本机是 {local_branch}）；已停止，未改动仓库"
                ),
                checkout_hint(ctx, rp, target, center_initialized),
            )
        } else {
            (
                format!(
                    "远端已有分支 {}{machines_note}，没有 {local_branch}（本机是 {local_branch}）；已停止，未改动仓库",
                    branches.join("、")
                ),
                "请先切到要共用的分支并对齐主分支后再重跑同一条命令".into(),
            )
        };
        return Some(PreflightBlock {
            code: "branch_mismatch",
            message: msg,
            hint,
        });
    }
    None
}

fn checkout_hint(
    ctx: &RepoContext,
    rp: &RemotePlan,
    target: &str,
    center_initialized: bool,
) -> String {
    let config_tail = if center_initialized {
        format!(" && git config aigit.main {target}")
    } else {
        String::new()
    };
    let has_local_or_tracking = ctx.git.as_ref().is_some_and(|g| {
        ref_exists(g, &format!("refs/heads/{target}"))
            || ref_exists(g, &format!("refs/remotes/{}/{target}", rp.remote_name))
    });
    if has_local_or_tracking {
        format!("请先运行 git checkout {target}{config_tail}，再重跑同一条命令")
    } else if rp.remote_exists {
        format!(
            "请先运行 git fetch {} && git checkout {target}{config_tail}，再重跑同一条命令",
            rp.remote_name
        )
    } else {
        format!(
            "请先克隆远端或拉取 {target} 分支（如 git clone -b {target} {}），再重跑同一条命令",
            rp.remote_target
        )
    }
}

fn ref_exists(git: &Git, refname: &str) -> bool {
    git.run(&["rev-parse", "--verify", "--quiet", refname])
        .is_ok_and(|o| o.code == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ls_remote_heads_and_machines() {
        let raw = "\
1111111111111111111111111111111111111111\trefs/heads/master
2222222222222222222222222222222222222222\trefs/aigit/machines/m1
3333333333333333333333333333333333333333\trefs/aigit/v/c1/v1
";
        let snap = parse_ls_remote_snapshot(raw);
        assert_eq!(snap.heads.len(), 1);
        assert!(snap.heads.contains_key("master"));
        assert_eq!(snap.machines.len(), 1);
        assert!(snap.machines.contains_key("m1"));
    }
}
