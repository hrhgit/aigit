//! 角色、插件集合与 `aigit-setup.*` git 配置的读写和解析。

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
            Self::Local => vec![
                Plugin::Agent,
                Plugin::Crosscheck,
                Plugin::Bigfile,
                Plugin::Card,
                Plugin::Mergedriver,
                Plugin::Test,
            ],
            Self::Client | Self::Server => Vec::new(),
        }
    }
}

/// `aigit-setup` 管理的内置插件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Plugin {
    Agent,
    Crosscheck,
    Bigfile,
    Card,
    Mergedriver,
    Test,
    Web,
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
    pub const ALL: [Self; 7] = [
        Self::Agent,
        Self::Crosscheck,
        Self::Bigfile,
        Self::Card,
        Self::Mergedriver,
        Self::Test,
        Self::Web,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Crosscheck => "crosscheck",
            Self::Bigfile => "bigfile",
            Self::Card => "card",
            Self::Mergedriver => "mergedriver",
            Self::Test => "test",
            Self::Web => "web",
            Self::Dynamic { id, .. } => id,
        }
    }

    pub fn program_name(self) -> &'static str {
        match self {
            Self::Agent => "aigit-agent",
            Self::Crosscheck => "aigit-crosscheck",
            Self::Bigfile => "aigit-bigfile",
            Self::Card => "aigit-card",
            Self::Mergedriver => "aigit-mergedriver",
            Self::Test => "aigit-test",
            Self::Web => "aigit-web",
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
            "agent" => Ok(Self::Agent),
            "crosscheck" => Ok(Self::Crosscheck),
            "bigfile" => Ok(Self::Bigfile),
            "card" => Ok(Self::Card),
            "mergedriver" => Ok(Self::Mergedriver),
            "test" => Ok(Self::Test),
            "web" => Ok(Self::Web),
            other => {
                let valid = Self::ALL.map(Self::as_str).join("、");
                err("usage", format!("不认识的插件名：{other}（可选：{valid}）"))
            }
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
}

impl SavedConfig {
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
        let managed = parse_saved_plugins(git.config(KEY_PLUGINS)?, KEY_PLUGINS, &available)?
            .unwrap_or_default();
        Ok(Self {
            role,
            only,
            skip,
            managed,
        })
    }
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
    let available = available_plugins_at(start)?;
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
    let role_switched = cli_role.is_some() && saved.role.is_some_and(|prev| prev != role);

    let (only, skip) = if let Some(raw) = filters.only {
        (parse_cli_plugins(raw, &available)?, None)
    } else if let Some(raw) = filters.skip {
        (None, parse_cli_plugins(raw, &available)?)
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

    let plugins = compute_plugins(role, only.as_deref(), skip.as_deref(), &available);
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
        config_changed,
    })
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
mod tests {
    use super::*;

    #[test]
    fn role_defaults_match_design() {
        assert_eq!(
            Role::Local.default_plugins(),
            vec![
                Plugin::Agent,
                Plugin::Crosscheck,
                Plugin::Bigfile,
                Plugin::Card,
                Plugin::Mergedriver,
                Plugin::Test,
            ]
        );
    }

    #[test]
    fn resolve_preserves_saved_and_updates_filters() {
        let saved = SavedConfig {
            role: Some(Role::Local),
            only: None,
            skip: Some(vec![Plugin::Bigfile]),
            managed: vec![
                Plugin::Agent,
                Plugin::Crosscheck,
                Plugin::Card,
                Plugin::Mergedriver,
                Plugin::Test,
            ],
        };
        let rerun = resolve(&saved, None, FilterArgs::default()).unwrap();
        assert_eq!(rerun.role, Role::Local);
        assert_eq!(rerun.skip, Some(vec![Plugin::Bigfile]));
        assert!(!rerun.plugins.contains(&Plugin::Bigfile));
        assert!(!rerun.config_changed);

        let restored = resolve(
            &saved,
            None,
            FilterArgs {
                no_skip: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(restored.skip, None);
        assert!(restored.plugins.contains(&Plugin::Bigfile));
        assert!(restored.config_changed);

        let only_args = ["agent".into(), "web".into()];
        let narrowed = resolve(
            &saved,
            None,
            FilterArgs {
                only: Some(&only_args),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(narrowed.role, Role::Local);
        assert_eq!(narrowed.skip, None);
        assert_eq!(narrowed.plugins, vec![Plugin::Agent, Plugin::Web]);
        assert!(narrowed.stale_plugins.contains(&Plugin::Test));
        assert!(narrowed.config_changed);

        let saved_only = SavedConfig {
            role: Some(Role::Local),
            only: Some(vec![Plugin::Agent]),
            skip: None,
            managed: vec![Plugin::Agent],
        };
        let cleared_only = resolve(
            &saved_only,
            None,
            FilterArgs {
                no_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cleared_only.only, None);
        assert_eq!(cleared_only.plugins, Role::Local.default_plugins());
        assert!(cleared_only.config_changed);
    }

    #[test]
    fn rejects_disabled_roles_upstream_and_unknown_plugin() {
        let saved = SavedConfig::default();
        for role in [Role::Client, Role::Server] {
            let err_role = resolve(&saved, Some(role), FilterArgs::default()).unwrap_err();
            assert_eq!(err_role.code, "disabled");
            assert!(err_role.message.contains("--remote"));

            let saved_role = SavedConfig {
                role: Some(role),
                ..Default::default()
            };
            let err_saved = resolve(&saved_role, None, FilterArgs::default()).unwrap_err();
            assert_eq!(err_saved.code, "disabled");
            assert!(err_saved.message.contains("--remote"));
        }

        let up = ["upstream".into()];
        let err_only = resolve(
            &saved,
            None,
            FilterArgs {
                only: Some(&up),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err_only.code, "disabled");
        assert!(err_only.message.contains("--remote"));

        let err_skip = resolve(
            &saved,
            None,
            FilterArgs {
                skip: Some(&up),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err_skip.code, "disabled");
        assert!(err_skip.message.contains("--remote"));

        let multi = ["multi".into()];
        let err_multi = resolve(
            &saved,
            None,
            FilterArgs {
                only: Some(&multi),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err_multi.code, "usage");
        assert!(err_multi.message.contains("--remote"));

        let bogus = ["bogus".into()];
        let err_unknown = resolve(
            &saved,
            None,
            FilterArgs {
                only: Some(&bogus),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err_unknown.code, "usage");
    }
}
