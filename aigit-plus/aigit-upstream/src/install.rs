//! `install` / `uninstall`：登记本机同步插件并设上 `aigit.landHere false`，
//! 让内核从根本上保证本机中心绝不自己推进主干。

use crate::{NAME, Result};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};

pub const LAND_HERE_KEY: &str = "aigit.landHere";

fn plugin(git: &Git, args: &[&str]) -> Result<Value> {
    let run = crate::run::Runner::new(&git.common_dir);
    let mut full = vec!["plugin"];
    full.extend(args);
    full.push("--json");
    crate::machine::checked(run.aigit(&full))
}

/// 读本仓库本地 git 配置（`--local`，不继承全局/系统配置）。
fn local_config(git: &Git, key: &str) -> Result<Option<String>> {
    let out = crate::run::Runner::new(&git.common_dir).git(&["config", "--local", "--get", key])?;
    match out.code {
        0 => Ok(Some(out.text())),
        1 => Ok(None),
        _ => crate::err(
            "git",
            format!("git config --local --get {key} 失败：{}", out.stderr.trim()),
        ),
    }
}

/// 把本仓库的 `aigit.landHere` 设成 `false`（已为 `false` 时不改）。返回是否改了配置。
fn set_land_here_false(git: &Git) -> Result<bool> {
    if local_config(git, LAND_HERE_KEY)?
        .as_deref()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("false"))
    {
        return Ok(false);
    }
    crate::run::Runner::new(&git.common_dir).git_ok(&[
        "config",
        "--local",
        LAND_HERE_KEY,
        "false",
    ])?;
    Ok(true)
}

/// 拿掉本仓库本地的 `aigit.landHere` 配置（本来就没设时什么也不做）。返回是否改了配置。
fn unset_land_here(git: &Git) -> Result<bool> {
    if local_config(git, LAND_HERE_KEY)?.is_none() {
        return Ok(false);
    }
    let out = crate::run::Runner::new(&git.common_dir).git(&[
        "config",
        "--local",
        "--unset-all",
        LAND_HERE_KEY,
    ])?;
    match out.code {
        0 => Ok(true),
        5 => Ok(false),
        _ => crate::err(
            "git",
            format!(
                "git config --local --unset-all {LAND_HERE_KEY} 失败：{}",
                out.stderr.trim()
            ),
        ),
    }
}

/// 本机中心当前是否已关掉自己推进主干（`aigit.landHere` 为 `false`/`no`/`off`/`0`，
/// 与内核 `crates/aigit-core/src/queue/runner.rs::lands_here` 口径一致）。
pub fn lands_here_disabled(git: &Git) -> Result<bool> {
    let set = git.config(LAND_HERE_KEY)?;
    Ok(matches!(
        set.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("false" | "no" | "off" | "0")
    ))
}

/// 过渡兼容：2026-12-08 之前运行过 `aigit upstream install` 的旧客户端机器只登记了
/// `aigit.preLand`、未设 `aigit.landHere false`，下次同步时自动补设（集中在一处）。
/// 若用户显式设置了 `aigit.landHere`（如 `true`），不静默覆盖，交由警报提示。
///
/// 删除条件：2027-03-01 之后确认不再有旧版安装的客户端机器在跑时，可整体删除本函数及其在
/// `Machine::check_installed` 中的调用。
pub fn ensure_land_here_compat(git: &Git) -> Result<bool> {
    let pre = git.config_all("aigit.preLand")?;
    if !pre.iter().any(|n| n.trim() == NAME) {
        return Ok(false);
    }
    if local_config(git, LAND_HERE_KEY)?.is_some() {
        return Ok(false);
    }
    set_land_here_false(git)
}

/// 客户端登记：先设上 `aigit.landHere false`（即使中途被杀，本机也绝不会自己推进主干），
/// 再登记到 `aigit.preLand`（放在最后，让本机其他检查先跑）、`aigit.onEvent` 和 `aigit.status`。
pub fn install(git: &Git) -> Result<Value> {
    let mut changed = set_land_here_false(git)?;
    let pre = git.config_all("aigit.preLand")?;
    let last = pre.last().map(|s| s.trim()) == Some(NAME);
    if pre.iter().any(|n| n.trim() == NAME) && !last {
        plugin(git, &["remove", NAME, "--pre-land"])?;
        changed = true;
    }
    let v = plugin(git, &["add", NAME, "--pre-land", "--on-event", "--status"])?;
    changed |= v["changed"] == true;
    Ok(json!({"ok": true, "installed": true, "changed": changed, "role": "client"}))
}

/// 服务器登记：只登记到 `aigit.status`，让服务器的 `aigit status` 显示信箱与多机警报；
/// 不设 `aigit.landHere false` 也不登记 `pre-land`/`on-event`，避免干扰服务器正常落地。
pub fn install_server(git: &Git) -> Result<Value> {
    if git
        .config("aigit-upstream.remote")?
        .is_some_and(|r| !r.trim().is_empty())
    {
        return crate::err(
            "usage",
            "已配上游（aigit-upstream.remote），这是客户端仓库不是服务器；请去掉 --server 运行 aigit upstream install",
        );
    }
    let v = plugin(git, &["add", NAME, "--status"])?;
    let changed = v["changed"] == true;
    Ok(json!({"ok": true, "installed": true, "changed": changed, "role": "server"}))
}

/// 当前仓库是否已按对应角色安装好插件（客户端查 `landHere false` + `preLand`，服务器查 `aigit.status`）。
pub fn is_installed(git: &Git, has_remote: bool) -> Result<bool> {
    if has_remote {
        Ok(lands_here_disabled(git)?
            && git
                .config_all("aigit.preLand")?
                .iter()
                .any(|s| s.trim() == NAME))
    } else {
        Ok(git
            .config_all("aigit.status")?
            .iter()
            .any(|s| s.trim() == NAME))
    }
}

/// 撤掉登记：先撤掉插件登记并停本机服务，最后再拿掉 `aigit.landHere`（即使中途被杀也不会提前放开本机落地）。
pub fn uninstall(git: &Git) -> Result<Value> {
    let v = plugin(
        git,
        &["remove", NAME, "--pre-land", "--on-event", "--status"],
    )?;
    let mut changed = v["changed"] == true;
    let _ = crate::daemon::stop(git);
    changed |= unset_land_here(git)?;
    Ok(json!({"ok": true, "installed": false, "changed": changed}))
}
