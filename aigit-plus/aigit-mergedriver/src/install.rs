//! 装上、拿掉：只写仓库的 git 配置，不往主干提交任何东西。
//!
//! - `merge.aigit-mergedriver.driver`：git 怎么叫驱动。
//! - `merge.default = aigit-mergedriver`：属性里没写 `merge` 的文件都用它。写了的（`merge=union`、
//!   `-merge`、`binary`、`merge=text` 这类）照属性办，驱动碰不到。
//!
//! 配置在 git 的公共目录里，各个工作目录共用：内核的合并、`aigit sync`、agent 自己
//! 跑的 `git merge` 用的都是它。

use crate::git::{self, Repo};
use crate::{NAME, PLUGIN_NAME, REGISTER_POINTS, Result, err};

/// 默认合并驱动的那一项配置。
pub const DEFAULT_KEY: &str = "merge.default";

/// 驱动名字的那一项配置。
pub const NAME_KEY: &str = "merge.aigit-mergedriver.name";

/// 驱动命令的那一项配置。
pub const DRIVER_KEY: &str = "merge.aigit-mergedriver.driver";

/// `install` 写入、`uninstall` 撤掉的全部 git 配置键（安装、卸载与 `--help` 共用）。
pub const REGISTER_KEYS: &[&str] = &[NAME_KEY, DRIVER_KEY, DEFAULT_KEY];

/// 驱动名字的那一项配置。
pub fn name_key() -> String {
    NAME_KEY.to_string()
}

/// 驱动的那一项配置。
pub fn driver_key() -> String {
    DRIVER_KEY.to_string()
}

/// git 叫驱动的命令。`%S %X %Y`（三边的名字）git 2.44 起才有，旧的 git 会原样传过来。
pub fn driver_command(version: (u32, u32)) -> String {
    let mut c = format!("{NAME} driver %O %A %B %L %P");
    if version >= (2, 44) {
        c.push_str(" %S %X %Y");
    }
    c
}

/// 当前仓库里驱动的生效状态（综合全局与本仓库配置）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// 驱动命令已配置（`merge.aigit-mergedriver.driver` 非空），含仅在 `.gitattributes` 按文件启用的模式。
    pub installed: bool,
    /// `merge.default` 指着这个驱动，且驱动命令已配置。
    pub as_default: bool,
    pub default: Option<String>,
    pub driver: Option<String>,
}

/// 读取当前生效的安装状态。
pub fn state(repo: &Repo) -> Result<State> {
    let default = repo.config("merge.default")?;
    let driver = repo.config(&driver_key())?.filter(|s| !s.trim().is_empty());
    let installed = driver.is_some();
    let as_default = installed && default.as_deref() == Some(NAME);
    Ok(State {
        installed,
        as_default,
        default,
        driver,
    })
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
    let driver_cmd = driver_command(git::version(repo)?);
    for &key in REGISTER_KEYS {
        match key {
            NAME_KEY => {
                let value = "aigit-mergedriver：两边在同一处各插了几行时两边都留";
                if repo.config(key)?.as_deref() != Some(value) {
                    repo.ok(&["config", "--local", "--replace-all", key, value])?;
                    changed = true;
                }
            }
            DRIVER_KEY => {
                if repo.config(key)?.as_deref() != Some(driver_cmd.as_str()) {
                    repo.ok(&["config", "--local", "--replace-all", key, &driver_cmd])?;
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
                    repo.ok(&["config", "--local", "--unset-all", key])?;
                    changed = true;
                }
            }
            NAME_KEY | DRIVER_KEY => {
                if repo.config_local(key)?.is_some() {
                    repo.ok(&["config", "--local", "--unset-all", key])?;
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
