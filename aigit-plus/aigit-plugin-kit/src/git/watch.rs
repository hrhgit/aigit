//! git 配置文件监视：记录仓库 `config`、全局 `~/.gitconfig` 与 XDG `git/config` 的文件戳，
//! 戳没变时复用上次读到的配置，不起 `git config` 子进程。

use crate::platform::{self, FileStamp};
use std::path::{Path, PathBuf};

/// 监视单个仓库相关的 git 配置文件（仓库 `config`、全局 `~/.gitconfig`、XDG `git/config`），
/// 仅在文件戳变化或尚无缓存时调用加载函数重读。
#[derive(Debug)]
pub struct ConfigWatch<T> {
    paths: Vec<PathBuf>,
    stamp: Option<Vec<Option<FileStamp>>>,
    cached: Option<T>,
}

impl<T> ConfigWatch<T> {
    /// 针对仓库公共目录 `common_dir` 构造配置监视（照内核 `read_config_stamp` 的文件列表，
    /// 不含 attributes 与 hooks）。
    pub fn new(common_dir: &Path) -> Self {
        let mut paths = vec![common_dir.join("config")];
        paths.extend(global_config_paths());
        Self {
            paths,
            stamp: None,
            cached: None,
        }
    }

    /// 监视指定的一组路径（供测试隔离全局配置路径）。
    pub fn for_paths(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            stamp: None,
            cached: None,
        }
    }

    /// 所监视的全部配置文件路径。
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// 清空缓存，强制下次调用重读。
    pub fn invalidate(&mut self) {
        self.stamp = None;
        self.cached = None;
    }

    fn read_stamp(&self) -> Vec<Option<FileStamp>> {
        self.paths.iter().map(|p| platform::file_stamp(p)).collect()
    }

    /// 戳未变且已有缓存时直接返回上次的配置；否则调 `load` 重读并更新缓存。
    /// 返回 `(配置引用, 本次是否触发了重读)`。
    pub fn get_or_load_changed<E>(
        &mut self,
        load: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<(&T, bool), E> {
        let cur = self.read_stamp();
        let changed = self.stamp.as_ref() != Some(&cur) || self.cached.is_none();
        if changed {
            match load() {
                Ok(val) => {
                    self.stamp = Some(cur);
                    return Ok((self.cached.insert(val), true));
                }
                Err(e) => {
                    self.stamp = None;
                    self.cached = None;
                    return Err(e);
                }
            }
        }
        match self.cached.as_ref() {
            Some(val) => Ok((val, false)),
            None => unreachable!("checked cached is_some above"),
        }
    }

    /// 同 [`Self::get_or_load_changed`]，只返回配置引用。
    pub fn get_or_load<E>(
        &mut self,
        load: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<&T, E> {
        self.get_or_load_changed(load).map(|(cfg, _)| cfg)
    }
}

/// 全局与 XDG 的 git 配置文件路径（照内核 `crates/aigit/src/center.rs`，不含 attributes）。
pub(crate) fn global_config_paths() -> Vec<PathBuf> {
    if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if global.is_empty() {
            return Vec::new();
        }
        return vec![PathBuf::from(global)];
    }
    let mut paths = Vec::new();
    let home = platform::home_dir();
    if let Some(h) = &home {
        paths.push(h.join(".gitconfig"));
    }
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".config")));
    if let Some(xdg) = xdg {
        paths.push(xdg.join("git").join("config"));
    }
    paths
}
