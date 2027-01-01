//! 文件系统剩余空间、整仓预算与缓存预算。

use crate::config::Config;
use crate::measure::MeasuredCache;
use aigit_plugin_kit::platform::{self, FsSpace};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 单个文件系统的当前空间快照。
#[derive(Debug, Clone)]
pub struct FsSnapshot {
    pub path: PathBuf,
    pub total: u64,
    pub free: u64,
    pub fs_id: u64,
    pub tight: bool,
}

/// 给定一组路径，按 `fs_id` 去重查询它们所在文件系统的空间情况。
pub fn collect_filesystems(paths: &[PathBuf], cfg: &Config) -> Vec<FsSnapshot> {
    let mut seen: HashMap<u64, usize> = HashMap::new();
    let mut out = Vec::new();
    for path in paths {
        let Ok(sp) = platform::fs_space(path) else {
            continue;
        };
        if seen.contains_key(&sp.fs_id) {
            continue;
        }
        let tight = cfg.min_free.is_tight(sp.total, sp.free);
        seen.insert(sp.fs_id, out.len());
        out.push(FsSnapshot {
            path: path.clone(),
            total: sp.total,
            free: sp.free,
            fs_id: sp.fs_id,
            tight,
        });
    }
    out
}

/// 在一圈清理（含 `-n` 预演）中动态跟踪各文件系统剩余空间与缓存合计。
#[derive(Debug, Default)]
pub struct SpaceTracker {
    pub(crate) project: Option<crate::project::Usage>,
    pub(crate) build_goal: Option<u64>,
    dry_run: bool,
    by_id: HashMap<u64, FsSpace>,
    path_to_id: HashMap<PathBuf, u64>,
    rep_paths: HashMap<u64, PathBuf>,
    #[cfg(test)]
    probes: usize,
}

impl SpaceTracker {
    pub fn new(dry_run: bool) -> Self {
        Self {
            dry_run,
            ..Self::default()
        }
    }

    /// 登记一个代表路径（用于最终汇总各文件系统和判断结束时是否仍紧）。
    pub fn register_path(&mut self, path: &Path) {
        let _ = self.query_space(path);
    }

    /// 采样已经读过缓存根的卷号。只有该卷已有本轮余量时才省去系统查询。
    pub(crate) fn register_cache(&mut self, cache: &MeasuredCache) {
        if let Some(id) = cache.root_fs
            && self.by_id.contains_key(&id)
        {
            self.path_to_id.insert(cache.candidate.path.clone(), id);
        } else {
            self.register_path(&cache.candidate.path);
        }
    }

    fn query_space(&mut self, path: &Path) -> Option<FsSpace> {
        if let Some(&id) = self.path_to_id.get(path)
            && let Some(&sp) = self.by_id.get(&id)
        {
            return Some(sp);
        }
        let probe = if path.exists() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        #[cfg(test)]
        {
            self.probes += 1;
        }
        let sp = platform::fs_space(probe).ok()?;
        self.path_to_id.insert(path.to_path_buf(), sp.fs_id);
        self.rep_paths
            .entry(sp.fs_id)
            .or_insert_with(|| probe.to_path_buf());
        self.by_id.entry(sp.fs_id).or_insert(sp);
        self.by_id.get(&sp.fs_id).copied()
    }

    pub(crate) fn over_budget(&self, cache_bytes: u64, cfg: &Config) -> bool {
        cfg.max_size.is_some_and(|limit| cache_bytes > limit)
            || self
                .project
                .as_ref()
                .zip(cfg.max_project_size)
                .is_some_and(|(usage, limit)| usage.bytes > limit)
    }

    pub(crate) fn make_room(&self, candidate: &crate::find::CacheCandidate) -> bool {
        matches!(candidate.scope, crate::find::CacheScope::Build { .. })
            && self
                .project
                .as_ref()
                .zip(self.build_goal)
                .is_some_and(|(usage, goal)| usage.bytes > goal)
    }

    pub fn is_cache_tight(
        &mut self,
        cache_path: &Path,
        total_cache_bytes: u64,
        cfg: &Config,
    ) -> bool {
        if self.over_budget(total_cache_bytes, cfg) {
            return true;
        }
        self.is_filesystem_tight(cache_path, cfg)
    }

    pub fn is_filesystem_tight(&mut self, cache_path: &Path, cfg: &Config) -> bool {
        self.query_space(cache_path)
            .is_some_and(|sp| cfg.min_free.is_tight(sp.total, sp.free))
    }

    /// 刚清掉一块后更新状态：真实清理时清空缓存以重新问操作系统；预演时模拟增加剩余空间。
    pub fn record_freed(&mut self, cache_path: &Path, freed_bytes: u64) {
        if let Some(usage) = &mut self.project {
            usage.removed(cache_path);
        }
        if self.dry_run {
            if let Some(sp) = self.query_space(cache_path)
                && let Some(slot) = self.by_id.get_mut(&sp.fs_id)
            {
                slot.free = slot.free.saturating_add(freed_bytes).min(slot.total);
            }
        } else {
            self.by_id.clear();
            self.path_to_id.clear();
        }
    }

    /// 结束时检查是否仍紧（任一已登记文件系统低于 `minFree` 或剩余缓存合计超过 `maxSize`）。
    pub fn is_any_tight(&mut self, total_cache_bytes: u64, cfg: &Config) -> bool {
        if self.over_budget(total_cache_bytes, cfg) {
            return true;
        }
        let reps: Vec<PathBuf> = self.rep_paths.values().cloned().collect();
        for p in reps {
            if let Some(sp) = self.query_space(&p)
                && cfg.min_free.is_tight(sp.total, sp.free)
            {
                return true;
            }
        }
        false
    }

    /// 返回当前已登记的各文件系统快照（按代表路径排序）。
    pub fn snapshots(&mut self, cfg: &Config) -> Vec<FsSnapshot> {
        let mut pairs: Vec<(u64, PathBuf)> = self
            .rep_paths
            .iter()
            .map(|(&id, p)| (id, p.clone()))
            .collect();
        pairs.sort_by(|a, b| a.1.cmp(&b.1));
        let mut out = Vec::with_capacity(pairs.len());
        for (_, path) in pairs {
            if let Some(sp) = self.query_space(&path) {
                out.push(FsSnapshot {
                    path,
                    total: sp.total,
                    free: sp.free,
                    fs_id: sp.fs_id,
                    tight: cfg.min_free.is_tight(sp.total, sp.free),
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::{CacheCandidate, CacheScope, CacheWhy};
    use crate::measure::measure_cache;
    use aigit_test_kit::TestRepo;
    use std::fs;

    fn sample(root: &Path, name: &str) -> MeasuredCache {
        let path = root.join(name);
        fs::create_dir_all(&path).unwrap();
        measure_cache(CacheCandidate {
            path,
            scope: CacheScope::Worktree(root.to_path_buf()),
            why: CacheWhy::Tag,
            is_symlink: false,
            has_worktree: false,
            locked: false,
            protection: None,
        })
        .unwrap()
    }

    #[test]
    fn registered_volume_is_reused_until_real_removal() {
        let lab = TestRepo::scratch("aigit-disk", "volume");
        let first = sample(&lab.repo, "one");
        let second = sample(&lab.repo, "two");
        let mut tracker = SpaceTracker::new(false);
        tracker.register_cache(&first);
        tracker.register_cache(&second);
        let expected = if cfg!(unix) { 1 } else { 2 };
        assert_eq!(tracker.probes, expected);
        let path = &second.candidate.path;
        assert_eq!(
            tracker.query_space(path),
            tracker.query_space(&first.candidate.path)
        );
        assert_eq!(tracker.probes, expected);
        fs::remove_dir(&first.candidate.path).unwrap();
        tracker.record_freed(&first.candidate.path, first.bytes);
        assert!(tracker.query_space(path).is_some());
        assert_eq!(tracker.probes, expected + 1);
    }

    #[test]
    fn unregistered_or_unknown_volume_requires_a_path_probe() {
        let lab = TestRepo::scratch("aigit-disk", "unknown-volume");
        let mut first = sample(&lab.repo, "one");
        let mut second = sample(&lab.repo, "two");
        let mut tracker = SpaceTracker::new(true);
        let actual = tracker.query_space(&lab.repo).unwrap();
        first.root_fs = Some(actual.fs_id.wrapping_add(1));
        second.root_fs = None;
        for cache in [&first, &second] {
            tracker.register_cache(cache);
            assert_eq!(tracker.query_space(&cache.candidate.path), Some(actual));
        }
        assert_eq!(tracker.probes, 3);
        tracker.record_freed(&first.candidate.path, 4096);
        let updated = tracker.query_space(&second.candidate.path).unwrap();
        assert_eq!(updated.free, (actual.free + 4096).min(actual.total));
        assert_eq!(tracker.probes, 3);
    }
}
