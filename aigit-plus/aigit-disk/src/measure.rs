//! 量一块缓存及目录树大小：不跟软链接，实际磁盘占用，硬链接按身份只算一次，
//! 记下所有文件和目录（含根）修改时间的最大值，检测内部是否挂载了别的文件系统。

use crate::find::CacheCandidate;
use aigit_plugin_kit::platform::{self, DiskMetadata, DiskReader, EntryType, FileDiskInfo};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// 量完的一块缓存。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasuredCache {
    pub candidate: CacheCandidate,
    /// 真实缓存根所在卷；软链接、已替换的根和不提供卷号的平台留空。
    pub root_fs: Option<u64>,
    pub bytes: u64,
    pub files: u64,
    /// 块内所有文件与目录（含根）修改时间的最大值（Unix 秒）。
    pub written: i64,
    /// 遍历时是否碰到与根不在同一文件系统的子目录。
    pub has_mount: bool,
}

/// 一棵目录树或文件清单的占用统计（供 `du` 统计 tracked / ignored / untracked / center）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeStats {
    pub bytes: u64,
    pub files: u64,
}

/// 纯函数：判断子目录是否落在与缓存根目录不同的文件系统上。
pub fn is_different_fs(root_fs: Option<u64>, entry_fs: Option<u64>) -> bool {
    matches!((root_fs, entry_fs), (Some(a), Some(b)) if a != b)
}

/// 从 `Metadata` 取修改时间（Unix 秒）。
pub fn mtime_secs(meta: &Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// 一个计量范围内，普通文件和目录直接合计，硬链接留下身份供跨范围去重。
#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub(crate) struct Contents {
    // 中心文件合计只收文件，项目占用和可回收量还要算目录本身。
    pub unique: u64,
    pub directories: u64,
    pub links: HashMap<(u64, u64), u64>,
}

impl Contents {
    pub fn exclusive(&self) -> u64 {
        self.unique + self.directories
    }

    pub fn file_bytes(&self) -> u64 {
        self.unique + self.links.values().sum::<u64>()
    }

    pub fn merge(&mut self, other: Self) {
        self.unique += other.unique;
        self.directories += other.directories;
        self.links.extend(other.links);
    }

    /// 返回这个文件给本范围新增的字节数，供只计文件的缓存报告使用。
    pub fn add_file(&mut self, info: FileDiskInfo) -> u64 {
        if let Some((dev, ino, count)) = info.hardlink
            && count > 1
        {
            if self.links.insert((dev, ino), info.disk_bytes).is_some() {
                return 0;
            }
        } else {
            self.unique += info.disk_bytes;
        }
        info.disk_bytes
    }
}

fn add_file_usage(info: FileDiskInfo, contents: &mut Contents, stats: &mut TreeStats) {
    stats.files += 1;
    stats.bytes = stats.bytes.saturating_add(contents.add_file(info));
}

/// 回收工作目录时只需检查缓存内的挂载点。普通文件不参与判断，软链接不跟随。
pub(crate) fn cache_has_mount(root: &Path) -> std::io::Result<bool> {
    let meta = fs::symlink_metadata(root)?;
    if !meta.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    let root_fs = platform::file_disk_info(&meta).fs_id;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let meta = entry.metadata()?;
            if !meta.is_dir() {
                return Err(std::io::ErrorKind::NotADirectory.into());
            }
            if is_different_fs(root_fs, platform::file_disk_info(&meta).fs_id) {
                return Ok(true);
            }
            stack.push(entry.path());
        }
    }
    Ok(false)
}

/// 一层读完后只需保留文件合计、最晚写入时间、子目录和要报告的软链接。
#[derive(Default)]
pub(crate) struct Layer {
    pub files: Contents,
    pub children: Vec<(OsString, DiskMetadata)>,
    count: u64,
    written: u64,
}

impl Layer {
    pub fn add(&mut self, name: Option<OsString>, meta: DiskMetadata) {
        self.written = self.written.max(meta.modified.as_secs());
        if !meta.is_dir() {
            self.files.add_file(meta.disk);
            self.count += 1;
        }
        if let Some(name) = name {
            self.children.push((name, meta));
        }
    }
}

/// 量一块缓存；若在发现后已被删掉（NotFound）则返回 None。
pub fn measure_cache(candidate: CacheCandidate) -> Option<MeasuredCache> {
    measure_totals(candidate, None)
}

/// 预演和 du 只要统计量，不需要排列普通文件或为每个文件拼路径。
pub(crate) fn measure_totals(
    candidate: CacheCandidate,
    scan: Option<&mut crate::project::Scan>,
) -> Option<MeasuredCache> {
    measure_tree(candidate, scan, None).map(|(measured, _)| measured)
}

/// 锁内复核缓存合计时，仍只允许用读全的块。
pub(crate) fn complete_bytes(
    candidate: CacheCandidate,
    scan: Option<&mut crate::project::Scan>,
) -> u64 {
    measure_tree(candidate, scan, None)
        .filter(|(_, complete)| *complete)
        .map_or(0, |(measured, _)| measured.bytes)
}

type Observer<'a> = dyn FnMut(&Path, Option<&DiskMetadata>) + 'a;

/// 清理时在同一趟遍历中留下复核依据。读不全时通知调用方，不能据此批准删除。
pub(crate) fn measure_accounted(
    candidate: CacheCandidate,
    scan: Option<&mut crate::project::Scan>,
    mut observe: impl FnMut(&Path, Option<&DiskMetadata>),
) -> Option<MeasuredCache> {
    measure_tree(candidate, scan, Some(&mut observe)).map(|(measured, _)| measured)
}

/// 树指纹和私密文件示例需要有序的完整路径。批量计量未能读全时，也在此逐项核实。
fn ordered_layer(reader: &mut DiskReader, dir: &Path, observe: &mut Observer<'_>) -> Layer {
    let mut layer = Layer::default();
    let Ok(entries) = reader.read_sorted(dir) else {
        observe(dir, None);
        return layer;
    };
    let mut path = dir.to_path_buf();
    for entry in entries {
        let Ok(entry) = entry else {
            observe(dir, None);
            continue;
        };
        path.push(&entry.name);
        observe(&path, entry.metadata.as_ref().ok());
        path.pop();
        if let Ok(meta) = entry.metadata {
            layer.add(meta.is_dir().then_some(entry.name), meta);
        }
    }
    layer
}

fn measure_tree(
    mut candidate: CacheCandidate,
    scan: Option<&mut crate::project::Scan>,
    mut visitor: Option<&mut Observer<'_>>,
) -> Option<(MeasuredCache, bool)> {
    let ordered = visitor.is_some();
    let mut complete = true;
    let mut observe = |path: &Path, meta: Option<&DiskMetadata>| {
        complete &= meta.is_some();
        if let Some(callback) = &mut visitor {
            callback(path, meta);
        }
    };
    let root = DiskMetadata::from(&fs::symlink_metadata(&candidate.path).ok()?);
    observe(&candidate.path, Some(&root));
    candidate.is_symlink |= root.kind == EntryType::Symlink;
    let mut measured = MeasuredCache {
        candidate,
        root_fs: None,
        bytes: 0,
        files: 0,
        written: i64::try_from(root.modified.as_secs()).unwrap_or(i64::MAX),
        has_mount: false,
    };
    let candidate = &measured.candidate;
    if candidate.is_symlink || !root.is_dir() {
        if !candidate.is_symlink {
            observe(&candidate.path, None);
        }
        return Some((measured, complete));
    }

    let id = scan
        .as_ref()
        .and_then(|_| platform::file_identity(&candidate.path));
    measured.root_fs = root.disk.fs_id;
    let mut contents = Contents::default();
    let mut reader = DiskReader::default();
    let mut stack = vec![candidate.path.clone()];
    while let Some(dir) = stack.pop() {
        let layer = if !ordered && let Ok(layer) = reader.fold_metadata(&dir, Layer::add) {
            layer
        } else {
            ordered_layer(&mut reader, &dir, &mut observe)
        };
        measured.written = measured
            .written
            .max(i64::try_from(layer.written).unwrap_or(i64::MAX));
        measured.files += layer.count;
        contents.merge(layer.files);
        for (name, meta) in layer.children.into_iter().rev() {
            if !meta.is_dir() {
                continue;
            }
            if is_different_fs(measured.root_fs, meta.disk.fs_id) {
                measured.has_mount = true;
                continue;
            }
            contents.directories += meta.disk.disk_bytes;
            stack.push(dir.join(name));
        }
    }
    measured.bytes = contents.file_bytes();
    if complete
        && !measured.has_mount
        && !candidate.has_worktree
        && let (Some(scan), Some(id)) = (scan, id)
    {
        scan.record(&candidate.path, id, contents);
    }
    Some((measured, complete))
}

/// 量单个路径（文件、软链接或目录），跳过 `exclude_dirs` 中已另算的目录子树。
pub fn measure_path_excluding(path: &Path, exclude_dirs: &[PathBuf]) -> TreeStats {
    let Ok(root_meta) = fs::symlink_metadata(path) else {
        return TreeStats::default();
    };
    let mut stats = TreeStats::default();
    let mut seen = Contents::default();
    if !root_meta.file_type().is_dir() {
        add_file_usage(platform::file_disk_info(&root_meta), &mut seen, &mut stats);
        return stats;
    }
    let root_fs = platform::file_disk_info(&root_meta).fs_id;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if exclude_dirs.iter().any(|ex| ex == &dir) {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if exclude_dirs.iter().any(|ex| ex == &p) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_dir() {
                let entry_fs = platform::file_disk_info(&meta).fs_id;
                if is_different_fs(root_fs, entry_fs) {
                    continue;
                }
                stack.push(p);
            } else {
                add_file_usage(platform::file_disk_info(&meta), &mut seen, &mut stats);
            }
        }
    }
    stats
}

/// 量一组相对路径文件（用于 `du` 的 tracked / untracked）。
pub fn measure_rel_files(root: &Path, rels: &[String]) -> TreeStats {
    let mut stats = TreeStats::default();
    let mut seen = Contents::default();
    for rel in rels {
        let p = root.join(rel);
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            add_file_usage(platform::file_disk_info(&meta), &mut seen, &mut stats);
        }
    }
    stats
}

/// 计算工作目录最近一次被碰的时间（Unix 秒）：
/// 取目录里非缓存/非生成物文件（不含目录自身 mtime，避免清缓存抬高父目录时间）
/// 与该工作目录 git 管理目录里 `index`、`HEAD`、`logs/HEAD` 的最大修改时间。
pub fn last_touched_time(wt_path: &Path, skip_paths: &[PathBuf]) -> i64 {
    let mut latest: i64 = 0;

    if let Ok(root_meta) = fs::symlink_metadata(wt_path) {
        let root_fs = platform::file_disk_info(&root_meta).fs_id;
        let dot_git = wt_path.join(".git");
        let mut stack = vec![wt_path.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if p == dot_git || skip_paths.iter().any(|s| s == &p) {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(&p) else {
                    continue;
                };
                if meta.file_type().is_dir() {
                    let entry_fs = platform::file_disk_info(&meta).fs_id;
                    if is_different_fs(root_fs, entry_fs) {
                        continue;
                    }
                    stack.push(p);
                } else {
                    latest = latest.max(mtime_secs(&meta));
                }
            }
        }
    }

    if let Ok(dirs) = aigit_plugin_kit::git::discover_dirs(wt_path, false) {
        for rel in ["index", "HEAD", "logs/HEAD"] {
            if let Ok(meta) = fs::metadata(dirs.git_dir.join(rel)) {
                latest = latest.max(mtime_secs(&meta));
            }
        }
    }

    if latest == 0
        && let Ok(meta) = fs::symlink_metadata(wt_path)
    {
        latest = mtime_secs(&meta);
    }
    latest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::{CacheScope, CacheWhy};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "aigit-disk-measure-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn different_fs_detection_works() {
        assert!(is_different_fs(Some(1), Some(2)));
        assert!(!is_different_fs(Some(1), Some(1)));
        assert!(!is_different_fs(None, Some(2)));
        assert!(!is_different_fs(Some(1), None));
    }

    #[test]
    fn mount_check_requires_a_real_cache_directory() {
        let root = tmp_dir("mount");
        let cache = root.join("cache");
        fs::create_dir_all(cache.join("nested")).unwrap();
        fs::write(cache.join("nested/file"), b"ok").unwrap();
        assert!(!cache_has_mount(&cache).unwrap());
        assert!(cache_has_mount(&cache.join("nested/file")).is_err());
        fs::remove_dir_all(&cache).unwrap();
        assert!(cache_has_mount(&cache).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, &cache).unwrap();
            assert!(cache_has_mount(&cache).is_err());
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn measure_cache_dedups_hardlinks_and_does_not_follow_symlinks() {
        let root = tmp_dir("hl");
        let cache = root.join("cache");
        let outside = root.join("outside");
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let big = outside.join("big.bin");
        fs::write(&big, vec![b'a'; 65_536]).unwrap();

        let f1 = cache.join("a.bin");
        let f2 = cache.join("b.bin");
        fs::write(&f1, vec![b'x'; 8192]).unwrap();
        fs::hard_link(&f1, &f2).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, cache.join("link-out")).unwrap();

        let cand = CacheCandidate {
            path: cache.clone(),
            why: CacheWhy::Tag,
            scope: CacheScope::Worktree(root.clone()),
            is_symlink: false,
            has_worktree: false,
            locked: false,
            protection: None,
        };
        let m = measure_cache(cand).unwrap();
        assert!(!m.has_mount);
        #[cfg(unix)]
        {
            // a.bin 和 b.bin 是同一个硬链接，只算一次（不大于 ~16KB，远小于 outside 的 64KB）。
            let one = platform::file_disk_info(&fs::symlink_metadata(&f1).unwrap()).disk_bytes;
            assert!(m.bytes < 65_536, "should not follow symlink: {}", m.bytes);
            assert!(m.bytes <= one + 4096, "hardlink counted twice: {}", m.bytes);
            assert_eq!(m.files, 3); // a.bin, b.bin, link-out
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn totals_match_ordered_visits_across_batches_and_subdirectories() {
        let root = tmp_dir("cache-order");
        let cache = root.join("target");
        fs::create_dir_all(cache.join("nested")).unwrap();
        for i in (0..900).rev() {
            fs::write(cache.join(format!("file-{i:04}")), []).unwrap();
        }
        let shared = cache.join("nested/shared");
        fs::write(&shared, [1; 8193]).unwrap();
        fs::hard_link(&shared, cache.join("alias")).unwrap();
        fs::hard_link(&shared, cache.join("nested/alias")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("missing", cache.join("link")).unwrap();
        let time = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&shared)
            .unwrap()
            .set_modified(time)
            .unwrap();
        let candidate = CacheCandidate {
            path: cache.clone(),
            why: CacheWhy::Tag,
            scope: CacheScope::Worktree(root.clone()),
            is_symlink: false,
            has_worktree: false,
            locked: false,
            protection: None,
        };
        let mut visits = Vec::new();
        let ordered = measure_accounted(candidate.clone(), None, |path, meta| {
            assert!(meta.is_some());
            visits.push(path.strip_prefix(&cache).unwrap().to_path_buf());
        })
        .unwrap();
        assert_eq!(visits[1], Path::new("alias"));
        assert_eq!(visits[2], Path::new("file-0000"));
        assert_eq!(visits.last().unwrap(), Path::new("nested/shared"));
        let summary = measure_cache(candidate.clone()).unwrap();
        assert_eq!(summary, ordered);
        assert_eq!(summary.files, 903 + u64::from(cfg!(unix)));
        assert_eq!(summary.written, mtime_secs(&fs::metadata(shared).unwrap()));
        assert_eq!(complete_bytes(candidate.clone(), None), summary.bytes);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(complete_bytes(candidate, None), 0);
    }
}
