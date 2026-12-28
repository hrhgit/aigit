//! agent 干活的工作目录。做完的留着给下一张卡用，编译缓存不用重来。

use crate::Files;
use aigit_plugin_kit::{
    Error, Result, center,
    fsutil::{self, FileLock},
    git::{self, Git},
    hash::sha256_hex,
    platform,
};
use std::path::{Path, PathBuf};

pub struct Slot {
    pub dir: PathBuf,
    _lock: FileLock,
}

fn root(git: &Git) -> Result<PathBuf> {
    if let Some(root) = git.config("aigit-dispatch.root")? {
        return Ok(root.into());
    }
    let home = platform::home_dir().ok_or_else(|| Error::new("no_home", "找不到用户目录"))?;
    // 同名的仓库各用各的。
    let common = git.common_dir.to_string_lossy();
    let name = git
        .common_dir
        .parent()
        .and_then(Path::file_name)
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let hash = &sha256_hex(common.as_bytes())[..6];
    Ok(home.join("aigit-cards").join(format!("{name}-{hash}")))
}

/// 找一个空着的，没有就新建。不设个数上限。
pub fn take(git: &Git, cwd: &Path, files: &Files) -> Result<Slot> {
    let root = root(git)?;
    for n in 1.. {
        let Some(lock) = fsutil::try_lock_exclusive(&files.slot(n))? else {
            continue;
        };
        let dir = root.join(n.to_string());
        let path = dir.to_string_lossy();
        if !dir.exists() {
            let name = format!("dispatch-{n}");
            center::command_json(cwd, &["connect", &path, "--name", &name, "--json"])?;
        } else if !clean(&dir)? {
            continue;
        } else {
            center::command_json(&dir, &["sync", "--json"])?;
        }
        return Ok(Slot { dir, _lock: lock });
    }
    unreachable!()
}

/// 上一张卡没落地的改动还在里面时不能用。
fn clean(dir: &Path) -> Result<bool> {
    let status = center::command_json(dir, &["status", "--json"])?;
    if !status["change"].is_null() {
        return Ok(false);
    }
    let out = git::output(git::command(dir).args(["status", "--porcelain"]), None)?
        .checked(|| "git status".into())?;
    Ok(out.stdout.is_empty())
}
