//! `install` / `uninstall`：所有写入的配置键与登记的 hook 点统一由单一清单定义，
//! `install`、`uninstall` 和 `--help` 全部查这一张清单。
//!
//! 客户端安装先按 git 规则选远端、核对 `remote.<名>.url` 并做一次只读 `info` 往返确认连得上，
//! 通过后才关本机落地、写角色与登记 hook；支持在 `client` 与 `server` 之间直接原地切换并可中断重跑。

use crate::config::{Config, Where};
use crate::link::Link;
use crate::local::{DivergenceKind, State};
use crate::pipe::PipeLink;
use crate::role::ROLE_KEY;
use crate::run::Runner;
use crate::{NAME, PROTOCOL, Result};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::time::Duration;

pub const LAND_HERE_KEY: &str = "aigit.landHere";
pub const LANDINGS_FROM_KEY: &str = "aigit.landingsFrom";
pub const REMOTE_KEY: &str = "aigit-upstream.remote";
pub const REMOTE_AUTO_KEY: &str = "aigit-upstream.remoteAuto";

const INSTALL_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// 单个 hook 登记点（命令行参数与对应 git 配置键写在一处）。
#[derive(Debug, Clone, Copy)]
pub struct HookPoint {
    pub flag: &'static str,
    pub config_key: &'static str,
}

const POINT_PRE_LAND: HookPoint = HookPoint {
    flag: "--pre-land",
    config_key: "aigit.preLand",
};
const POINT_ON_EVENT: HookPoint = HookPoint {
    flag: "--on-event",
    config_key: "aigit.onEvent",
};
const POINT_STATUS: HookPoint = HookPoint {
    flag: "--status",
    config_key: "aigit.status",
};

/// 客户端角色登记的全部 hook 点。
pub const CLIENT_POINTS: &[HookPoint] = &[POINT_PRE_LAND, POINT_ON_EVENT, POINT_STATUS];
/// 客户端相对服务器多出的 hook 点（切到服务器时撤掉）。
const CLIENT_ONLY_POINTS: &[HookPoint] = &[POINT_PRE_LAND, POINT_ON_EVENT];
/// 服务器角色登记的 hook 点。
pub const SERVER_POINTS: &[HookPoint] = &[POINT_STATUS];
/// 卸载时统一撤掉的全部 hook 点。
pub const ALL_POINTS: &[HookPoint] = &[POINT_PRE_LAND, POINT_ON_EVENT, POINT_STATUS];

/// 客户端写入的配置键（`REMOTE_KEY`/`REMOTE_AUTO_KEY` 仅在自动选远端时写入）。
pub const CLIENT_CONFIG_KEYS: &[&str] = &[
    LAND_HERE_KEY,
    LANDINGS_FROM_KEY,
    ROLE_KEY,
    REMOTE_KEY,
    REMOTE_AUTO_KEY,
];
/// 卸载时固定清除的本地配置键（自动写入的 `REMOTE_KEY` 与 `REMOTE_AUTO_KEY` 另按标记清除）。
const UNINSTALL_ALWAYS_KEYS: &[&str] = &[LAND_HERE_KEY, LANDINGS_FROM_KEY, ROLE_KEY];

fn join_point_keys(points: &[HookPoint]) -> String {
    points
        .iter()
        .map(|p| p.config_key)
        .collect::<Vec<_>>()
        .join("、")
}

/// `install --help` 说明（直接从安装清单生成）。
pub fn install_about() -> String {
    format!(
        "登记插件（客户端写 {} 并登记 {}；加 --server 写 {} 并只登记 {}；支持直接切换角色）",
        CLIENT_CONFIG_KEYS.join("、"),
        join_point_keys(CLIENT_POINTS),
        ROLE_KEY,
        join_point_keys(SERVER_POINTS),
    )
}

/// `uninstall --help` 说明（直接从安装清单生成）。
pub fn uninstall_about() -> String {
    format!(
        "撤掉登记（撤掉 {}，停本机服务，清除 {} 及自动写入的 {}、{}）",
        join_point_keys(ALL_POINTS),
        UNINSTALL_ALWAYS_KEYS.join("、"),
        REMOTE_KEY,
        REMOTE_AUTO_KEY,
    )
}

/// 用 `--local --replace-all` 写入单值本地配置（兼容本地多值旧配置不崩），返回是否改了配置。
fn set_local_single(git: &Git, key: &str, value: &str) -> Result<bool> {
    let cur = git.config_local_all(key)?;
    if cur.len() == 1 && cur[0].trim().eq_ignore_ascii_case(value) {
        return Ok(false);
    }
    Runner::new(&git.common_dir).git_ok(&["config", "--local", "--replace-all", key, value])?;
    Ok(true)
}

/// 用 `--local --unset-all` 清掉本地配置键。返回是否改了配置。
fn unset_local_all(git: &Git, key: &str) -> Result<bool> {
    if git.config_local_all(key)?.is_empty() {
        return Ok(false);
    }
    let out = Runner::new(&git.common_dir).git(&["config", "--local", "--unset-all", key])?;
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

/// 把本仓库的 `aigit.landHere` 设成 `false`（同时设 `aigit.landingsFrom` 指向
/// `refs/aigit/upstream/main`）并复核生效值（拦住 `--worktree` 等高优先级覆盖）。
pub(crate) fn set_land_here_false(git: &Git) -> Result<bool> {
    let mut changed = set_local_single(git, LAND_HERE_KEY, "false")?;
    if !lands_here_disabled(git)? {
        return crate::err(
            "config",
            "已写入本地 aigit.landHere = false，但当前生效值仍不是 false（可能被 --worktree 或其他配置覆盖）；\
             请检查 git config --show-origin --get-all aigit.landHere",
        );
    }
    changed |= set_landings_from_upstream(git)?;
    Ok(changed)
}

/// 把本仓库的 `aigit.landingsFrom` 设成 `refs/aigit/upstream/main`（区分大小写比对）并复核生效值。
pub(crate) fn set_landings_from_upstream(git: &Git) -> Result<bool> {
    let want = crate::up::UPSTREAM_MAIN;
    let cur = git.config_local_all(LANDINGS_FROM_KEY)?;
    let changed = if cur.len() == 1 && cur[0].trim() == want {
        false
    } else {
        Runner::new(&git.common_dir).git_ok(&[
            "config",
            "--local",
            "--replace-all",
            LANDINGS_FROM_KEY,
            want,
        ])?;
        true
    };
    let eff = git.config(LANDINGS_FROM_KEY)?;
    if eff.as_deref().map(str::trim) != Some(want) {
        return crate::err(
            "config",
            format!(
                "已写入本地 {LANDINGS_FROM_KEY} = {want}，但当前生效值被更高优先级配置覆盖；\
                 请检查 git config --show-origin --get-all {LANDINGS_FROM_KEY}"
            ),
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

/// 本机中心当前是否已关掉自己推进主干（走 `kit::Git::config_bool`，照 git 的布尔规则）。
pub fn lands_here_disabled(git: &Git) -> Result<bool> {
    Ok(!git.config_bool(LAND_HERE_KEY, true)?)
}

/// 没配 `aigit-upstream.remote` 时照 git 选远端：有 `origin` 用 `origin`，无 `origin` 且唯一远端用它，
/// 否则停下列出现有远端并说明怎么配。返回 `(远端名, 是否由 install 自动选用)`。
fn resolve_client_remote(git: &Git, cfg: &Config) -> Result<(String, bool)> {
    if let Some(name) = cfg.remote.as_deref() {
        return Ok((name.to_string(), cfg.remote_is_auto()));
    }
    let is_bare = Runner::new(&git.common_dir)
        .git(&["rev-parse", "--is-bare-repository"])
        .ok()
        .is_some_and(|o| o.code == 0 && o.text() == "true");
    if is_bare {
        return crate::err(
            "no_remote",
            "裸仓库未配置 aigit-upstream.remote，不会自动选用 git 远端；\
             若要作为服务器安装请运行 aigit upstream install --server，\
             客户端请先显式运行 git config aigit-upstream.remote <远端名>",
        );
    }
    if cfg.remotes.contains_key("origin") {
        return Ok(("origin".to_string(), true));
    }
    if cfg.remotes.len() == 1
        && let Some((only, _)) = cfg.remotes.iter().next()
    {
        return Ok((only.clone(), true));
    }
    if cfg.remotes.is_empty() {
        let hint = if cfg.role.has_server_dbs {
            "当前仓库没有任何 git 远端且存在服务器库；若要作为服务器安装请运行 aigit upstream install --server，客户端请先 git remote add origin <服务器地址>（或配置 aigit-upstream.remote）"
        } else {
            "当前仓库没有任何 git 远端，也未配置 aigit-upstream.remote，不能作为客户端安装；请先运行 git remote add origin <服务器地址>（或 git config aigit-upstream.remote <远端名>），或在服务器上运行 aigit upstream install --server"
        };
        return crate::err("no_remote", hint);
    }
    let names = cfg.remotes.keys().cloned().collect::<Vec<_>>().join("、");
    crate::err(
        "no_remote",
        format!(
            "当前仓库有多个 git 远端（{names}）但没有 origin，无法自动选择；\
             请先运行 git config aigit-upstream.remote <远端名> 指定上游远端，再重跑 aigit upstream install"
        ),
    )
}

/// 写客户端配置之前，先查 `remote.<名>.url` 在不在，再做一次只读 `info` 往返确认连得上且不自指
/// （旧服务器不认识 `info` 时经 `compat` 退回空机器 `hello`）。
fn probe_server_info(
    git: &Git,
    probe_cfg: &Config,
    remote_name: &str,
) -> Result<(Value, Option<Value>)> {
    let Some(url) = probe_cfg.remote_url() else {
        return crate::err(
            "no_remote",
            format!(
                "aigit-upstream.remote 指着远端 {remote_name}，但 git 里缺少 remote.{remote_name}.url；\
                 请先运行 git remote add {remote_name} <服务器地址>"
            ),
        );
    };
    let _ = probe_cfg.remote_where(git)?;
    let mut link = PipeLink::connect_with_timeout(git, probe_cfg, INSTALL_PROBE_TIMEOUT)?;
    let map_link_err = |e: crate::link::LinkError| {
        let err: crate::Error = e.into();
        crate::Error::new(
            err.code,
            format!("无法连上远端 {remote_name}（{url}）：{}", err.message),
        )
    };
    let mut reply = link.call(json!({"op": "info"})).map_err(map_link_err)?;
    if reply["ok"] != true && reply["error"] == "usage" {
        reply = crate::compat::probe_server_legacy_hello(&mut link).map_err(map_link_err)?;
    }
    let info = crate::machine::checked(reply)?;
    if info["protocol"].as_i64() != Some(PROTOCOL) {
        return crate::err(
            "protocol",
            format!(
                "远端 {remote_name} 的协议版本是 {}，这里是 {PROTOCOL}",
                info["protocol"]
            ),
        );
    }
    let local_info = read_local_main_if_initialized(git);
    if let Some(local) = local_info.as_ref()
        && let (Some(local_m), Some(srv_m)) = (
            local["machine"].as_str().filter(|s| !s.is_empty()),
            info["server_machine"].as_str().filter(|s| !s.is_empty()),
        )
        && local_m == srv_m
    {
        return crate::err(
            "duplicate_machine",
            format!(
                "远端 {remote_name} 的服务器机器号与本机相同（{}），不能把自己当成上游服务器或共用拷贝的 .git/aigit/",
                aigit_plugin_kit::short_id(local_m)
            ),
        );
    }
    Ok((info, local_info))
}

fn read_local_main_if_initialized(git: &Git) -> Option<Value> {
    if !git.data_dir.is_dir() {
        return None;
    }
    let mut run = Runner::new(&git.common_dir);
    run.envs.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    let info = run.request(&json!({"op": "main"}));
    (info["ok"] == true).then_some(info)
}

const LANDING_TRAILER_KEYS: [&str; 5] = [
    "Aigit-Change",
    "Aigit-Version",
    "Aigit-Revert",
    "Aigit-Rollback",
    "Aigit-Rollback-Upto",
];

/// 检查 `base..tip` 之间是否有任何提交在末段带着内核认的落地说明行（与内核 `advance::outside_only` 一致）。
/// `git log` 失败直接向上报错，不再悄悄当成“没有”。
pub fn has_landing_trailers(run: &Runner, base: &str, tip: &str) -> Result<bool> {
    let range = format!("{base}..{tip}");
    let out = run
        .git(&["log", "-z", "--format=%B", &range])?
        .checked(|| format!("git log -z --format=%B {range}"))?;
    Ok(out.stdout.split(|&b| b == 0).any(|rec| {
        let msg = String::from_utf8_lossy(rec);
        LANDING_TRAILER_KEYS
            .iter()
            .any(|key| !aigit_plugin_kit::git::trailers(&msg, key).is_empty())
    }))
}

/// 接上时检查本机主干是否已经和服务器分叉（或在本机单机落过地）：
/// 若分叉，拉回 `refs/aigit/upstream/main`、记 `main_conflict` 警报并返回给用户看的提示。
fn check_initial_divergence(
    git: &Git,
    probe_cfg: &Config,
    remote_name: &str,
    hello: &Value,
    local_info: Option<&Value>,
) -> Result<(bool, Vec<String>)> {
    let Some(info) = local_info else {
        return Ok((false, vec![]));
    };
    let Some(local_main) = info["main"].as_str().filter(|s| !s.is_empty()) else {
        return Ok((false, vec![]));
    };
    let Some(server_main) = hello["main"].as_str().filter(|s| !s.is_empty()) else {
        return Ok((false, vec![]));
    };
    if local_main == server_main {
        return Ok((false, vec![]));
    }
    let mut run = Runner::new(&git.common_dir);
    if matches!(probe_cfg.remote_where(git)?, Where::Ssh { .. }) {
        run.envs
            .push(("GIT_SSH_COMMAND".into(), probe_cfg.ssh_command()));
    }
    let spec = format!(
        "+{}:{}",
        aigit_plugin_kit::git::MAIN_REF,
        crate::up::UPSTREAM_MAIN
    );
    let fetched = run.git(&["fetch", "-q", "--no-tags", remote_name, &spec])?;
    if fetched.code != 0 {
        return Ok((false, vec![]));
    }
    if run.is_ancestor(local_main, server_main)? {
        return Ok((false, vec![]));
    }
    let is_ahead = run.is_ancestor(server_main, local_main)?;
    let diverged = !is_ahead || has_landing_trailers(&run, server_main, local_main)?;
    if !diverged {
        return Ok((false, vec![]));
    }
    let short = aigit_plugin_kit::short_id;
    let kind = DivergenceKind::MainConflict;
    let msg = format!(
        "本机主干 {} 已与服务器主干 {} 分叉（可能曾在本机单机落地或双方各自前进）；\
         已记入 {} 警报并拉回 {}。如需放弃本机分叉直接跟上服务器，请{}",
        short(local_main),
        short(server_main),
        kind.as_str(),
        crate::up::UPSTREAM_MAIN,
        crate::mainline::reset_hint(),
    );
    let st = State::open(&git.data_dir)?;
    st.set_divergence(kind, &msg, aigit_plugin_kit::now())?;
    Ok((true, vec![msg]))
}

fn register_points(git: &Git, points: &[HookPoint], with_events: bool, add: bool) -> Result<Value> {
    let mut flags: Vec<&str> = points.iter().map(|p| p.flag).collect();
    if add && with_events {
        crate::events::push_subscribe_args(&mut flags, crate::events::LOCAL_WATCH_KINDS);
    }
    aigit_plugin_kit::aigit::set_points(&git.common_dir, NAME, &flags, add)
}

/// 客户端登记：先选远端并做连通性 `info` 预检，再按统一清单写配置与登记 hook（支持从 server 直接切回）。
pub fn install(git: &Git) -> Result<Value> {
    let cfg = Config::load(git)?;
    let (remote_name, is_auto) = resolve_client_remote(git, &cfg)?;
    let probe_cfg = cfg.with_remote(&remote_name);
    let (server_info, local_info) = probe_server_info(git, &probe_cfg, &remote_name)?;

    let mut changed = false;
    if is_auto {
        changed |= set_local_single(git, REMOTE_KEY, &remote_name)?;
        changed |= set_local_single(git, REMOTE_AUTO_KEY, &remote_name)?;
    } else if cfg.remote_auto.is_some() {
        changed |= unset_local_all(git, REMOTE_AUTO_KEY)?;
    }
    changed |= set_land_here_false(git)?;
    changed |= set_role(git, "client")?;
    let v = register_points(git, CLIENT_POINTS, true, true)?;
    changed |= v["changed"] == true;
    let (diverged, warnings) = check_initial_divergence(
        git,
        &probe_cfg,
        &remote_name,
        &server_info,
        local_info.as_ref(),
    )?;
    Ok(json!({
        "ok": true,
        "installed": true,
        "changed": changed,
        "role": "client",
        "remote": remote_name,
        "remote_auto": is_auto,
        "diverged": diverged,
        "warnings": warnings,
    }))
}

/// 服务器登记：支持在客户端上直接切成服务器（先按清单撤掉旧客户端配置与钩子，再装服务器），
/// 中途断了再跑一次能补齐；手工配置的 `aigit-upstream.remote` 仍拒绝以防误切。
pub fn install_server(git: &Git) -> Result<Value> {
    let cfg = Config::load(git)?;
    if let Some(remote) = cfg.remote.as_deref()
        && !cfg.remote_is_auto()
    {
        return crate::err(
            "role_conflict",
            format!(
                "已手动配置上游（aigit-upstream.remote = {remote}），服务器仓库不能再接上游；\
                 请去掉 --server 运行 aigit upstream install，或先运行 git config --unset aigit-upstream.remote"
            ),
        );
    }
    let was_client = cfg
        .role
        .configured
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("client"))
        || cfg.has_pre_land
        || cfg.has_on_event
        || cfg.remote_is_auto();

    let mut changed = false;
    if was_client {
        if crate::daemon::stop(git)? {
            changed = true;
        }
        let rm = register_points(git, CLIENT_ONLY_POINTS, false, false)?;
        changed |= rm["changed"] == true;
        changed |= unset_local_all(git, LAND_HERE_KEY)?;
        changed |= unset_local_all(git, LANDINGS_FROM_KEY)?;
        if cfg.remote_is_auto() {
            changed |= unset_local_all(git, REMOTE_KEY)?;
        }
        changed |= unset_local_all(git, REMOTE_AUTO_KEY)?;
    }
    if lands_here_disabled(git)? {
        return crate::err(
            "config",
            "服务器仓库设置了 aigit.landHere false，会锁死服务器主干落地；\
             请清除 aigit.landHere（检查 git config --show-origin --get-all aigit.landHere）再运行 install --server",
        );
    }
    if git
        .config(REMOTE_KEY)?
        .is_some_and(|v| !v.trim().is_empty())
    {
        return crate::err(
            "role_conflict",
            "服务器仓库在更高层配置中仍设置了 aigit-upstream.remote，请清除后再运行 install --server",
        );
    }
    changed |= set_role(git, "server")?;
    let v = register_points(git, SERVER_POINTS, false, true)?;
    changed |= v["changed"] == true;
    Ok(json!({
        "ok": true,
        "installed": true,
        "changed": changed,
        "role": "server",
    }))
}

/// 当前仓库是否已按对应角色完整安装好插件（统一委派给单次 `Config::load`）。
pub fn is_installed(git: &Git) -> Result<bool> {
    Ok(Config::load(git)?.role.installed)
}

/// 撤掉登记：按统一清单先撤全部 hook、停本机服务，再清除本地配置及自动写入的 `aigit-upstream.remote`。
pub fn uninstall(git: &Git) -> Result<Value> {
    let cfg = Config::load(git)?;
    let v = register_points(git, ALL_POINTS, false, false)?;
    let mut changed = v["changed"] == true;
    if crate::daemon::stop(git)? {
        changed = true;
    }
    for key in UNINSTALL_ALWAYS_KEYS {
        changed |= unset_local_all(git, key)?;
    }
    if cfg.remote_is_auto() {
        changed |= unset_local_all(git, REMOTE_KEY)?;
    }
    changed |= unset_local_all(git, REMOTE_AUTO_KEY)?;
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

/// 给终端人看的 `install` 输出（包含自动选中的远端名与分叉警告）。
pub fn render_install(v: &Value) -> String {
    let mut lines = vec![];
    if v["role"] == "server" {
        lines.push(format!(
            "aigit-upstream：已登记为服务器状态插件（{}）",
            join_point_keys(SERVER_POINTS)
        ));
    } else {
        if v["remote_auto"] == true
            && let Some(r) = v["remote"].as_str()
        {
            lines.push(format!(
                "aigit-upstream：已自动选用远端 {r} 并写入 {REMOTE_KEY}"
            ));
        }
        lines.push(format!(
            "aigit-upstream：已设 {LAND_HERE_KEY} false 并登记（{}）",
            join_point_keys(CLIENT_POINTS)
        ));
    }
    for w in v["warnings"].as_array().into_iter().flatten() {
        if let Some(text) = w.as_str() {
            lines.push(format!("警告：{text}"));
        }
    }
    lines.join("\n")
}

/// 给终端人看的 `uninstall` 输出。
pub fn render_uninstall(_v: &Value) -> String {
    format!(
        "aigit-upstream：已撤掉登记（{}）",
        join_point_keys(ALL_POINTS)
    )
}
