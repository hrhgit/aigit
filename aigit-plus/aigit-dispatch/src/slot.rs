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
use std::time::Duration;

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

/// 接着做的卡回到它原来的目录。
pub fn hold(files: &Files, dir: &str) -> Result<Slot> {
    let dir = PathBuf::from(dir);
    let n = dir.file_name().and_then(|n| n.to_str()?.parse().ok());
    let n = n
        .filter(|_| dir.is_dir())
        .ok_or_else(|| Error::new("dir", format!("回不到原来的工作目录 {}", dir.display())))?;
    let lock = fsutil::try_lock_exclusive(&files.slot(n))?
        .ok_or_else(|| Error::new("busy", format!("工作目录 {} 正在使用", dir.display())))?;
    Ok(Slot { dir, _lock: lock })
}

/// 没收场的卡占着的目录。它的进程可能已经不在，锁看不出来。
fn claimed(cwd: &Path) -> Result<Vec<PathBuf>> {
    let cards = center::command_json(cwd, &["card", "ls", "--json"])?;
    let cards = cards["cards"].as_array().into_iter().flatten();
    Ok(cards
        .filter(|card| card["machine"].is_null() && !card["to"].is_null())
        .filter_map(|card| card["dir"].as_str().filter(|dir| !dir.is_empty()))
        .map(PathBuf::from)
        .collect())
}

/// 找一个空着的，没有就新建。不设个数上限。
pub fn take(git: &Git, cwd: &Path, files: &Files, deadline: Option<i64>) -> Result<Slot> {
    let root = root(git)?;
    let claimed = claimed(cwd)?;
    for n in 1.. {
        crate::repair::check_deadline(deadline)?;
        let Some(lock) = fsutil::try_lock_exclusive(&files.slot(n))? else {
            continue;
        };
        let dir = root.join(n.to_string());
        let path = dir.to_string_lossy();
        if !dir.exists() {
            let name = format!("dispatch-{n}");
            center::command_json(cwd, &["connect", &path, "--name", &name, "--json"])?;
        } else if claimed.iter().any(|used| fsutil::same_dir(used, &dir))
            || unlanded_until(&dir, deadline)?.is_some()
        {
            continue;
        } else {
            center::command_json(&dir, &["sync", "--json"])?;
        }
        crate::repair::clear(files, &dir)?;
        return Ok(Slot { dir, _lock: lock });
    }
    unreachable!()
}

/// 目录里还有没落地的改动时，说清是什么。排着队的等它出结果。
pub fn unlanded_until(dir: &Path, deadline: Option<i64>) -> Result<Option<String>> {
    loop {
        crate::repair::check_deadline(deadline)?;
        let status = center::command_json(dir, &["status", "--no-plugins", "--json"])?;
        let change = &status["status"];
        if !change["queue"].is_null() && change["queue"]["ended"].is_null() {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let paths = change["conflicts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["with"].is_null())
            .flat_map(|c| c["paths"].as_array().into_iter().flatten())
            .filter_map(|p| p.as_str())
            .collect::<Vec<_>>();
        if !paths.is_empty() {
            return Ok(Some(format!(
                "改动和主干冲突，没有落地：{}。运行 `aigit merge`，在文件里解掉冲突标记，再运行 `aigit land`",
                paths.join("、")
            )));
        }
        let out = git::output(git::command(dir).args(["status", "--porcelain"]), None)?
            .checked(|| "git status".into())?;
        return Ok((!change.is_null() || !out.stdout.is_empty()).then(|| {
            "改动还没有落到主干。用 `aigit status` 看原因，处理好后运行 `aigit land`".into()
        }));
    }
}
