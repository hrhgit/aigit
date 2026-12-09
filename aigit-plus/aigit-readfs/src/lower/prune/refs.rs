//! 收集下层引用根集（主干 + 主/链接工作树 + 显式 `--layer`），共用 `config` 与 `lower::commit_in_store`（C4 / C7）。
//!
//! 原则（S4、M5）：
//! - 根集采不全时一律返回 `Err` 中止清理，绝不静默跳过工作树或吞错；
//! - 主干引用优先零子进程直读松散文件与 `packed-refs`，仅符号引用或 reftable 时回退 `git`；
//! - 同一轮 `cow prune` 内 `prune_one` 做 S3 复核时，对无 `[include]` 且文件指纹未变的配置复用缓存，
//!   每次仍实时复查 `refs/aigit/main`、`worktrees/`、默认层目录与每个 `<layer>/lower`。

use crate::config::{self, CowConfig};
use crate::imp;
use crate::lower::{commit_in_store, is_commit_hex};
use crate::slots::io_error;
use crate::{Error, Result};
use aigit_plugin_kit::git;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

type Stamp = Option<[i64; 8]>;

struct CachedConfig {
    common_stamp: Stamp,
    wt_stamp: Stamp,
    cfg: CowConfig,
}

/// 同一轮清理中复用的引用收集器：消除 `packed-refs` 与 `prune_one` 循环内的 $O(K \cdot W)$ 子进程退化（C7）。
pub(super) struct RefCollector<'a> {
    store: &'a Path,
    common_dir: Option<&'a Path>,
    extra_layers: &'a [PathBuf],
    common_has_include: Option<(Stamp, bool)>,
    wt_cache: HashMap<PathBuf, CachedConfig>,
}

impl<'a> RefCollector<'a> {
    pub(super) fn new(
        store: &'a Path,
        common_dir: Option<&'a Path>,
        extra_layers: &'a [PathBuf],
    ) -> Self {
        Self {
            store,
            common_dir,
            extra_layers,
            common_has_include: None,
            wt_cache: HashMap::new(),
        }
    }

    /// 收集当前下层库 `store` 里不能删除的主干提交和工作树/层引用集合。
    pub(super) fn collect(&mut self) -> Result<(Option<String>, HashSet<String>)> {
        let mut main_commit = None;
        let mut refs = HashSet::new();

        for layer in self.extra_layers {
            if !layer.is_dir() {
                return Err(Error::new(
                    "usage",
                    format!("--layer 指定的层目录不存在：{}", layer.display()),
                ));
            }
            record_layer_lower(self.store, layer, &mut refs)?;
        }

        if let Some(common_dir) = self.common_dir {
            main_commit = read_main_commit(common_dir)?;
            let common_cfg_path = common_dir.join("config");
            let common_stamp = file_stamp_opt(&common_cfg_path)?;
            let common_inc = self.check_common_include(&common_cfg_path, common_stamp);

            let mut seen = HashSet::new();
            for wt in config::list_worktrees(common_dir)? {
                let cfg = self.read_wt_config_cached(&wt.gitdir, common_stamp, common_inc)?;
                if let Some(wl) = config::layer_from_config(&wt.gitdir, &cfg)? {
                    if seen.insert(wl.layer.clone()) {
                        record_layer_lower(self.store, &wl.layer, &mut refs)?;
                    }
                    if let Some(extra) = wl.default_layer_dir
                        && seen.insert(extra.clone())
                    {
                        record_layer_lower(self.store, &extra, &mut refs)?;
                    }
                }
            }
        }
        Ok((main_commit, refs))
    }

    fn check_common_include(&mut self, cfg_path: &Path, stamp: Stamp) -> bool {
        if let Some((cached_stamp, has_inc)) = self.common_has_include
            && cached_stamp == stamp
        {
            return has_inc;
        }
        let has_inc = file_mentions_include(cfg_path);
        self.common_has_include = Some((stamp, has_inc));
        has_inc
    }

    fn read_wt_config_cached(
        &mut self,
        wt_gitdir: &Path,
        common_stamp: Stamp,
        common_inc: bool,
    ) -> Result<CowConfig> {
        let wt_cfg_path = wt_gitdir.join("config.worktree");
        let wt_stamp = file_stamp_opt(&wt_cfg_path)?;
        if !common_inc
            && let Some(cached) = self.wt_cache.get(wt_gitdir)
            && cached.common_stamp == common_stamp
            && cached.wt_stamp == wt_stamp
        {
            return Ok(cached.cfg.clone());
        }
        let cfg = config::read_cow_config(wt_gitdir)?;
        if !common_inc && !file_mentions_include(&wt_cfg_path) {
            self.wt_cache.insert(
                wt_gitdir.to_path_buf(),
                CachedConfig {
                    common_stamp,
                    wt_stamp,
                    cfg: cfg.clone(),
                },
            );
        } else {
            self.wt_cache.remove(wt_gitdir);
        }
        Ok(cfg)
    }
}

fn record_layer_lower(store: &Path, layer: &Path, refs: &mut HashSet<String>) -> Result<()> {
    if let Some(lower) = crate::read_lower(layer)?
        && let Some(commit) = commit_in_store(&lower, store)
    {
        refs.insert(commit);
    }
    Ok(())
}

fn file_stamp_opt(path: &Path) -> Result<Stamp> {
    match std::fs::metadata(path) {
        Ok(m) => Ok(Some(imp::file_stamp(&m))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(path, e)),
    }
}

fn file_mentions_include(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.to_ascii_lowercase().contains("[include")
}

/// 读 `refs/aigit/main`：先直读松散文件，再直读 `packed-refs`（0 子进程），仅符号引用或 reftable 回退 `git`（C7）。
pub(super) fn read_main_commit(common_dir: &Path) -> Result<Option<String>> {
    let loose = common_dir.join("refs").join("aigit").join("main");
    match std::fs::read_to_string(&loose) {
        Ok(text) => {
            let trimmed = text.trim();
            if is_commit_hex(trimmed) {
                return Ok(Some(trimmed.to_string()));
            }
            return read_main_via_git(common_dir);
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io_error(&loose, e)),
    }

    let packed = common_dir.join("packed-refs");
    match std::fs::read_to_string(&packed) {
        Ok(text) => {
            if let Some(commit) = parse_packed_ref(&text, git::MAIN_REF) {
                return Ok(Some(commit));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io_error(&packed, e)),
    }

    if common_dir.join("reftable").exists() {
        return read_main_via_git(common_dir);
    }
    Ok(None)
}

pub(super) fn parse_packed_ref(text: &str, target_ref: &str) -> Option<String> {
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        let Some((oid, name)) = trimmed.split_once(' ') else {
            continue;
        };
        if name.trim() != target_ref {
            continue;
        }
        // 若紧跟 peeled 标签行 `^<commit>`，优先用剥离后的提交号。
        if let Some(next) = lines.peek()
            && let Some(peeled) = next.trim().strip_prefix('^')
            && is_commit_hex(peeled)
        {
            return Some(peeled.to_string());
        }
        if is_commit_hex(oid) {
            return Some(oid.to_string());
        }
    }
    None
}

fn read_main_via_git(common_dir: &Path) -> Result<Option<String>> {
    let g = git::Git {
        common_dir: common_dir.to_path_buf(),
        data_dir: common_dir.join("aigit"),
        config_error: Some("config"),
    };
    g.main_commit()
}
