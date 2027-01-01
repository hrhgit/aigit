//! 统一文件锁原语：带显式 `unlock()` 的守卫、防 `unlink` 锁分裂的共享/排他锁，以及无写盘副作用的只读探测。
//!
//! 所有守卫在 `Drop` 时先显式 `unlock()` 再关句柄：Unix 的 `flock` 绑在打开文件描述上，
//! 若同进程别的线程正在 `fork` 子进程，子进程在 `execve` 之前短暂继承了一份 fd；
//! 只 `close` 不会放锁，显式 `unlock()` 直接解开打开文件描述上的锁。

use crate::platform;
use std::fs::{self, File, FileTimes, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// 持有的文件锁（排他或共享）。`Drop` 时显式 `unlock()`。
#[derive(Debug)]
pub struct FileLock {
    file: File,
    created: bool,
}

impl FileLock {
    #[cfg(target_os = "linux")]
    pub(crate) fn from_locked(file: File, created: bool) -> Self {
        Self { file, created }
    }

    /// 底层打开的锁文件句柄。
    pub fn file(&self) -> &File {
        &self.file
    }

    /// 这次加锁是否刚新建了这个锁文件（供宽限期判断区分“本来就有”和“刚建出来”）。
    pub fn was_created(&self) -> bool {
        self.created
    }

    /// 把锁文件的修改时间刷到当前时刻。
    pub fn touch(&self) -> io::Result<()> {
        self.set_modified(SystemTime::now())
    }

    /// 设置锁文件的修改时间。
    pub fn set_modified(&self, time: SystemTime) -> io::Result<()> {
        self.file.set_times(FileTimes::new().set_modified(time))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn ensure_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// 拒绝符号链接地打开或新建锁文件，返回 `(句柄, 是否本次新建)`。
fn open_nofollow(path: &Path, create_parent: bool) -> io::Result<(File, bool)> {
    if create_parent {
        ensure_parent(path)?;
    }
    let mut retries = 0u32;
    loop {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("锁路径不能是符号链接：{}", path.display()),
                    ));
                }
                match OpenOptions::new().read(true).write(true).open(path) {
                    Ok(file) => return Ok((file, false)),
                    Err(e) if e.kind() == io::ErrorKind::NotFound && retries < 32 => {
                        retries += 1;
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(path)
                {
                    Ok(file) => return Ok((file, true)),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && retries < 32 => {
                        retries += 1;
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// 阻塞拿排他锁，返回自动显式 `unlock()` 的 [`FileLock`]。
pub fn lock_exclusive(path: &Path) -> io::Result<FileLock> {
    let (file, created) = open_nofollow(path, true)?;
    verify_not_symlink_after_open(path)?;
    file.lock()?;
    Ok(FileLock { file, created })
}

/// 非阻塞拿排他锁：拿到返回 `Ok(Some(FileLock))`，已被占返回 `Ok(None)`。
pub fn try_lock_exclusive(path: &Path) -> io::Result<Option<FileLock>> {
    let (file, created) = open_nofollow(path, true)?;
    verify_not_symlink_after_open(path)?;
    try_exclusive(file, created)
}

fn try_exclusive(file: File, created: bool) -> io::Result<Option<FileLock>> {
    match file.try_lock() {
        Ok(()) => Ok(Some(FileLock { file, created })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

fn verify_not_symlink_after_open(path: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("锁路径不能是符号链接：{}", path.display()),
        ));
    }
    Ok(())
}

/// 在 `timeout` 内反复尝试拿排他锁；仍被占返回 `Ok(None)`（`timeout` 为 0 时只试一次）。
pub fn try_lock_exclusive_within(path: &Path, timeout: Duration) -> io::Result<Option<FileLock>> {
    let start = Instant::now();
    loop {
        if let Some(lock) = try_lock_exclusive(path)? {
            return Ok(Some(lock));
        }
        if start.elapsed() >= timeout {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 在 `timeout` 内对已有目录尝试拿排他锁。
pub fn try_lock_dir_within(dir: &Path, timeout: Duration) -> io::Result<Option<FileLock>> {
    let start = Instant::now();
    loop {
        let file = OpenOptions::new().read(true).open(dir)?;
        match file.try_lock() {
            Ok(()) => {
                return Ok(Some(FileLock {
                    file,
                    created: false,
                }));
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
        if start.elapsed() >= timeout {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 阻塞拿共享锁并核对句柄与路径仍是同一个 inode（防并发删除锁文件导致的锁分裂）。
pub fn lock_shared_checked(path: &Path) -> io::Result<FileLock> {
    let mut backoff = Duration::from_millis(1);
    loop {
        let (file, created) = open_nofollow(path, true)?;
        file.lock_shared()?;
        if platform::same_inode(&file, path)? {
            return Ok(FileLock { file, created });
        }
        let _ = file.unlock();
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_millis(10));
    }
}

/// 阻塞拿排他锁并核对句柄与路径仍是同一个 inode（防并发清理刚建出的锁文件造成假冲突或锁分裂）。
pub fn lock_exclusive_checked(path: &Path) -> io::Result<FileLock> {
    let mut backoff = Duration::from_millis(1);
    loop {
        let (file, created) = open_nofollow(path, true)?;
        file.lock()?;
        if platform::same_inode(&file, path)? {
            return Ok(FileLock { file, created });
        }
        let _ = file.unlock();
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_millis(10));
    }
}

/// 非阻塞拿排他锁并核对 inode；别人正持共享锁或排他锁时返回 `Ok(None)`。
pub fn try_lock_exclusive_checked(path: &Path) -> io::Result<Option<FileLock>> {
    try_lock_checked(path, true)
}

/// 同 `try_lock_exclusive_checked`，但只在现有目录里创建锁文件，不复活已删除的目录。
pub fn try_lock_in_existing_dir(path: &Path) -> io::Result<Option<FileLock>> {
    try_lock_checked(path, false)
}

/// 只接手已经发布的普通文件，不新建、不等待。占用中返回 None，
/// 路径消失或换成另一份文件时返回错误，调用方须重新核对资源。
pub fn try_lock_existing_file(path: &Path) -> io::Result<Option<FileLock>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "锁路径不是普通文件",
        ));
    }
    let Some(lock) = try_exclusive(File::open(path)?, false)? else {
        return Ok(None);
    };
    if !platform::same_inode(lock.file(), path)? {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "锁文件已被替换"));
    }
    Ok(Some(lock))
}

fn try_lock_checked(path: &Path, create_parent: bool) -> io::Result<Option<FileLock>> {
    let mut backoff = Duration::from_millis(1);
    loop {
        let (file, created) = open_nofollow(path, create_parent)?;
        let Some(lock) = try_exclusive(file, created)? else {
            return Ok(None);
        };
        if platform::same_inode(lock.file(), path)? {
            return Ok(Some(lock));
        }
        drop(lock);
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_millis(10));
    }
}

/// 在 `timeout` 内反复尝试拿排他锁并核对 inode（防并发删锁文件导致的锁分裂）；
/// 超时仍被占返回 `Ok(None)`（`timeout` 为 0 时只试一次）。
pub fn try_lock_exclusive_checked_within(
    path: &Path,
    timeout: Duration,
) -> io::Result<Option<FileLock>> {
    let start = Instant::now();
    loop {
        if let Some(lock) = try_lock_exclusive_checked(path)? {
            return Ok(Some(lock));
        }
        if start.elapsed() >= timeout {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 根据 Git 公共目录与目标相对路径（如 `info/exclude`）推导出跨工作树、跨语言共用的锁路径：
/// `<规范化 common_dir>/aigit-<相对路径以 '-' 连接>.lock`（例如 `<common_dir>/aigit-info-exclude.lock`）。
///
/// 锁文件放在 `<common_dir>/` 下而不是目标子目录内，避免与 Git 自身的 `*.lock` 存在性锁混用，
/// 也不必在加锁前创建或穿越目标子目录（如 `info/`）。
pub fn common_file_lock_path(common_dir: &Path, rel_path: &str) -> io::Result<PathBuf> {
    if rel_path.is_empty()
        || rel_path.starts_with(['/', '\\'])
        || rel_path.ends_with(['/', '\\'])
        || rel_path.contains('\0')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("共享文件相对路径无效：{rel_path:?}"),
        ));
    }
    let mut parts = Vec::new();
    for seg in rel_path.split(['/', '\\']) {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.contains(':')
            || seg.chars().any(char::is_control)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("共享文件相对路径包含非法段：{rel_path:?}"),
            ));
        }
        parts.push(seg);
    }
    let base = super::dir_key(common_dir);
    Ok(base.join(format!("aigit-{}.lock", parts.join("-"))))
}

/// 在 `timeout` 内对 Git 公共目录内共享文件（如 `info/exclude`）对应的统一锁路径取排他锁并核对 inode。
pub fn try_lock_common_file_within(
    common_dir: &Path,
    rel_path: &str,
    timeout: Duration,
) -> io::Result<Option<FileLock>> {
    let path = common_file_lock_path(common_dir, rel_path)?;
    try_lock_exclusive_checked_within(&path, timeout)
}

/// 不建文件、不改修改时间地探测 `path` 当前是否正被锁住（给 `--dry-run` 用）。
/// 文件不存在时返回 `Ok(false)`。
pub fn probe_lock_busy(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("锁路径不能是符号链接：{}", path.display()),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    }
    let file = match platform::open_for_lock_probe(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aigit-kit-lock-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn locking_an_existing_directory_cannot_recreate_it() {
        let dir = temp_dir("existing");
        let path = dir.join("worker.lock");
        let guard = try_lock_in_existing_dir(&path).unwrap().unwrap();
        assert!(guard.was_created());
        assert!(try_lock_exclusive_checked(&path).unwrap().is_none());
        drop(guard);
        fs::remove_dir_all(&dir).unwrap();
        let error = try_lock_in_existing_dir(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!dir.exists());
    }

    #[test]
    fn file_lock_drop_unlocks_even_with_cloned_fd() {
        let dir = temp_dir("cloned");
        let path = dir.join("state.lock");
        let lock = try_lock_exclusive(&path).unwrap().unwrap();
        assert!(lock.was_created());
        let cloned = lock.file().try_clone().unwrap();
        assert!(try_lock_exclusive(&path).unwrap().is_none());

        drop(lock);
        let second = try_lock_exclusive(&path).unwrap().unwrap();
        assert!(!second.was_created());
        drop(second);
        drop(cloned);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn checked_shared_and_exclusive_locks_coordinate_and_probe_is_readonly() {
        let dir = temp_dir("checked");
        let path = dir.join("locks").join("abc.lock");

        // 不存在的锁文件探测为不忙且不会建文件。
        assert!(!probe_lock_busy(&path).unwrap());
        assert_eq!(
            try_lock_existing_file(&path).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!path.exists());

        let sh1 = lock_shared_checked(&path).unwrap();
        assert!(sh1.was_created());
        assert!(try_lock_existing_file(&path).unwrap().is_none());
        let sh2 = lock_shared_checked(&path).unwrap();
        assert!(!sh2.was_created());
        assert!(try_lock_exclusive_checked(&path).unwrap().is_none());
        assert!(probe_lock_busy(&path).unwrap());

        drop(sh1);
        assert!(probe_lock_busy(&path).unwrap());
        drop(sh2);
        assert!(!probe_lock_busy(&path).unwrap());

        let existing = try_lock_existing_file(&path).unwrap().unwrap();
        assert!(!existing.was_created());
        assert!(try_lock_exclusive_checked(&path).unwrap().is_none());
        drop(existing);
        let ex = try_lock_exclusive_checked(&path).unwrap().unwrap();
        assert!(!ex.was_created());
        assert!(probe_lock_busy(&path).unwrap());
        // 持排他锁时删锁文件，放锁后再次拿排他锁应识别为新建。
        fs::remove_file(&path).unwrap();
        drop(ex);

        let ex2 = lock_exclusive_checked(&path).unwrap();
        assert!(ex2.was_created());
        assert!(try_lock_exclusive_checked(&path).unwrap().is_none());
        assert!(
            try_lock_exclusive_checked_within(&path, Duration::from_millis(30))
                .unwrap()
                .is_none()
        );
        drop(ex2);
        let ex3 = try_lock_exclusive_checked_within(&path, Duration::from_millis(50))
            .unwrap()
            .unwrap();
        drop(ex3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn lock_rejects_symlinks() {
        let dir = temp_dir("symlink");
        let real = dir.join("real");
        fs::write(&real, b"").unwrap();
        let link = dir.join("evil.lock");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(lock_exclusive(&link).is_err());
        assert!(lock_exclusive_checked(&link).is_err());
        assert!(lock_shared_checked(&link).is_err());
        assert!(try_lock_exclusive_checked(&link).is_err());
        assert!(probe_lock_busy(&link).is_err());
        assert!(try_lock_existing_file(&link).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn common_file_lock_path_is_canonical_and_rejects_invalid_rel_paths() {
        let dir = temp_dir("common-file-lock");
        let common = dir.join("repo.git");
        fs::create_dir_all(&common).unwrap();
        let expected = common
            .canonicalize()
            .unwrap()
            .join("aigit-info-exclude.lock");

        assert_eq!(
            common_file_lock_path(&common, "info/exclude").unwrap(),
            expected
        );
        assert_eq!(
            common_file_lock_path(&common.join("."), "info\\exclude").unwrap(),
            expected
        );
        for bad in [
            "",
            "/info/exclude",
            "info/",
            "../exclude",
            "info/.",
            "info//exclude",
            "a\0b",
        ] {
            assert!(
                common_file_lock_path(&common, bad).is_err(),
                "expected err for {bad:?}"
            );
        }

        let guard = try_lock_common_file_within(&common, "info/exclude", Duration::ZERO)
            .unwrap()
            .unwrap();
        #[cfg(unix)]
        {
            let link = dir.join("common-link");
            std::os::unix::fs::symlink(&common, &link).unwrap();
            assert_eq!(
                common_file_lock_path(&link, "info/exclude").unwrap(),
                expected
            );
            assert!(
                try_lock_common_file_within(&link, "info/exclude", Duration::from_millis(20))
                    .unwrap()
                    .is_none()
            );
        }
        drop(guard);
        assert!(
            try_lock_common_file_within(&common, "info/exclude", Duration::ZERO)
                .unwrap()
                .is_some()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
