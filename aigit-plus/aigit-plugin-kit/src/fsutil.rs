//! 插件共用的文件基础设施：原子写、过期 `.tmp` 回收、统一文件锁、
//! 软链感知的目录比对与映射。不依赖内核。

#[path = "fsutil_lock.rs"]
mod lock;

pub use lock::{
    FileLock, lock_exclusive, lock_exclusive_checked, lock_shared_checked, probe_lock_busy,
    try_lock_dir_within, try_lock_exclusive, try_lock_exclusive_checked, try_lock_exclusive_within,
};

use crate::platform;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// 崩溃残留的 `*.tmp` 文件超过这个时间就可以清理（默认 1 小时）。
pub const STALE_TMP_AGE: Duration = Duration::from_secs(3600);

/// 与 `path` 同目录下的唯一临时文件名（`<文件名>.<pid>.<序号>.tmp`），
/// 避免固定 `.new` 名在并发写入或 Windows 无锁读者场景下相撞。
pub fn temp_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tmp".into());
    path.with_file_name(format!("{name}.{}.{seq}.tmp", std::process::id()))
}

/// 把 `tmp` 改名覆盖 `path`；在 Windows 上遇到无锁读者引起的短暂共享冲突时做短退避重试。
pub fn rename_with_retry(tmp: &Path, path: &Path) -> io::Result<()> {
    let mut delay = Duration::from_millis(5);
    for attempt in 0..6 {
        match fs::rename(tmp, path) {
            Ok(()) => return Ok(()),
            Err(e)
                if attempt < 5
                    && (platform::is_sharing_violation(&e)
                        || e.kind() == io::ErrorKind::PermissionDenied) =>
            {
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(40));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn write_atomic_with(
    path: &Path,
    bytes: &[u8],
    sync_file: bool,
    sync_parent: bool,
    create: impl FnOnce(&Path) -> io::Result<File>,
) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = temp_path(path);
    let mut file = create(&tmp)?;
    let write_res = file
        .write_all(bytes)
        .and_then(|()| if sync_file { file.sync_all() } else { Ok(()) });
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = rename_with_retry(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if sync_parent
        && let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = sync_dir(parent);
    }
    Ok(())
}

/// 对目录落盘（不支持对目录 `sync_all` 的系统上尽量而为）。
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// 原子写（普通进程 umask 权限）：在同目录建唯一 `.tmp` 文件，写完并关闭后经
/// [`rename_with_retry`] 覆盖目标文件；任何一步失败都会清理临时文件。
pub fn write_atomic(
    path: &Path,
    bytes: &[u8],
    sync_file: bool,
    sync_parent: bool,
) -> io::Result<()> {
    write_atomic_with(path, bytes, sync_file, sync_parent, |tmp| {
        OpenOptions::new().create_new(true).write(true).open(tmp)
    })
}

/// 私密原子写：在同目录建仅当前用户可读写（Unix 0600）的唯一 `.tmp` 文件，
/// 写完（按需 `sync_all`）并关闭后经 [`rename_with_retry`] 覆盖目标文件（按需
/// `sync_all` 父目录）；任何一步失败都会清理临时文件。
pub fn write_private_atomic(
    path: &Path,
    bytes: &[u8],
    sync_file: bool,
    sync_parent: bool,
) -> io::Result<()> {
    write_atomic_with(
        path,
        bytes,
        sync_file,
        sync_parent,
        platform::create_private_file,
    )
}

/// 清理 `dir` 下修改时间早于 `max_age` 的崩溃残留 `*.tmp` 文件（尽力而为）。
pub fn prune_stale_temps(dir: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let cutoff = SystemTime::now().checked_sub(max_age);
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "tmp") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let stale = match (meta.modified().ok(), cutoff) {
            (Some(modified), Some(cutoff)) => modified <= cutoff,
            _ => max_age.is_zero(),
        };
        if stale {
            let _ = fs::remove_file(path);
        }
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// 带超时的排他文件锁：每 20ms 轮询一次 `try_lock`，超时返回 `io::ErrorKind::TimedOut`。
pub fn lock_file(path: &Path, timeout: Duration) -> io::Result<File> {
    let file = open_lock_file(path)?;
    let until = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("等待文件锁超时：{}", path.display()),
                ));
            }
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// 非阻塞排他文件锁：拿得到返回 `Ok(Some(file))`，已被占返回 `Ok(None)`。
pub fn try_lock_file(path: &Path) -> io::Result<Option<File>> {
    let file = open_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// 纯词法去掉 `.` 和 `..`，不碰磁盘。
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// 两个路径是否指向同一个目录（先做词法比较，不等再 `canonicalize()` 处理软链）。
pub fn same_dir(a: &Path, b: &Path) -> bool {
    if lexical(a) == lexical(b) {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ra), Ok(rb)) => ra == rb,
        _ => false,
    }
}

/// 按目录路径查找的映射表：先按原路径 O(1) 命中（0 次系统调用）；未命中时才
/// 惰性对全表 `canonicalize()` 一次，以 O(1) 支持软链路径，避免 O(N²) 解析。
#[derive(Debug)]
pub struct DirMap<V> {
    entries: Vec<(PathBuf, V)>,
    exact: HashMap<PathBuf, usize>,
    canonical: OnceLock<HashMap<PathBuf, usize>>,
}

impl<V> Default for DirMap<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> DirMap<V> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            exact: HashMap::new(),
            canonical: OnceLock::new(),
        }
    }

    pub fn insert(&mut self, dir: impl Into<PathBuf>, value: V) {
        let path = dir.into();
        self.canonical.take();
        if let Some(&idx) = self.exact.get(&path) {
            self.entries[idx].1 = value;
        } else {
            let idx = self.entries.len();
            self.entries.push((path.clone(), value));
            self.exact.insert(path, idx);
        }
    }

    pub fn get(&self, dir: &Path) -> Option<&V> {
        if let Some(&idx) = self.exact.get(dir) {
            return Some(&self.entries[idx].1);
        }
        let real = dir.canonicalize().ok()?;
        let canon = self.canonical.get_or_init(|| {
            let mut map = HashMap::with_capacity(self.entries.len());
            for (idx, (p, _)) in self.entries.iter().enumerate() {
                if let Ok(r) = p.canonicalize() {
                    map.entry(r).or_insert(idx);
                }
            }
            map
        });
        canon.get(&real).map(|&idx| &self.entries[idx].1)
    }
}

impl<V> FromIterator<(PathBuf, V)> for DirMap<V> {
    fn from_iter<T: IntoIterator<Item = (PathBuf, V)>>(iter: T) -> Self {
        let mut map = Self::new();
        for (dir, value) in iter {
            map.insert(dir, value);
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aigit-kit-fsutil-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_private_atomic_creates_private_file_and_cleans_up_on_error() {
        let root = temp_root("atomic");
        let target = root.join("nested").join("secret.json");
        write_private_atomic(&target, b"{\"ok\":true}", true, true).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"ok\":true}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "expected 0600, got {mode:o}");
        }

        // Overwrite leaves no stale .tmp files behind.
        write_private_atomic(&target, b"{\"ok\":2}", false, false).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"ok\":2}");
        let tmps: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "tmp"))
            .collect();
        assert!(tmps.is_empty(), "leftover tmp files: {tmps:?}");

        // Rename error (target is a non-empty directory) propagates and removes its temp file.
        let blocker = root.join("blocker");
        fs::create_dir_all(blocker.join("child")).unwrap();
        assert!(write_private_atomic(&blocker, b"x", false, false).is_err());
        let root_tmps: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "tmp"))
            .collect();
        assert!(root_tmps.is_empty(), "error left tmp files: {root_tmps:?}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_atomic_writes_and_cleans_up_on_error() {
        let root = temp_root("atomic-normal");
        let target = root.join("sub").join("file.txt");
        write_atomic(&target, b"hello\n", true, true).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"hello\n");

        let blocker = root.join("dir");
        fs::create_dir_all(blocker.join("child")).unwrap();
        assert!(write_atomic(&blocker, b"x", false, false).is_err());
        let tmps: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "tmp"))
            .collect();
        assert!(tmps.is_empty(), "leftover tmp files: {tmps:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_stale_temps_removes_only_expired_tmp_files() {
        let root = temp_root("prune");
        let old_tmp = root.join("a.123.0.tmp");
        let keep_json = root.join("a.json");
        fs::write(&old_tmp, b"partial").unwrap();
        fs::write(&keep_json, b"{}").unwrap();

        prune_stale_temps(&root, Duration::from_secs(3600));
        assert!(old_tmp.exists());

        prune_stale_temps(&root, Duration::ZERO);
        assert!(!old_tmp.exists());
        assert!(keep_json.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lock_file_and_try_lock_file_enforce_mutual_exclusion() {
        let root = temp_root("lock");
        let lock_path = root.join("sub").join("state.lock");
        let guard = lock_file(&lock_path, Duration::from_secs(1)).unwrap();

        assert!(try_lock_file(&lock_path).unwrap().is_none());
        let err = lock_file(&lock_path, Duration::from_millis(60)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);

        drop(guard);
        // 并发测试线程若恰好处于 fork→exec 窗口内，O_CLOEXEC 需等到 exec 才关闭其 fd 副本；
        // 先经 lock_file 确认 drop(guard) 会释放锁，再显式 unlock 后验证 try_lock_file 返回 Some。
        let guard2 = lock_file(&lock_path, Duration::from_secs(1)).unwrap();
        guard2.unlock().unwrap();
        drop(guard2);
        let guard3 = try_lock_file(&lock_path).unwrap();
        assert!(guard3.is_some());
        drop(guard3);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dir_map_and_same_dir_match_symlinks_and_distinguish_nested_dirs() {
        let root = temp_root("dirmap");
        let real = root.join("real");
        let nested = real.join("nested");
        fs::create_dir_all(&nested).unwrap();

        assert!(same_dir(&real, &real.join(".")));
        assert!(!same_dir(&real, &nested));

        let mut map = DirMap::new();
        map.insert(&real, "main-wt");
        assert_eq!(map.get(&real), Some(&"main-wt"));
        assert_eq!(map.get(&real.join(".")), Some(&"main-wt"));
        assert_eq!(map.get(&nested), None);

        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(same_dir(&real, &link));
            assert_eq!(map.get(&link), Some(&"main-wt"));
        }

        let _ = fs::remove_dir_all(&root);
    }
}
