//! `install` / `uninstall`：按明确角色（`aigit-upstream.role` = `client` | `server`）
//! 登记本机或服务器插件；客户端先设 `aigit.landHere false` 再登记，卸载反序执行。

use crate::role::{self, ROLE_KEY, Role};
use crate::{NAME, Result};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};

pub const LAND_HERE_KEY: &str = "aigit.landHere";

/// 读本仓库本地 git 配置的全部值（`--local --get-all`，不继承全局/系统配置）。
fn local_config_all(git: &Git, key: &str) -> Result<Vec<String>> {
    let out =
        crate::run::Runner::new(&git.common_dir).git(&["config", "--local", "--get-all", key])?;
    match out.code {
        0 => Ok(out.text().lines().map(|l| l.trim().to_string()).collect()),
        1 => Ok(vec![]),
        _ => crate::err(
            "git",
            format!(
                "git config --local --get-all {key} 失败：{}",
                out.stderr.trim()
            ),
        ),
    }
}

/// 用 `--local --replace-all` 写入单值本地配置（兼容本地多值旧配置不崩），返回是否改了配置。
fn set_local_single(git: &Git, key: &str, value: &str) -> Result<bool> {
    let cur = local_config_all(git, key)?;
    if cur.len() == 1 && cur[0].eq_ignore_ascii_case(value) {
        return Ok(false);
    }
    crate::run::Runner::new(&git.common_dir).git_ok(&[
        "config",
        "--local",
        "--replace-all",
        key,
        value,
    ])?;
    Ok(true)
}

/// 用 `--local --unset-all` 清掉本地配置键。返回是否改了配置。
fn unset_local_all(git: &Git, key: &str) -> Result<bool> {
    if local_config_all(git, key)?.is_empty() {
        return Ok(false);
    }
    let out =
        crate::run::Runner::new(&git.common_dir).git(&["config", "--local", "--unset-all", key])?;
    match out.code {
        0 => Ok(true),
        5 => Ok(false),
        _ => crate::err(
            "git",
            format!(
                "git config --local --unset-all {key} 失败：{}",
                out.stderr.trim()
            ),
        ),
    }
}

/// 把本仓库的 `aigit.landHere` 设成 `false` 并复核生效值（拦住 `--worktree` 等高优先级覆盖）。
fn set_land_here_false(git: &Git) -> Result<bool> {
    let changed = set_local_single(git, LAND_HERE_KEY, "false")?;
    if !lands_here_disabled(git)? {
        return crate::err(
            "config",
            "已写入本地 aigit.landHere = false，但当前生效值仍不是 false（可能被 --worktree 或其他配置覆盖）；\
             请检查 git config --show-origin --get-all aigit.landHere",
        );
    }
    Ok(changed)
}

/// 把本仓库的 `aigit-upstream.role` 设成 `role` 并复核生效值。
fn set_role(git: &Git, role: &str) -> Result<bool> {
    let changed = set_local_single(git, ROLE_KEY, role)?;
    let eff = git.config(ROLE_KEY)?;
    if !eff
        .as_deref()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case(role))
    {
        return crate::err(
            "config",
            format!(
                "已写入本地 {ROLE_KEY} = {role}，但当前生效值被更高优先级配置覆盖；\
                 请检查 git config --show-origin --get-all {ROLE_KEY}"
            ),
        );
    }
    Ok(changed)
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
/// 仅对已配 `remote` 的客户端生效，且检查生效配置（`git.config`）——若用户经 `--local` /
/// `--global` / `--system` / `--worktree` 显式设置了 `aigit.landHere`（如 `true`），绝不静默覆盖。
///
/// 删除条件：2027-03-01 之后确认不再有旧版安装的客户端机器在跑时，可整体删除本函数及其在
/// `Machine::check_installed` 中的调用。
pub fn ensure_land_here_compat(git: &Git) -> Result<bool> {
    let info = role::inspect(git)?;
    if info.role != Role::Client || info.remote.is_none() || !info.has_pre_land {
        return Ok(false);
    }
    if git.config(LAND_HERE_KEY)?.is_some() {
        return Ok(false);
    }
    set_land_here_false(git)
}

/// 客户端登记：先核对角色与 `aigit-upstream.remote`，再设 `aigit.landHere false` 与
/// `aigit-upstream.role = client`，最后一次原子登记到 `aigit.preLand`、`aigit.onEvent`、`aigit.status`
/// （不再先删后加制造 `preLand` 空窗）。
pub fn install(git: &Git) -> Result<Value> {
    let info = role::inspect(git)?;
    if info
        .configured
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("server"))
    {
        return crate::err(
            "usage",
            "当前仓库角色是 server（aigit-upstream.role = server），不能作为客户端安装；如需切换请先运行 aigit upstream uninstall",
        );
    }
    if info.remote.is_none() {
        let is_bare = crate::run::Runner::new(&git.common_dir)
            .git(&["rev-parse", "--is-bare-repository"])
            .ok()
            .is_some_and(|o| o.code == 0 && o.text() == "true");
        let hint = if is_bare || info.has_server_dbs {
            "这是一个服务器/裸仓库且未配 aigit-upstream.remote；若要作为服务器安装状态插件请运行 aigit upstream install --server，客户端请先配置 git config aigit-upstream.remote <远端名>"
        } else {
            "未配置 aigit-upstream.remote，不能作为客户端安装；请先 git config aigit-upstream.remote <远端名>，或在服务器上运行 aigit upstream install --server"
        };
        return crate::err("usage", hint);
    }
    let mut changed = set_land_here_false(git)?;
    changed |= set_role(git, "client")?;
    let v = aigit_plugin_kit::aigit::set_points(
        &git.common_dir,
        NAME,
        &["--pre-land", "--on-event", "--status"],
        true,
    )?;
    changed |= v["changed"] == true;
    Ok(json!({"ok": true, "installed": true, "changed": changed, "role": "client"}))
}

/// 服务器登记：核对无 `remote`、无 `aigit.landHere false` 且无客户端钩子残留，写入
/// `aigit-upstream.role = server` 并只登记到 `aigit.status`；顺带缓存服务器机器号供只读 `status` 复用。
pub fn install_server(git: &Git) -> Result<Value> {
    let info = role::inspect(git)?;
    if info.remote.is_some() {
        return crate::err(
            "usage",
            "已配上游（aigit-upstream.remote），这是客户端仓库不是服务器；请去掉 --server 运行 aigit upstream install",
        );
    }
    if info
        .configured
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("client"))
    {
        return crate::err(
            "usage",
            "当前仓库角色是 client（aigit-upstream.role = client）；请先运行 aigit upstream uninstall 再运行 install --server",
        );
    }
    if info.lands_here_disabled {
        return crate::err(
            "config",
            "服务器仓库设置了 aigit.landHere false，会锁死服务器主干落地；\
             请先运行 aigit upstream uninstall（或清除全局/工作树里的 aigit.landHere）再运行 install --server",
        );
    }
    if info.has_pre_land || info.has_on_event {
        return crate::err(
            "config",
            "服务器仓库仍登记了客户端钩子（aigit.preLand / aigit.onEvent）；\
             请先运行 aigit upstream uninstall 再运行 install --server",
        );
    }
    let mut changed = set_role(git, "server")?;
    let v = aigit_plugin_kit::aigit::set_points(&git.common_dir, NAME, &["--status"], true)?;
    changed |= v["changed"] == true;
    // 在写命令里顺手缓存 server_machine 到 server.db，后续只读 status 不必重复起 aigit request main。
    let run = crate::run::Runner::new(&git.common_dir);
    let main_info = run.request(&json!({"op": "main"}));
    if let Some(mid) = main_info["machine"].as_str().filter(|s| !s.is_empty())
        && let Ok(srv) = crate::server_state::ServerState::open(&git.data_dir)
    {
        let _ = srv.set_meta(crate::server_state::SERVER_MACHINE_META, mid);
    }
    Ok(json!({"ok": true, "installed": true, "changed": changed, "role": "server"}))
}

/// 当前仓库是否已按对应角色完整安装好插件（统一委派给 `role::inspect`）。
pub fn is_installed(git: &Git) -> Result<bool> {
    Ok(role::inspect(git)?.installed)
}

/// 撤掉登记：先撤掉插件登记并停本机服务（停服失败直接报错，绝不提前放开 `aigit.landHere`），
/// 最后拿掉 `aigit.landHere` 与 `aigit-upstream.role`。
pub fn uninstall(git: &Git) -> Result<Value> {
    let v = aigit_plugin_kit::aigit::set_points(
        &git.common_dir,
        NAME,
        &["--pre-land", "--on-event", "--status"],
        false,
    )?;
    let mut changed = v["changed"] == true;
    crate::daemon::stop(git)?;
    changed |= unset_local_all(git, LAND_HERE_KEY)?;
    changed |= unset_local_all(git, ROLE_KEY)?;
    let mut out = json!({
        "ok": true,
        "installed": v["installed"].as_bool().unwrap_or(false),
        "changed": changed,
    });
    if let Some(still) = v.get("still") {
        out["still"] = still.clone();
    }
    Ok(out)
}
