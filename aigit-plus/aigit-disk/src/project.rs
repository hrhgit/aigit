//! 整仓预算按登记的工作目录和 Git 公共目录核算。缓存只是其中允许回收的一部分。
use crate::measure::Contents;
use crate::{Repo, Result, format_bytes};
use aigit_fs::DiskReader;
use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
pub(crate) mod incremental;

#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub(crate) struct Usage {
    pub bytes: u64,
    /// du 的中心文件合计，独立于整仓去重，保留模拟删除前的值。
    pub center_bytes: Option<u64>,
    caches: HashMap<PathBuf, Contents>,
    // 项目内还有非缓存引用的文件不会因清缓存而释放，不进这张表。
    references: HashMap<(u64, u64), (usize, u64)>,
}

impl Usage {
    pub(crate) fn exclusive(&self, cache: &Path) -> u64 {
        self.caches.get(cache).map_or(0, Contents::exclusive)
    }

    fn from_parts(fixed: Contents, caches: HashMap<PathBuf, Contents>) -> Self {
        let mut bytes = fixed.directories + fixed.file_bytes();
        let mut references = HashMap::new();
        for cache in caches.values() {
            bytes += cache.exclusive();
            for (id, size) in &cache.links {
                if fixed.links.contains_key(id) {
                    continue;
                }
                let (count, charged) = references.entry(*id).or_insert((0, *size));
                if *count == 0 {
                    bytes += *charged;
                }
                *count += 1;
            }
        }
        Self {
            bytes,
            center_bytes: None,
            caches,
            references,
        }
    }

    // 只更新本块涉及的硬链接，最后一份从项目中消失时才扣减。
    pub fn removed(&mut self, path: &Path) {
        let Some(cache) = self.caches.remove(path) else {
            return;
        };
        self.bytes -= cache.exclusive();
        for id in cache.links.keys() {
            if let Some((count, charged)) = self.references.get_mut(id) {
                *count -= 1;
                if *count == 0 {
                    self.bytes -= *charged;
                }
            }
        }
    }
}

/// 只在同一轮采集期间使用，预算复核必须从空表重新读。根目录自身由整仓遍历计量。
#[derive(Default)]
pub(crate) struct Scan {
    measured: HashMap<PathBuf, (platform::FileIdentity, Contents)>,
    pub center: Option<Center>,
    report_center: bool,
    #[cfg(target_os = "macos")]
    round: Option<Result<Box<incremental::Round>>>,
}

/// 找标记时合计经过的目录，在缓存边界停下。清理器自己会改动 disk/，单独量。
pub(crate) struct Center {
    pub id: platform::FileIdentity,
    pub files: Contents,
    pub pending: Vec<OsString>,
}

/// 单层计量，文件只留下合计和跨目录去重需要的硬链接。
#[derive(Default)]
struct Directory {
    files: Contents,
    subdirs: Vec<(OsString, platform::FileDiskInfo)>,
}

impl Directory {
    fn add(&mut self, subdir: Option<OsString>, info: platform::FileDiskInfo) {
        if let Some(name) = subdir {
            self.subdirs.push((name, info));
        } else {
            self.files.add_file(info);
        }
    }
}

impl Center {
    /// 把已经走过的层合成一层。只留下真实缓存目录和需要在锁内重查的状态目录。
    fn into_layer(self, dir: &Path, caches: &HashMap<PathBuf, &PathBuf>) -> Option<Directory> {
        if platform::file_identity(dir) != Some(self.id) {
            return None;
        }
        let mut layer = Directory {
            files: self.files,
            subdirs: Vec::with_capacity(self.pending.len()),
        };
        // 根消失、被替换成链接或父路径解析到别处时，回到正常的逐层计量。
        for name in self.pending {
            let path = dir.join(&name);
            let meta = fs::symlink_metadata(&path).ok()?;
            if !meta.is_dir() || (name != crate::NAME && !caches.contains_key(&path)) {
                return None;
            }
            layer.add(Some(name), platform::file_disk_info(&meta));
        }
        Some(layer)
    }
}

#[cfg(test)]
pub(crate) fn measure<'a>(
    repo: &'a Repo,
    worktrees: impl Iterator<Item = &'a PathBuf>,
    caches: impl Iterator<Item = &'a PathBuf>,
) -> Result<Usage> {
    Scan::default().finish(repo, worktrees, caches)
}

impl Scan {
    pub(crate) fn for_du() -> Self {
        Self {
            report_center: true,
            ..Self::default()
        }
    }

    pub(crate) fn record(&mut self, path: &Path, id: platform::FileIdentity, contents: Contents) {
        self.measured.insert(path.to_path_buf(), (id, contents));
    }

    /// 与找缓存共用一份工作目录清单。手动实删在锁外取样时没有 scan。
    pub(crate) fn discover<T>(
        _repo: &Repo,
        _worktrees: &[aigit_plugin_kit::git::WorktreeInfo],
        scan: Option<&mut Self>,
        collect: impl FnOnce(Option<&mut Self>) -> Result<T>,
    ) -> Result<T> {
        #[cfg(target_os = "macos")]
        if let Some(scan) = scan {
            return std::thread::scope(|scope| {
                let task = std::thread::Builder::new().spawn_scoped(scope, || {
                    incremental::Round::start(_repo, _worktrees.iter().map(|w| &w.path), true)
                });
                let result = collect(Some(scan));
                scan.round = Some(
                    task.map_err(crate::Error::from)
                        .and_then(|worker| {
                            worker.join().map_err(|_| {
                                crate::Error::new("usage_failed", "读取上次计量记录意外中止")
                            })?
                        })
                        .map(Box::new),
                );
                result
            });
        }
        collect(scan)
    }

    /// 日常计量专用。删除前的独立复核始终走 finish，从空表开始。
    pub(crate) fn complete<'a>(
        self,
        repo: &'a Repo,
        worktrees: impl Iterator<Item = &'a PathBuf> + Clone,
        caches: impl Iterator<Item = &'a PathBuf>,
        _publish: bool,
    ) -> Result<(Usage, Value)> {
        #[cfg(target_os = "macos")]
        {
            let mut scan = self;
            let round = scan.round.take().unwrap_or_else(|| {
                incremental::Round::start(repo, worktrees.clone(), false).map(Box::new)
            });
            match round {
                Ok(round) => round.finish(scan, repo, worktrees, caches, _publish),
                Err(error) => {
                    let usage = scan.finish(repo, worktrees, caches)?;
                    Ok((
                        usage,
                        json!({"published":false, "reused":0, "error":error.code}),
                    ))
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        Ok((self.finish(repo, worktrees, caches)?, Value::Null))
    }

    pub(crate) fn finish<'a>(
        self,
        repo: &'a Repo,
        worktrees: impl Iterator<Item = &'a PathBuf>,
        caches: impl Iterator<Item = &'a PathBuf>,
    ) -> Result<Usage> {
        self.finish_with(repo, worktrees, caches, |reader, dir| {
            reader.fold_usage(dir, Directory::add)
        })
    }

    fn finish_with<'a>(
        mut self,
        repo: &'a Repo,
        worktrees: impl Iterator<Item = &'a PathBuf>,
        caches: impl Iterator<Item = &'a PathBuf>,
        mut read: impl FnMut(&mut DiskReader, &Path) -> std::io::Result<Directory>,
    ) -> Result<Usage> {
        let mut roots = HashSet::new();
        for root in worktrees.chain(std::iter::once(&repo.common_dir)) {
            if fs::symlink_metadata(root)?.is_dir() {
                roots.insert(fs::canonicalize(root)?);
            }
        }
        let caches: HashMap<_, _> = caches
            .map(|path| (crate::prune_guard::lexical_with_canon_parent(path), path))
            .filter(|(path, _)| !roots.contains(path))
            .collect();
        // 有更小的独立计量范围时，不能把子树一股脑归到外层缓存。
        for path in roots.iter().chain(caches.keys()) {
            for parent in path.ancestors().skip(1) {
                if let Some(cache) = caches.get(parent) {
                    self.measured.remove(*cache);
                }
            }
        }
        let data = crate::prune_guard::lexical_with_canon_parent(&repo.data_dir);
        // 中心里另有工作目录时，仍在原位置划分边界。
        let mut center = self
            .center
            .filter(|_| !roots.iter().any(|root| root.starts_with(&data)));
        let mut center_files: Option<Contents> = None;
        let mut fixed = Contents::default();
        let mut blocks: HashMap<PathBuf, Contents> = HashMap::new();
        let mut reader = DiskReader::default();
        // 嵌套的工作目录和 .git 从各自根部开始，父目录遇到它们就跳过。
        for root in &roots {
            let info = platform::file_disk_info(&fs::symlink_metadata(root)?);
            let mut stack = vec![(root.clone(), None, info.disk_bytes)];
            while let Some((dir, mut owner, dir_bytes)) = stack.pop() {
                let layer = if let Some(&cache) = caches.get(&dir) {
                    blocks.insert(cache.clone(), Contents::default());
                    owner = Some(cache);
                    if let Some((id, files)) = self.measured.remove(cache)
                        && platform::file_identity(&dir) == Some(id)
                    {
                        Directory {
                            files,
                            subdirs: Vec::new(),
                        }
                    } else {
                        reader.fold_usage(&dir, Directory::add)?
                    }
                } else if center.is_some()
                    && dir == data
                    && let Some(merged) = center.take().and_then(|c| c.into_layer(&dir, &caches))
                {
                    center_files = self.report_center.then(Contents::default);
                    merged
                } else if owner.is_some() {
                    reader.fold_usage(&dir, Directory::add)?
                } else {
                    read(&mut reader, &dir)?
                };
                if let Some(files) = &mut center_files
                    && dir.starts_with(&data)
                {
                    files.unique += layer.files.unique;
                    files.links.extend(&layer.files.links);
                }
                let contents = match owner {
                    Some(cache) => blocks.get_mut(cache).expect("registered cache"),
                    None => &mut fixed,
                };
                contents.directories += dir_bytes;
                contents.merge(layer.files);
                for (name, file) in layer.subdirs {
                    let path = dir.join(name);
                    if roots.contains(&path)
                        || crate::measure::is_different_fs(info.fs_id, file.fs_id)
                    {
                        continue;
                    }
                    stack.push((path, owner, file.disk_bytes));
                }
            }
        }
        let mut usage = Usage::from_parts(fixed, blocks);
        usage.center_bytes = center_files.map(|files| files.file_bytes());
        Ok(usage)
    }
}

pub(crate) fn report(bytes: Option<u64>, limit: Option<u64>) -> Value {
    if bytes.is_none() && limit.is_none() {
        return Value::Null;
    }
    json!({
        "bytes": bytes, "limit": limit,
        "over": bytes.zip(limit).map(|(used, max)| used.saturating_sub(max)),
        "remaining": bytes.zip(limit).map(|(used, max)| max.saturating_sub(used)),
    })
}

pub(crate) fn render(project: &Value) -> Option<String> {
    if project.is_null() {
        return None;
    }
    let used = project["bytes"]
        .as_u64()
        .map(format_bytes)
        .unwrap_or_else(|| "尚未统计".into());
    let mut line = format!("项目合计 {used}");
    if let Some(limit) = project["limit"].as_u64() {
        line.push_str(&format!("，上限 {}", format_bytes(limit)));
    }
    if let Some(over) = project["over"].as_u64().filter(|v| *v > 0) {
        line.push_str(&format!("，超出 {}", format_bytes(over)));
    } else if let Some(remaining) = project["remaining"].as_u64() {
        line.push_str(&format!("，额度还剩 {}", format_bytes(remaining)));
    }
    Some(line)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::find::{CacheCandidate, CacheScope, CacheWhy};
    use crate::measure::measure_accounted;
    use aigit_test_kit::TestRepo;

    fn sample(scan: &mut Scan, worktree: &Path, cache: &Path) {
        let candidate = CacheCandidate {
            path: cache.to_path_buf(),
            why: CacheWhy::Tag,
            scope: CacheScope::Worktree(worktree.to_path_buf()),
            is_symlink: false,
            has_worktree: false,
            locked: false,
            protection: None,
        };
        measure_accounted(candidate, Some(scan), |_, _| {}).unwrap();
        assert!(scan.measured.contains_key(cache));
    }

    #[test]
    fn merged_scan_matches_fresh_counts_after_cache_and_non_cache_changes() {
        let lab = TestRepo::scratch("aigit-disk", "project-scan");
        fs::create_dir_all(&lab.repo).unwrap();
        lab.git(&lab.repo, &["init", "-q"]);
        let repo = Repo::discover(&lab.repo).unwrap();
        let first = lab.repo.join("target");
        let second = repo.data_dir.join("test/cache");
        let ignored = lab.repo.join("ignored");
        fs::create_dir_all(first.join("debug")).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::write(lab.repo.join(".gitignore"), "target/\nignored\n").unwrap();
        let artifact = first.join("debug/artifact");
        fs::write(&artifact, vec![7; 65536]).unwrap();
        fs::hard_link(&artifact, first.join("twin")).unwrap();
        fs::hard_link(&artifact, second.join("other")).unwrap();
        fs::write(&ignored, vec![5; 65536]).unwrap();
        fs::hard_link(&ignored, second.join("retained")).unwrap();
        let compare = || {
            let roots = [&lab.repo];
            let caches = [&first, &second];
            let mut scan = Scan::default();
            for cache in caches {
                sample(&mut scan, &lab.repo, cache);
            }
            let mut merged = scan
                .finish(&repo, roots.into_iter(), caches.into_iter())
                .unwrap();
            let mut fresh = measure(&repo, roots.into_iter(), caches.into_iter()).unwrap();
            let before = fresh.bytes;
            assert_eq!(merged.bytes, before);
            for cache in [&first, &first, &second] {
                merged.removed(cache);
                fresh.removed(cache);
                assert_eq!(merged.bytes, fresh.bytes);
            }
            (before, merged.bytes)
        };
        let (small, retained) = compare();
        let stamp = fs::metadata(&first).unwrap().modified().unwrap();
        fs::write(&artifact, vec![9; 1024 * 1024]).unwrap();
        assert_eq!(fs::metadata(&first).unwrap().modified().unwrap(), stamp);
        let (large, after) = compare();
        assert!(large > small);
        assert_eq!(after, retained);
        fs::remove_file(&ignored).unwrap();
        assert!(compare().1 < retained);
    }

    #[test]
    fn replaced_cache_or_nested_root_requires_independent_accounting() {
        let lab = TestRepo::scratch("aigit-disk", "project-split");
        fs::create_dir_all(&lab.repo).unwrap();
        lab.git(&lab.repo, &["init", "-q"]);
        let repo = Repo::discover(&lab.repo).unwrap();
        let cache = lab.repo.join("target");
        fs::create_dir(&cache).unwrap();
        let mut scan = Scan::default();
        sample(&mut scan, &lab.repo, &cache);
        fs::rename(&cache, lab.root.join("old-cache")).unwrap();
        let nested = cache.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("pinned"), vec![6; 1024 * 1024]).unwrap();
        let original = scan
            .finish(&repo, [&lab.repo].into_iter(), [&cache].into_iter())
            .unwrap();
        let mut updated = Scan::default();
        sample(&mut updated, &lab.repo, &cache);
        let mut usage = updated
            .finish(
                &repo,
                [&lab.repo, &nested].into_iter(),
                [&cache].into_iter(),
            )
            .unwrap();
        assert_eq!(usage.bytes, original.bytes);
        usage.removed(&cache);
        let retained = platform::file_disk_info(&fs::metadata(nested.join("pinned")).unwrap());
        assert!(usage.bytes >= retained.disk_bytes);
    }

    #[test]
    fn nested_roots_shared_files_and_external_links() {
        let lab = TestRepo::scratch("aigit-disk", "project-links");
        fs::create_dir_all(&lab.repo).unwrap();
        lab.git(&lab.repo, &["init", "-q"]);
        let repo = Repo::discover(&lab.repo).unwrap();
        let nested = lab.repo.join("nested");
        let first = lab.repo.join("target");
        let second = nested.join("target");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let outside = lab.root.join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, nested.join("link")).unwrap();
        let count = |roots: Vec<&PathBuf>| {
            measure(&repo, roots.into_iter(), [&first, &second].into_iter()).unwrap()
        };
        let before = count(vec![&lab.repo]).bytes;
        fs::write(outside.join("external"), vec![1; 1024 * 1024]).unwrap();
        assert_eq!(count(vec![&lab.repo, &nested]).bytes, before);
        fs::write(first.join("a"), vec![2; 1024 * 1024]).unwrap();
        fs::hard_link(first.join("a"), second.join("b")).unwrap();
        let mut usage = count(vec![&lab.repo, &nested]);
        let size = platform::file_disk_info(&fs::metadata(first.join("a")).unwrap()).disk_bytes;
        assert_eq!(usage.bytes, count(vec![&lab.repo]).bytes);
        assert!(usage.bytes >= before + size && usage.bytes < before + size * 2);
        usage.removed(&first);
        assert!(usage.bytes >= size);
        usage.removed(&second);
        assert!(usage.bytes < size);
    }
}
