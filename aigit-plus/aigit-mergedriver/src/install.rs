//! 装上、拿掉：只写仓库的 git 配置，不往主干提交任何东西。
//!
//! - `merge.aigit-mergedriver.driver`：git 怎么叫驱动。
//! - `merge.default = aigit-mergedriver`：属性里没写 `merge` 的文件都用它。写了的（`merge=union`、
//!   `-merge`、`binary`、`merge=text` 这类）照属性办，驱动碰不到。
//!
//! 配置在 git 的公共目录里，各个工作目录共用：内核的合并、`aigit sync`、agent 自己
//! 跑的 `git merge` 用的都是它。

use crate::git::Repo;
use crate::tool::{self, ConfiguredTool};
use crate::{NAME, PLUGIN_NAME, REGISTER_POINTS, Result, err};
use aigit_plugin_kit::aigit::{Point, RegistrationItem, RegistrationReport, RegistrationSpec};
use aigit_plugin_kit::registration::check_registration_from_pairs;
use aigit_plugin_kit::settings::{self, Kind, Scope, Setting};

/// 默认合并驱动的那一项配置。
pub const DEFAULT_KEY: &str = "merge.default";

/// 驱动名字的那一项配置。
pub const NAME_KEY: &str = "merge.aigit-mergedriver.name";

/// 驱动命令的那一项配置。
pub const DRIVER_KEY: &str = "merge.aigit-mergedriver.driver";

/// `install` 写入、`uninstall` 撤掉的全部 git 配置键（安装、卸载与 `--help` 共用）。
pub const REGISTER_KEYS: &[&str] = &[NAME_KEY, DRIVER_KEY, DEFAULT_KEY];

/// 归仓库的两项：装不装，和属性里没写 `merge` 的文件用不用它。后一项关着时是 git 平常的合并。
pub fn settings() -> Vec<Setting> {
    let title = "属性里没写 merge 的文件都用它";
    vec![
        Setting::enabled(PLUGIN_NAME, true, "两边在同一处各插几行时两边都留"),
        Setting::new(Scope::Repo, Kind::Switch, DEFAULT_KEY, "合并", title)
            .default("true")
            .written(NAME, "text"),
    ]
}

/// 驱动名字的那一项配置。
pub fn name_key() -> String {
    NAME_KEY.to_string()
}

/// 驱动的那一项配置。
pub fn driver_key() -> String {
    DRIVER_KEY.to_string()
}

/// git 叫驱动的命令：不随 git 版本变化，统一带 `%S %X %Y`（保证不同 git 版本的机器
/// 算出的 `merge_rules` 指纹一致；旧版 git < 2.44 原样传进来的 `%S`/`%X`/`%Y` 由驱动回退为默认标签）。
pub fn driver_command() -> String {
    format!("{NAME} driver %O %A %B %L %P %S %X %Y")
}

/// 当前仓库里驱动的生效状态（综合全局与本仓库配置以及内核插件点登记）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// 全部所需登记（`aigit.status`、驱动命令与 `merge.default`/属性启用）均已到位。
    pub installed: bool,
    /// `merge.default` 指着这个驱动，且驱动命令已配置。
    pub as_default: bool,
    pub default: Option<String>,
    pub driver: Option<String>,
    /// 经 `aigit-plugin-kit` 统一核对的逐项登记结果。
    pub registration: RegistrationReport,
}

const MERGE_TARGET_OPTIONS: &[RegistrationItem<'static>] = &[
    RegistrationItem::ConfigEquals {
        key: DEFAULT_KEY,
        value: NAME,
    },
    RegistrationItem::GitAttr("merge=aigit-mergedriver"),
];

const REGISTRATION_ITEMS: &[RegistrationItem<'static>] = &[
    RegistrationItem::Point(Point::Status),
    RegistrationItem::ConfigNonEmpty(DRIVER_KEY),
    RegistrationItem::AnyOf {
        label: "merge.default 或 .gitattributes / info/attributes 中的 merge=aigit-mergedriver",
        options: MERGE_TARGET_OPTIONS,
    },
];

/// 按统一规则核对 `mergedriver` 的全部登记（插件点、驱动命令、默认驱动或属性文件）。
fn registration_spec(repo: &Repo) -> Result<RegistrationSpec<'static>> {
    // 默认用不用它由仓库定时，关着也算装好了。
    let items = match settings::managed(repo)? {
        true => &REGISTRATION_ITEMS[..2],
        false => REGISTRATION_ITEMS,
    };
    Ok(RegistrationSpec {
        plugin: PLUGIN_NAME,
        items,
        fix: "aigit mergedriver install",
    })
}

pub fn registration(repo: &Repo) -> Result<RegistrationReport> {
    repo.check_registration(&registration_spec(repo)?)
}

/// 读取当前生效的安装状态。
pub fn state(repo: &Repo) -> Result<State> {
    Ok(state_and_tool(repo)?.0)
}

pub(crate) fn state_and_tool(repo: &Repo) -> Result<(State, Option<ConfiguredTool>)> {
    let pairs = repo.config_regexp_opt(
        r"^(aigit\.status|merge\.(default|aigit-mergedriver\.(driver|tool)))$",
    )?;
    let last = |key| {
        pairs
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .and_then(|(_, value)| value.clone())
            .filter(|value| !value.trim_ascii().is_empty())
    };
    let default = last(DEFAULT_KEY);
    let driver = last(DRIVER_KEY).filter(|value| !value.trim().is_empty());
    let key = tool::config_key();
    let tool = last(key.as_str())
        .map(|command| command.trim().to_owned())
        .filter(|command| !command.is_empty())
        .map(|command| ConfiguredTool { command, key });
    let registration = check_registration_from_pairs(repo, &registration_spec(repo)?, &pairs);
    let installed = registration.complete;
    let as_default = driver.is_some() && default.as_deref() == Some(NAME);
    Ok((
        State {
            installed,
            as_default,
            default,
            driver,
            registration,
        },
        tool,
    ))
}

/// 装上了：驱动命令已配置。
pub fn installed(repo: &Repo) -> Result<bool> {
    Ok(state(repo)?.installed)
}

/// 装上：一律写入本仓库（`--local`）配置。
///
/// `no_default == false` 时同时写 `merge.default = aigit-mergedriver`；`merge.default` 已经是别的驱动时
/// 不动它，按来源（本地 / 全局或外部）给出明确提示并报 `taken`。
/// `no_default == true` 时只写驱动定义，不动 `merge.default`（用于 `.gitattributes` 局部启用）。
/// 返回改没改配置。
pub fn install(repo: &Repo, no_default: bool) -> Result<bool> {
    let no_default = no_default || settings::managed(repo)?;
    let default = if no_default {
        None
    } else {
        let cur = repo.config("merge.default")?;
        if let Some(other) = cur.as_deref().filter(|d| *d != NAME) {
            let is_local = repo.config_local("merge.default")?.is_some();
            let hint = if is_local {
                "要换成这个驱动，先 git config --local --unset merge.default（或用 --no-default 只装驱动供 .gitattributes 使用）"
            } else {
                "该项来自全局或外部配置；先用 git config --show-origin merge.default 查来源并移除（如 git config --global --unset merge.default），或用 --no-default 只装驱动供 .gitattributes 使用"
            };
            return err(
                "taken",
                format!("merge.default 已经是 {other}，没有改它。{hint}"),
            );
        }
        cur
    };
    let mut changed = false;
    let driver_cmd = driver_command();
    for &key in REGISTER_KEYS {
        match key {
            NAME_KEY => {
                let value = "aigit-mergedriver：两边在同一处各插了几行时两边都留";
                if repo.config(key)?.as_deref() != Some(value) {
                    repo.set_local_config(key, value)?;
                    changed = true;
                }
            }
            DRIVER_KEY => {
                if repo.config(key)?.as_deref() != Some(driver_cmd.as_str()) {
                    repo.set_local_config(key, &driver_cmd)?;
                    changed = true;
                }
            }
            DEFAULT_KEY => {
                if !no_default && default.is_none() {
                    repo.ok(&["config", "--local", key, NAME])?;
                    changed = true;
                }
            }
            _ => unreachable!("unexpected mergedriver register key: {key}"),
        }
    }
    let reg = repo.set_registered_points(PLUGIN_NAME, REGISTER_POINTS, true)?;
    if reg["changed"] == true {
        changed = true;
    }
    Ok(changed)
}

/// 拿掉：只撤掉本仓库（`--local`）里 `REGISTER_KEYS` 列出的配置（`merge.default` 仅在指着本驱动时撤；
/// 节里没有别的键如 `tool` 时再删空节），不因全局配置而失败。记下的不删。
pub fn uninstall(repo: &Repo) -> Result<bool> {
    let mut changed = false;
    let mut section_touched = false;
    for &key in REGISTER_KEYS {
        match key {
            DEFAULT_KEY => {
                if repo.config_local(key)?.as_deref() == Some(NAME) {
                    repo.unset_local_config(key)?;
                    changed = true;
                }
            }
            NAME_KEY | DRIVER_KEY => {
                if repo.config_local(key)?.is_some() {
                    repo.unset_local_config(key)?;
                    changed = true;
                    section_touched = true;
                }
            }
            _ => unreachable!("unexpected mergedriver register key: {key}"),
        }
    }
    if section_touched {
        let section = format!("merge.{NAME}");
        let pattern = format!("^merge\\.{NAME}\\.");
        if repo.config_local_regexp(&pattern)?.is_empty() {
            // 非过渡代码：不同版本 git 的行为差异（新版在最后一个键 unset 后自动删空节，旧版 git 可能留空节头）。
            let _ = repo.run(&["config", "--local", "--remove-section", &section]);
        }
    }
    let reg = repo.set_registered_points(PLUGIN_NAME, REGISTER_POINTS, false)?;
    if reg["changed"] == true {
        changed = true;
    }
    Ok(changed)
}
