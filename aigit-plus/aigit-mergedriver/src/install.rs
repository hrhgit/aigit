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

/// 装上了：`merge.default` 指着它，驱动也写好了。
pub fn installed(repo: &Repo) -> Result<bool> {
    let default = git::config(repo, "merge.default")?;
    let driver = git::config(repo, &driver_key())?;
    Ok(default.as_deref() == Some(NAME) && driver.is_some())
}

/// 装上。`merge.default` 已经是别的驱动时不动它，报 `taken`。返回改没改配置。
pub fn install(repo: &Repo) -> Result<bool> {
    let default = git::config(repo, "merge.default")?;
    if let Some(other) = default.as_deref().filter(|d| *d != NAME) {
        return err(
            "taken",
            format!(
                "merge.default 已经是 {other}，没有改它。要换成这个驱动，先 git config --unset merge.default"
            ),
        );
    }
    let mut changed = false;
    let want = [
        (
            format!("merge.{NAME}.name"),
            "aigit-mergedriver：两边在同一处各插了几行时两边都留".to_string(),
        ),
        (driver_key(), driver_command(git::version(repo)?)),
    ];
    for (key, value) in want {
        if git::config(repo, &key)?.as_deref() != Some(value.as_str()) {
            repo.ok(&["config", "--replace-all", &key, &value])?;
            changed = true;
        }
    }
    if default.is_none() {
        repo.ok(&["config", "merge.default", NAME])?;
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
