//! 装上、拿掉：只写仓库的 git 配置，不往主干提交任何东西。
//!
//! - `merge.aigit-mergedriver.driver`：git 怎么叫驱动。
//! - `merge.default = aigit-mergedriver`：属性里没写 `merge` 的文件都用它。写了的（`merge=union`、
//!   `-merge`、`binary`、`merge=text` 这类）照属性办，驱动碰不到。
//!
//! 配置在 git 的公共目录里，各个工作目录共用：内核的合并、`aigit sync`、agent 自己
//! 跑的 `git merge` 用的都是它。

use crate::git::{self, Repo};
use crate::{NAME, Result, err};

/// 驱动名字的那一项配置。
pub fn name_key() -> String {
    format!("merge.{NAME}.name")
}

/// 驱动的那一项配置。
pub fn driver_key() -> String {
    format!("merge.{NAME}.driver")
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
    let default = git::config(repo, "merge.default")?;
    let driver = git::config(repo, &driver_key())?.filter(|s| !s.trim().is_empty());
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
        let cur = git::config(repo, "merge.default")?;
        if let Some(other) = cur.as_deref().filter(|d| *d != NAME) {
            let is_local = git::local_config(repo, "merge.default")?.is_some();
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
    let want = [
        (
            name_key(),
            "aigit-mergedriver：两边在同一处各插了几行时两边都留".to_string(),
        ),
        (driver_key(), driver_command(git::version(repo)?)),
    ];
    for (key, value) in want {
        if git::config(repo, &key)?.as_deref() != Some(value.as_str()) {
            repo.ok(&["config", "--local", "--replace-all", &key, &value])?;
            changed = true;
        }
    }
    if !no_default && default.is_none() {
        repo.ok(&["config", "--local", "merge.default", NAME])?;
        changed = true;
    }
    Ok(changed)
}

/// 拿掉：只撤掉本仓库（`--local`）里的 `merge.default`（只在它指着这个驱动时）
/// 和驱动的 `name`/`driver`（节里没有别的键如 `tool` 时再删空节），不因全局配置而失败。记下的不删。
pub fn uninstall(repo: &Repo) -> Result<bool> {
    let mut changed = false;
    if git::local_config(repo, "merge.default")?.as_deref() == Some(NAME) {
        repo.ok(&["config", "--local", "--unset-all", "merge.default"])?;
        changed = true;
    }
    let mut section_touched = false;
    for key in [name_key(), driver_key()] {
        if git::local_config(repo, &key)?.is_some() {
            repo.ok(&["config", "--local", "--unset-all", &key])?;
            changed = true;
            section_touched = true;
        }
    }
    if section_touched {
        let section = format!("merge.{NAME}");
        let pattern = format!("^merge\\.{NAME}\\.");
        if !git::has_local_regexp(repo, &pattern)? {
            // 新版 git 在最后一个键 unset 后会自动删掉空节；旧版可能留空节头，这里尽力清掉。
            let _ = repo.run(&["config", "--local", "--remove-section", &section]);
        }
    }
    Ok(changed)
}
