//! `.git/config` 里引用生成设置的那一行：总在最后，换版时一次写完。

use crate::{Result, err};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::git::{ConfigOriginEntry, Git};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const KEY: &str = "include.path";
const PREFIX: &str = "aigit/settings/";
/// 旧版 `aigit setup` 写的引用，换成新的时一起去掉。
const OLD: &str = "aigit/setup/project.gitconfig";

fn is_ours(path: &str) -> bool {
    path.starts_with(PREFIX) || path == OLD
}

pub fn value(name: &str) -> String {
    format!("{PREFIX}{name}.gitconfig")
}

/// `.git/config` 里现在登记的引用，旧版的也算。
pub fn registered(git: &Git) -> Result<Vec<String>> {
    let all = git.config_local_all(KEY)?;
    Ok(all.into_iter().filter(|path| is_ours(path)).collect())
}

/// 这一条是不是从生成的那份读来的。
pub fn from_generated(entry: &ConfigOriginEntry) -> bool {
    let origin = entry.origin.replace('\\', "/");
    let file = origin.rsplit_once('/').map_or("", |(dir, _)| dir);
    file.ends_with(PREFIX.trim_end_matches('/')) || origin.ends_with(OLD)
}

/// 把引用换成 `wanted`（`None` 是撤掉），放到文件最后。
/// 和 git 写配置一样先独占 `config.lock`，写好整份再换名，中间没有缺设置的时候。
pub fn replace(git: &Git, wanted: Option<&str>) -> Result<()> {
    let config = git.common_dir.join("config").canonicalize()?;
    let lock = Lock::take(&config)?;
    for old in registered(git)? {
        let file = lock.0.to_string_lossy();
        let mut args = vec!["config", "--file", &file, "--fixed-value"];
        args.extend(["--unset-all", KEY, &old]);
        git.checked(&args)?;
    }
    if let Some(path) = wanted {
        let mut body = fs::read(&lock.0)?;
        if !body.ends_with(b"\n") {
            body.push(b'\n');
        }
        write!(body, "[include]\n\tpath = {path}\n")?;
        fs::write(&lock.0, body)?;
    }
    fsutil::rename_with_retry(&lock.0, &config)?;
    // 名字已经让出来了，再删就会删到别人新占的锁。
    std::mem::forget(lock);
    Ok(())
}

/// 没换成名就删掉，不留下挡住别人的锁。
struct Lock(PathBuf);

impl Lock {
    fn take(config: &Path) -> Result<Self> {
        let path = config.with_file_name("config.lock");
        for _ in 0..100 {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let lock = Self(path);
                    file.write_all(&fs::read(config)?)?;
                    file.set_permissions(fs::metadata(config)?.permissions())?;
                    return Ok(lock);
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
        err(
            "busy",
            format!("{} 一直被占着，没能换上新设置", path.display()),
        )
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
