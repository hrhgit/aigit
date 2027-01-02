//! 角色、插件集合与 `aigit-setup.*` git 配置的读写和解析。

use crate::repo::RepoContext;
use crate::settings::plugins::{self, RepoPlugins};
use crate::{Result, err};
use aigit_plugin_kit::git::Git;
use clap::ValueEnum;
use serde::{Serialize, Serializer};
use std::path::Path;

use crate::installed::installed_plugins_at;

pub const KEY_ROLE: &str = "aigit-setup.role";
pub const KEY_ONLY: &str = "aigit-setup.only";
pub const KEY_SKIP: &str = "aigit-setup.skip";
pub const KEY_PLUGINS: &str = "aigit-setup.plugins";

pub const LEGACY_MULTI_DISABLED_MSG: &str =
    "旧的 --role client/server 与 upstream 插件已停用；多机同步请用 aigit setup --remote <远端>";

/// 仓库在协作拓扑里的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// 单机多工作目录（默认）
    Local,
    /// 旧版客户端角色（已停用，改用 --remote）
    #[value(hide = true)]
    Client,
    /// 旧版服务器角色（已停用，改用 --remote）
    #[value(hide = true)]
    Server,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Client => "client",
            Self::Server => "server",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Ok(Self::Local),
            "client" => Ok(Self::Client),
            "server" => Ok(Self::Server),
            other => err(
                "config",
                format!("不认识的角色 {other:?}（只支持 local；多机同步请用 --remote <远端>）"),
            ),
        }
    }

    /// 该角色默认要装的插件。
    pub fn default_plugins(self) -> Vec<Plugin> {
        match self {
            Self::Local => Plugin::ALL.to_vec(),
            Self::Client | Self::Server => Vec::new(),
        }
    }
}

/// `aigit-setup` 管理的内置插件，默认全装。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Plugin {
    Agent,
    Run,
    Autoland,
    Notice,
    Delivery,
    Who,
    Crosscheck,
    Bigfile,
    Card,
    Mergedriver,
    Test,
    Issue,
    Sample,
    Dispatch,
    Fix,
    Line,
    Files,
    Keep,
    Disk,
    Web,
    Daemon,
    Park,
    /// 从用户本地独立包发现的插件。
    ///
    /// 每次发现只为字符串保留一份静态存储，让 setup 现有的数据结构继续保持 `Copy`。
    /// 发现范围受已安装插件数量限制，setup 进程也会很快退出。
    Dynamic {
        id: &'static str,
        program: &'static str,
        command_only: bool,
    },
}

impl Plugin {
    /// 按安装先后排：派工和网页要用任务卡，停放要用测试和底座，各排在后面。
    pub const ALL: [Self; 22] = [
        Self::Agent,
        Self::Run,
        Self::Autoland,
        Self::Notice,
        Self::Delivery,
        Self::Who,
        Self::Crosscheck,
        Self::Bigfile,
        Self::Card,
        Self::Mergedriver,
        Self::Test,
        Self::Issue,
        Self::Sample,
        Self::Dispatch,
        Self::Fix,
        Self::Line,
        Self::Files,
        Self::Keep,
        Self::Disk,
        Self::Web,
        Self::Daemon,
        Self::Park,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Run => "run",
            Self::Autoland => "autoland",
            Self::Notice => "notice",
            Self::Delivery => "delivery",
            Self::Who => "who",
            Self::Crosscheck => "crosscheck",
            Self::Bigfile => "bigfile",
            Self::Card => "card",
            Self::Mergedriver => "mergedriver",
            Self::Test => "test",
            Self::Issue => "issue",
            Self::Sample => "sample",
            Self::Dispatch => "dispatch",
            Self::Fix => "fix",
            Self::Line => "line",
            Self::Files => "files",
            Self::Keep => "keep",
            Self::Disk => "disk",
            Self::Web => "web",
            Self::Daemon => "daemon",
            Self::Park => "park",
            Self::Dynamic { id, .. } => id,
        }
    }

    pub fn program_name(self) -> &'static str {
        match self {
            Self::Agent => "aigit-agent",
            Self::Run => "aigit-run",
            Self::Autoland => "aigit-autoland",
            Self::Notice => "aigit-notice",
            Self::Delivery => "aigit-delivery",
            Self::Who => "aigit-who",
            Self::Crosscheck => "aigit-crosscheck",
            Self::Bigfile => "aigit-bigfile",
            Self::Card => "aigit-card",
            Self::Mergedriver => "aigit-mergedriver",
            Self::Test => "aigit-test",
            Self::Issue => "aigit-issue",
            Self::Sample => "aigit-sample",
            Self::Dispatch => "aigit-dispatch",
            Self::Fix => "aigit-fix",
            Self::Line => "aigit-line",
            Self::Files => "aigit-files",
            Self::Keep => "aigit-keep",
            Self::Disk => "aigit-disk",
            Self::Web => "aigit-web",
            Self::Daemon => "aigit-daemon",
            Self::Park => "aigit-park",
            Self::Dynamic { program, .. } => program,
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "upstream" => err(
                "disabled",
                format!("upstream 插件不可用：{LEGACY_MULTI_DISABLED_MSG}"),
            ),
            "multi" => err(
                "usage",
                "multi 是多机同步插件，不通过 --only/--skip 管理；要接上多机同步请用 aigit setup --remote <远端>",
            ),
            name => match Self::ALL.into_iter().find(|p| p.as_str() == name) {
                Some(plugin) => Ok(plugin),
                None => {
                    let valid = Self::ALL.map(Self::as_str).join("、");
                    err("usage", format!("不认识的插件名：{name}（可选：{valid}）"))
                }
            },
        }
    }

    pub fn command_only(self) -> bool {
        matches!(
            self,
            Self::Dynamic {
                command_only: true,
                ..
            }
        )
    }

    fn dynamic(id: &str, command_only: bool) -> Self {
        let id: &'static str = Box::leak(id.to_owned().into_boxed_str());
        let program: &'static str = Box::leak(format!("aigit-{id}").into_boxed_str());
        Self::Dynamic {
            id,
            program,
            command_only,
        }
    }
}

impl Serialize for Plugin {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

fn parse_available_plugin(raw: &str, available: &[Plugin]) -> Result<Plugin> {
    match Plugin::parse(raw) {
        Ok(plugin) => Ok(plugin),
        Err(error) if error.code == "usage" => {
            let normalized = raw.trim().to_ascii_lowercase();
            available
                .iter()
                .copied()
                .find(|plugin| plugin.as_str() == normalized)
                .ok_or(error)
        }
        Err(error) => Err(error),
    }
}

/// 仓库 git 配置里已经记下的 `aigit-setup.*` 值。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedConfig {
    pub role: Option<Role>,
    pub only: Option<Vec<Plugin>>,
    pub skip: Option<Vec<Plugin>>,
    pub managed: Vec<Plugin>,
    /// 主干上有仓库设置时，装哪些插件听它的。
    pub repo: Option<RepoPlugins>,
}

impl SavedConfig {
    /// 同 [`Self::load_at`]，再读主干上的插件清单。中心还没建时按将要用的分支看。
    pub fn load_repo(ctx: &RepoContext, main_branch: Option<&str>) -> Result<Self> {
        let mut saved = Self::load_at(ctx.git.as_ref(), Some(&ctx.start))?;
        if let Some(git) = &ctx.git
            && let Some(revision) = crate::repo::settings_revision(ctx, main_branch)?
        {
            saved.repo = plugins::read(git, &ctx.start, &revision)?;
        }
        Ok(saved)
    }

    /// 只读加载 `aigit-setup.*`；如果不在仓库里则返空默认值。
    pub fn load(git: Option<&Git>) -> Result<Self> {
        Self::load_at(git, None)
    }

    /// 同 [`Self::load`]，并以 `start` 解析相对的 `AIGIT_INSTALL_ROOT`。
    pub fn load_at(git: Option<&Git>, start: Option<&Path>) -> Result<Self> {
        let Some(git) = git else {
            return Ok(Self::default());
        };
        let available = available_plugins_at(start)?;
        let role = match git.config(KEY_ROLE)? {
            Some(v) if !v.trim().is_empty() => Some(Role::parse(&v)?),
            _ => None,
        };
        let only = parse_saved_plugins(git.config(KEY_ONLY)?, KEY_ONLY, &available)?;
        let skip = parse_saved_plugins(git.config(KEY_SKIP)?, KEY_SKIP, &available)?;
        let mut managed = Vec::new();
        // 装过的记录：程序后来拿掉了也留着，好撤它的登记。
        for name in git.config(KEY_PLUGINS)?.iter().flat_map(|v| v.split(',')) {
            let name = name.trim();
            if !name.is_empty() {
                managed.push(plugin_named(name, &available));
            }
        }
        Ok(Self {
            role,
            only,
            skip,
            managed,
            repo: None,
        })
    }
}

/// 按名字取插件，这台机器上没有的也认。
pub(crate) fn known_plugin(name: &str, start: Option<&Path>) -> Result<Plugin> {
    Ok(plugin_named(name, &available_plugins_at(start)?))
}

fn plugin_named(name: &str, available: &[Plugin]) -> Plugin {
    let found = available.iter().find(|p| p.as_str() == name);
    found
        .copied()
        .unwrap_or_else(|| Plugin::dynamic(name, false))
}

pub(crate) fn available_plugins_at(start: Option<&Path>) -> Result<Vec<Plugin>> {
    let mut plugins = Plugin::ALL.to_vec();
    for installed in installed_plugins_at(start)? {
        if !matches!(
            installed.id.as_str(),
            crate::NAME | crate::multi::MULTI_NAME
        ) && plugins.iter().all(|plugin| plugin.as_str() != installed.id)
        {
            plugins.push(Plugin::dynamic(&installed.id, installed.command_only));
        }
    }
    Ok(plugins)
}

fn parse_saved_plugins(
    raw: Option<String>,
    key: &str,
    available: &[Plugin],
) -> Result<Option<Vec<Plugin>>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let items: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if items.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::new();
    for item in items {
        let p = parse_available_plugin(item, available).map_err(|e| {
            if e.code == "disabled" {
                return e;
            }
            let valid = available
                .iter()
                .map(|plugin| plugin.as_str())
                .collect::<Vec<_>>()
                .join("、");
            crate::Error::new(
                "config",
                format!("配置 {key} 里包含不认识的插件名：{item}（可选：{valid}）"),
            )
        })?;
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(Some(out))
}

/// 合并命令行参数和已有配置后得到的生效配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    pub role: Role,
    pub only: Option<Vec<Plugin>>,
    pub skip: Option<Vec<Plugin>>,
    pub plugins: Vec<Plugin>,
    /// 之前由 `aigit-setup` 管着、这次不再装的插件（重跑改配置时要卸掉）。
    pub stale_plugins: Vec<Plugin>,
    /// 仓库要装、这台机器上没有程序的。
    pub missing: Vec<String>,
    /// 本仓库的 `aigit-setup.*` 是否需要写入或更新。
    pub config_changed: bool,
}

/// 命令行传入的 `--only` / `--skip` / `--no-only` / `--no-skip` 筛选参数。
#[derive(Debug, Default, Clone, Copy)]
pub struct FilterArgs<'a> {
    pub only: Option<&'a [String]>,
    pub skip: Option<&'a [String]>,
    pub no_only: bool,
    pub no_skip: bool,
}

/// 解析本次生效的角色和插件清单；规则覆盖不到的组合显式报错拒绝。
pub fn resolve(
    saved: &SavedConfig,
    cli_role: Option<Role>,
    filters: FilterArgs<'_>,
) -> Result<ResolvedConfig> {
    resolve_at(saved, cli_role, filters, None)
}

pub fn resolve_at(
    saved: &SavedConfig,
    cli_role: Option<Role>,
    filters: FilterArgs<'_>,
    start: Option<&Path>,
) -> Result<ResolvedConfig> {
    resolve_available(saved, cli_role, filters, &available_plugins_at(start)?)
}

fn resolve_available(
    saved: &SavedConfig,
    cli_role: Option<Role>,
    filters: FilterArgs<'_>,
    available: &[Plugin],
) -> Result<ResolvedConfig> {
    if filters.only.is_some() && filters.skip.is_some() {
        return err("usage", "--only 和 --skip 不能同时使用");
    }
    if filters.only.is_some() && filters.no_only {
        return err("usage", "--only 和 --no-only 不能同时使用");
    }
    if filters.skip.is_some() && filters.no_skip {
        return err("usage", "--skip 和 --no-skip 不能同时使用");
    }
    let role = cli_role.or(saved.role).unwrap_or(Role::Local);
    if matches!(role, Role::Client | Role::Server) {
        return err(
            "disabled",
            format!("--role {}：{LEGACY_MULTI_DISABLED_MSG}", role.as_str()),
        );
    }
    if let Some(repo) = &saved.repo {
        if filters.only.is_some() || filters.skip.is_some() {
            return err(
                "managed",
                "装哪些插件归整个仓库定。开关一个插件：aigit settings on|off <插件>，对所有机器生效",
            );
        }
        return Ok(follow_repo(saved, role, repo));
    }
    let role_switched = cli_role.is_some() && saved.role.is_some_and(|prev| prev != role);

    let (only, skip) = if let Some(raw) = filters.only {
        (parse_cli_plugins(raw, available)?, None)
    } else if let Some(raw) = filters.skip {
        (None, parse_cli_plugins(raw, available)?)
    } else if role_switched {
        // 显式切换角色且未重申 --only/--skip 时，清掉旧角色的筛选，按新角色默认走。
        (None, None)
    } else {
        let eff_only = if filters.no_only {
            None
        } else {
            saved.only.clone()
        };
        let eff_skip = if filters.no_skip {
            None
        } else {
            saved.skip.clone()
        };
        if eff_only.is_some() && eff_skip.is_some() {
            return err(
                "config",
                "git 配置里同时设置了 aigit-setup.only 和 aigit-setup.skip，请只留其中一个（可用 --no-only 或 --no-skip 清除）",
            );
        }
        (eff_only, eff_skip)
    };

    let plugins = compute_plugins(role, only.as_deref(), skip.as_deref(), available);
    let stale_plugins: Vec<Plugin> = saved
        .managed
        .iter()
        .copied()
        .filter(|p| !plugins.contains(p))
        .collect();
    let config_changed = saved.role != Some(role)
        || saved.only != only
        || saved.skip != skip
        || saved.managed != plugins;

    Ok(ResolvedConfig {
        role,
        only,
        skip,
        plugins,
        stale_plugins,
        missing: Vec::new(),
        config_changed,
    })
}

/// 仓库定的照仓库，只影响本机的插件保持原样。
fn follow_repo(saved: &SavedConfig, role: Role, repo: &RepoPlugins) -> ResolvedConfig {
    let governed = |p: &Plugin| repo.governed.iter().any(|name| name == p.as_str());
    let mut plugins = repo.wanted.clone();
    plugins.extend(saved.managed.iter().filter(|p| !governed(p)));
    let mut stale = repo.extra.clone();
    for plugin in &saved.managed {
        // 程序没了的不算关掉，装回来还要用。
        let missing = repo.missing.iter().any(|name| name == plugin.as_str());
        if !plugins.contains(plugin) && !stale.contains(plugin) && !missing {
            stale.push(*plugin);
        }
    }
    let config_changed = saved.role != Some(role)
        || saved.only.is_some()
        || saved.skip.is_some()
        || saved.managed != plugins;
    ResolvedConfig {
        role,
        only: None,
        skip: None,
        plugins,
        stale_plugins: stale,
        missing: repo.missing.clone(),
        config_changed,
    }
}

fn parse_cli_plugins(raw: &[String], available: &[Plugin]) -> Result<Option<Vec<Plugin>>> {
    let mut out = Vec::new();
    for item in raw.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let p = parse_available_plugin(item, available)?;
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok((!out.is_empty()).then_some(out))
}

fn compute_plugins(
    role: Role,
    only: Option<&[Plugin]>,
    skip: Option<&[Plugin]>,
    available: &[Plugin],
) -> Vec<Plugin> {
    match (only, skip) {
        (Some(only), _) => available
            .iter()
            .copied()
            .filter(|p| only.contains(p))
            .collect(),
        (None, Some(skip)) => role
            .default_plugins()
            .into_iter()
            .filter(|p| !skip.contains(p))
            .collect(),
        (None, None) => role.default_plugins(),
    }
}

/// 写入本仓库的 `aigit-setup.*` 本地配置；返回是否改了配置。
pub fn save(git: &Git, cfg: &ResolvedConfig) -> Result<bool> {
    let mut changed = false;
    changed |= set_local(git, KEY_ROLE, cfg.role.as_str())?;
    changed |= set_or_unset_list(git, KEY_ONLY, cfg.only.as_deref())?;
    changed |= set_or_unset_list(git, KEY_SKIP, cfg.skip.as_deref())?;
    changed |= set_or_unset_list(git, KEY_PLUGINS, Some(&cfg.plugins))?;
    Ok(changed)
}

/// 只撤销 setup 自己保存的键。同一节还可能有适配器配置和用户条目。
pub fn clear(git: &Git) -> Result<bool> {
    let mut changed = false;
    for key in [KEY_ROLE, KEY_ONLY, KEY_SKIP, KEY_PLUGINS] {
        changed |= unset_local(git, key)?;
    }
    Ok(changed)
}

fn format_plugins(list: &[Plugin]) -> String {
    list.iter()
        .map(|p| p.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

fn set_or_unset_list(git: &Git, key: &str, list: Option<&[Plugin]>) -> Result<bool> {
    match list {
        Some(items) if !items.is_empty() => set_local(git, key, &format_plugins(items)),
        _ => unset_local(git, key),
    }
}

fn set_local(git: &Git, key: &str, value: &str) -> Result<bool> {
    let cur = git.config_local_all(key)?;
    if cur.len() == 1 && cur[0] == value {
        return Ok(false);
    }
    git.set_local_config(key, value)?;
    Ok(true)
}

fn unset_local(git: &Git, key: &str) -> Result<bool> {
    if git.config_local_all(key)?.is_empty() {
        return Ok(false);
    }
    git.unset_local_config(key)
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
