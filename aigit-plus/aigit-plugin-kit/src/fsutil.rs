//! 插件共用的文件基础设施：原子写、过期 `.tmp` 回收、统一文件锁、
//! 软链感知的目录比对与映射。不依赖内核。

#[path = "fsutil_lock.rs"]
mod lock;

#[path = "fsutil_repair.rs"]
mod repair;
pub use repair::preserve_incompatible;

pub use lock::{
    FileLock, common_file_lock_path, lock_exclusive, lock_exclusive_checked, lock_shared_checked,
    probe_lock_busy, try_lock_common_file_within, try_lock_dir_within, try_lock_exclusive,
    try_lock_exclusive_checked, try_lock_exclusive_checked_within, try_lock_exclusive_within,
    try_lock_existing_file, try_lock_in_existing_dir,
};

use crate::platform;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// 崩溃残留的 `*.tmp` 文件超过这个时间就可以清理（默认 1 小时）。
pub const STALE_TMP_AGE: Duration = Duration::from_secs(3600);

/// 日志原地截断的默认上限（1 MiB）与保留尾部大小（512 KiB）。
pub const DEFAULT_LOG_MAX: u64 = 1 << 20;
pub const DEFAULT_LOG_KEEP: usize = 512 * 1024;

/// 日志超过 `max_bytes` 时原地截掉前半、保留末尾至多 `keep_bytes`（按换行对齐，保持同 inode，
/// 让已打开 `O_APPEND` 的句柄继续写入而不丢最近日志）。文件不存在或读失败时静默返回。
pub fn trim_log_if_large(path: &Path, max_bytes: u64, keep_bytes: usize) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() <= max_bytes {
        return;
    }
    let Ok(mut file) = OpenOptions::new().read(true).write(true).open(path) else {
        return;
    };
    let keep = (meta.len() as usize).min(keep_bytes);
    let start = meta.len().saturating_sub(keep as u64);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut buf = Vec::with_capacity(keep);
    if file.read_to_end(&mut buf).is_err() {
        return;
    }
    let trim_idx = buf
        .iter()
        .position(|&b| b == b'\n')
        .map_or(0, |pos| pos + 1);
    let tail = &buf[trim_idx..];
    if file.set_len(0).is_ok() && file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = file.write_all(tail);
    }
}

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

/// 在 Windows 上遇到无锁读者引起的短暂共享冲突时做短退避重试；Unix 上不重试，避免
/// `PermissionDenied` 白等。
pub fn retry_on_sharing_violation<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut delay = Duration::from_millis(5);
    for attempt in 0..6 {
        match op() {
            Ok(val) => return Ok(val),
            Err(e) if attempt < 5 && platform::is_transient_fs_lock_error(&e) => {
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(40));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// 把 `tmp` 改名覆盖 `path`；在 Windows 上遇到无锁读者引起的短暂共享冲突时做短退避重试。
pub fn rename_with_retry(tmp: &Path, path: &Path) -> io::Result<()> {
    retry_on_sharing_violation(|| fs::rename(tmp, path))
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

/// 删除 `path`（不存在视为成功）；在 Windows 上遇到无锁读者引起的短暂共享冲突时做短退避重试。
pub fn remove_file_with_retry(path: &Path) -> io::Result<()> {
    retry_on_sharing_violation(|| match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    })
}

/// 纯词法去掉 `.` 和 `..`，不碰磁盘。
pub fn lexical(path: &Path) -> PathBuf {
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

/// 逐段处理 `..`：弹栈前先对当前前缀做 `canonicalize`，避免 `symlink/..` 按词法弹错父目录。
fn resolve_parent_dirs(abs: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in abs.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if let Ok(canon) = fs::canonicalize(&out) {
                    out = canon;
                }
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// 尽力规范化路径：只读（不建目录），先 `canonicalize`；遇到不存在或断连 FUSE（`ENOTCONN`）
/// 时先解析沿途符号链接再折叠 `..`，跟踪非悬空符号链接，再规范化最长现存祖先目录并拼回尾段。
pub fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut cur = resolve_parent_dirs(&abs);
    // 最多跟踪 40 跳符号链接（防环），保留悬空符号链接本身以便调用方检出。
    for _ in 0..40 {
        if let Ok(canon) = fs::canonicalize(&cur) {
            return canon;
        }
        if let Ok(lmeta) = fs::symlink_metadata(&cur)
            && lmeta.file_type().is_symlink()
            && let Ok(target) = fs::read_link(&cur)
        {
            let next = if target.is_absolute() {
                resolve_parent_dirs(&target)
            } else {
                resolve_parent_dirs(&cur.parent().unwrap_or_else(|| Path::new("")).join(target))
            };
            // 若目标只是 NotFound（悬空符号链接），停在链接本身不展开。
            if let Err(e) = fs::metadata(&next)
                && e.kind() == io::ErrorKind::NotFound
            {
                break;
            }
            cur = next;
            continue;
        }
        break;
    }
    let mut tail = Vec::new();
    let mut probe = cur.as_path();
    while let Some(name) = probe.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = probe.parent() else {
            break;
        };
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let mut out = canon_parent;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        probe = parent;
    }
    cur
}

/// 带指数退避的等待：先立刻轮询一次，未就绪时在 `timeout` 内以 `initial` 起倍增至 `max_step`
/// 退避重试；`poll` 返回 `Ok(Some(v))` 立刻成功，`Err(e)` 立刻中断传播，超时返回 `Ok(None)`。
pub fn wait_backoff<T, E>(
    timeout: Duration,
    initial: Duration,
    max_step: Duration,
    mut poll: impl FnMut() -> std::result::Result<Option<T>, E>,
) -> std::result::Result<Option<T>, E> {
    if let Some(v) = poll()? {
        return Ok(Some(v));
    }
    if timeout.is_zero() {
        return Ok(None);
    }
    let start = Instant::now();
    let mut step = initial.max(Duration::from_millis(1));
    let cap = max_step.max(step);
    loop {
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Ok(None);
        }
        let sleep_for = step.min(timeout - elapsed);
        std::thread::sleep(sleep_for);
        if let Some(v) = poll()? {
            return Ok(Some(v));
        }
        step = step.saturating_mul(2).min(cap);
    }
}

/// 目录规范键：能 `canonicalize` 就用真实路径，失败就退回 [`normalize_path`]。
/// 供 [`same_dir`] 与 [`DirMap`] 共用，保证存在与已删目录的认法一致。
pub fn dir_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| normalize_path(path))
}

/// 两个路径是否指向同一个目录：原路径相等直接命中（零系统调用），否则比较 [`dir_key`]。
pub fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || dir_key(a) == dir_key(b)
}

/// 按目录路径查找的映射表：原路径命中零系统调用（`exact`）；未命中时按 [`dir_key`] 查。
/// 插入时按 [`dir_key`] 归并，软链路径与真实路径登记到同一槽位，后登记的覆盖先登记的。
#[derive(Debug)]
pub struct DirMap<V> {
    entries: Vec<V>,
    exact: HashMap<PathBuf, usize>,
    by_key: HashMap<PathBuf, usize>,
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
            by_key: HashMap::new(),
        }
    }

    pub fn insert(&mut self, dir: impl Into<PathBuf>, value: V) {
        let path = dir.into();
        let key = dir_key(&path);
        if let Some(&idx) = self.by_key.get(&key) {
            self.entries[idx] = value;
            self.exact.insert(path, idx);
        } else {
            let idx = self.entries.len();
            self.entries.push(value);
            self.by_key.insert(key, idx);
            self.exact.insert(path, idx);
        }
    }

    pub fn get(&self, dir: &Path) -> Option<&V> {
        if let Some(&idx) = self.exact.get(dir) {
            return Some(&self.entries[idx]);
        }
        let key = dir_key(dir);
        self.by_key.get(&key).map(|&idx| &self.entries[idx])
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

    #[test]
    fn normalize_path_cleans_nonexistent_and_preserves_dangling_symlink() {
        let root = temp_root("norm");
        let real = root.join("real");
        fs::create_dir_all(&real).unwrap();
        let real_canon = real.canonicalize().unwrap();

        assert_eq!(
            normalize_path(&real.join("..").join("real").join("missing").join("sub")),
            real_canon.join("missing").join("sub")
        );
        // Never creates missing directories on disk.
        assert!(!real.join("missing").exists());

        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(
                normalize_path(&link.join("child")),
                real_canon.join("child")
            );

            let dangling = root.join("dangling");
            std::os::unix::fs::symlink(root.join("nowhere"), &dangling).unwrap();
            let got = normalize_path(&dangling);
            assert_eq!(got, root.canonicalize().unwrap().join("dangling"));
            assert!(fs::symlink_metadata(&got).unwrap().file_type().is_symlink());
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wait_backoff_returns_immediately_propagates_err_and_times_out() {
        let mut calls = 0u32;
        let ok: std::result::Result<Option<u32>, &str> = wait_backoff(
            Duration::from_millis(200),
            Duration::from_millis(2),
            Duration::from_millis(20),
            || {
                calls += 1;
                Ok((calls >= 3).then_some(calls))
            },
        );
        assert_eq!(ok, Ok(Some(3)));

        let err: std::result::Result<Option<u32>, &str> = wait_backoff(
            Duration::from_millis(200),
            Duration::from_millis(2),
            Duration::from_millis(20),
            || Err("stop"),
        );
        assert_eq!(err, Err("stop"));

        let timed: std::result::Result<Option<u32>, &str> = wait_backoff(
            Duration::from_millis(25),
            Duration::from_millis(5),
            Duration::from_millis(15),
            || Ok(None),
        );
        assert_eq!(timed, Ok(None));
    }

    #[test]
    fn trim_log_if_large_truncates_in_place_preserving_tail_and_inode() {
        let root = temp_root("trim-log");
        let path = root.join("daemon.log");
        let line = "entry line 0123456789abcdef\n";
        let content: String = (0..120).map(|i| format!("{i:04} {line}")).collect();
        fs::write(&path, &content).unwrap();
        let before_id = platform::file_identity(&path);

        trim_log_if_large(&path, 2048, 1024);
        let after = fs::read_to_string(&path).unwrap();
        assert!(
            after.len() <= 1024 && after.len() > 512,
            "len={}",
            after.len()
        );
        assert!(after.ends_with(&format!("0119 {line}")));
        assert_eq!(platform::file_identity(&path), before_id);
        let _ = fs::remove_dir_all(&root);
    }
}
