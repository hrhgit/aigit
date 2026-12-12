//! `aigit multi stop` 与 `aigit multi start`：保留配置与远端身份地暂停和恢复多机同步。

use crate::config::Config;
use crate::daemon_support::{ensure_daemon_started, wait_daemon_stopped};
use crate::{ROUND_LOCK_WAIT_SECS, Repo, Result, err};
use aigit_plugin_kit::fsutil;
use serde_json::{Value, json};
use std::time::Duration;

/// 执行 `aigit multi stop`：写本机 `aigit-multi.paused=true`，等常驻正常放锁退出后再返回。可重跑。
pub fn stop(repo: &Repo) -> Result<(Value, String)> {
    let (_cfg, installed) = Config::load_with_installed(repo)?;
    if !installed {
        return err(
            "not_installed",
            "还没有接上远端：先运行 aigit multi install <远端>",
        );
    }

    let prev_local = repo.config_local_all("aigit-multi.paused")?;
    let changed = prev_local != ["true"];
    if changed {
        repo.checked(&[
            "config",
            "--local",
            "--replace-all",
            "aigit-multi.paused",
            "true",
        ])?;
    }

    let was_running = fsutil::probe_lock_busy(&repo.daemon_lock_path())?;
    if was_running {
        let limit = Duration::from_secs(ROUND_LOCK_WAIT_SECS);
        if !wait_daemon_stopped(repo, limit)? {
            return err(
                "timeout",
                format!(
                    "已写入 aigit-multi.paused=true，但等待同步程序放锁退出超过 {ROUND_LOCK_WAIT_SECS} 秒；可运行 aigit multi status 查看状态"
                ),
            );
        }
    }

    let out = json!({
        "ok": true,
        "paused": true,
        "running": false,
        "stopped": was_running,
        "changed": changed,
    });
    let text = if was_running {
        "aigit-multi：已停用多机同步，同步程序已退出（配置和远端身份保留；运行 aigit multi start 恢复）"
    } else if changed {
        "aigit-multi：已停用多机同步（同步程序原本未在运行；运行 aigit multi start 恢复）"
    } else {
        "aigit-multi：多机同步已是停用状态（运行 aigit multi start 恢复）"
    };
    Ok((out, text.to_string()))
}

/// 执行 `aigit multi start`：清掉 `aigit-multi.paused` 并拉起后台常驻，下一轮自动补齐停用期间内容。可重跑。
pub fn start(repo: &Repo) -> Result<(Value, String)> {
    let (prev_cfg, installed) = Config::load_with_installed(repo)?;
    if !installed {
        return err(
            "not_installed",
            "还没有接上远端：先运行 aigit multi install <远端>",
        );
    }

    let (cfg, changed) = clear_paused(repo)?;

    let (started, pid) = ensure_daemon_started(repo, false)?;
    let remote = cfg.remote.as_deref().unwrap_or("");
    let out = json!({
        "ok": true,
        "paused": false,
        "running": true,
        "started": started,
        "changed": changed,
        "pid": pid,
    });
    let text = if started && prev_cfg.paused {
        format!(
            "aigit-multi：已恢复多机同步并启动同步程序（远端 {remote}，每 {} 秒问一次远端）",
            cfg.poll_interval
        )
    } else if started {
        format!(
            "aigit-multi：已启动同步程序（远端 {remote}，每 {} 秒问一次远端）",
            cfg.poll_interval
        )
    } else if let Some(p) = pid {
        format!("aigit-multi：同步程序已在运行（PID {p}）")
    } else {
        "aigit-multi：同步程序已在运行".to_string()
    };
    Ok((out, text))
}

/// 清除本仓库的停用标记（若上级配置设了 `paused=true`，在本仓库显式写 `false` 覆盖）。
pub(crate) fn clear_paused(repo: &Repo) -> Result<(Config, bool)> {
    let mut cfg = Config::load(repo)?;
    let prev_local = repo.config_local_all("aigit-multi.paused")?;
    let mut changed = false;
    if !prev_local.is_empty() && cfg.paused {
        unset_local_paused(repo)?;
        changed = true;
        cfg = Config::load(repo)?;
    }
    if cfg.paused {
        // 上级（全局或系统）配置设了 aigit-multi.paused=true：在本仓库显式写 false 覆盖。
        repo.checked(&[
            "config",
            "--local",
            "--replace-all",
            "aigit-multi.paused",
            "false",
        ])?;
        changed = true;
        cfg = Config::load(repo)?;
    }
    Ok((cfg, changed))
}

fn unset_local_paused(repo: &Repo) -> Result<()> {
    let out = repo.run(&["config", "--local", "--unset-all", "aigit-multi.paused"])?;
    match out.code {
        0 | 5 => Ok(()),
        _ => err(
            "config",
            format!("清除配置 aigit-multi.paused 失败：{}", out.stderr.trim()),
        ),
    }
}
