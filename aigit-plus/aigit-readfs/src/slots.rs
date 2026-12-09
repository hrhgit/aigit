//! 挂载点放在哪、谁在用、哪些是被杀掉的进程留下的。和系统无关，真正卸载交给 `imp`。
//!
//! 挂载点在一个每个用户一份的目录下，名字由原目录定：`<目录名>-<路径的哈希>-<号>`。
//! 同一个目录每次挂到同一个地方，构建工具记的绝对路径就不会每次都变（cargo 不会因为
//! 路径变了就重编，编进程序里的 `CARGO_MANIFEST_DIR` 却会指到上次的挂载点）；同一个目录
//! 同时挂几次，号往上加。
//!
//! 每个挂载点旁边有一个 `.lock` 文件，挂着的进程一直锁着它。进程不管怎么死的，锁都由
//! 系统放掉：拿得到锁、却还挂着的，就是残留，卸掉再用。

use crate::{Error, Result, imp};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 同一个目录最多同时挂几次。
const MAX_SLOTS: u32 = 64;

/// 持有的排他文件锁。丢掉前显式 `unlock()`：
///
/// Linux 的 `flock` 绑在打开文件描述上。如果同进程别的线程正在 `fork` 子进程，子进程在
/// `execve` 之前短暂继承了一份文件描述符；只 `close` 不会放锁，而显式 `unlock()` 直接
/// 解开该打开文件描述的锁，不会被未完成 `execve` 的子进程拖住。
#[derive(Debug)]
pub struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// 持有的共享文件锁（用于保护正在被挂载、换下层或硬链接读取的下层目录不被清理）。
#[derive(Debug)]
pub struct SharedLock(File);

impl SharedLock {
    /// 更新锁文件的修改时间，表示这份下层刚刚被用过（宽限期从此刻起算）。
    pub fn touch(&self) {
        let times = std::fs::FileTimes::new().set_modified(std::time::SystemTime::now());
        let _ = self.0.set_times(times);
    }
}

impl Drop for SharedLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// 拿共享锁并核对打开的句柄和路径仍是同一个 inode（防止 `prune` 删旧锁文件造成的锁分裂）。
pub fn lock_shared_checked(path: &Path) -> Result<SharedLock> {
    loop {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| io_error(path, e))?;
        file.lock_shared().map_err(|e| io_error(path, e))?;
        if imp::same_inode(&file, path).map_err(|e| io_error(path, e))? {
            return Ok(SharedLock(file));
        }
        let _ = file.unlock();
    }
}

/// 非阻塞抢排他锁并核对 inode；别人正持共享锁或排他锁时返回 `Ok(None)`。
pub fn try_lock_exclusive_checked(path: &Path) -> Result<Option<Lock>> {
    loop {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| io_error(path, e))?;
        match file.try_lock() {
            Ok(()) => {
                if imp::same_inode(&file, path).map_err(|e| io_error(path, e))? {
                    return Ok(Some(Lock(file)));
                }
                let _ = file.unlock();
            }
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(io_error(path, e)),
        }
    }
}

/// 对已有目录非阻塞抢排他锁（用于识别正在构建中的 `.tmp-*` 目录）。
pub fn try_lock_dir(dir: &Path) -> Result<Option<Lock>> {
    let file = OpenOptions::new()
        .read(true)
        .open(dir)
        .map_err(|e| io_error(dir, e))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lock(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(io_error(dir, e)),
    }
}

/// 占住的一个挂载点。锁跟着它走，丢掉就放开（指定挂载点不旁建 `.lock`，由层锁和内核挂载表护着）。
#[derive(Debug)]
pub struct Slot {
    pub mountpoint: PathBuf,
    _lock: Option<Lock>,
}

/// `mountpoint` 是不是由 `aigit-readfs` 管理的 `$TMPDIR/aigit-readfs-<uid>/` 槽位目录里的挂载点。
pub fn is_slot_mountpoint(mountpoint: &Path) -> bool {
    mountpoint
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .and_then(|name| name.strip_prefix("aigit-readfs-"))
        .is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()))
}

/// 给 `source`（已经是绝对路径）找一个挂载点并占住；上次没卸掉的先卸掉。
pub fn claim(base: &Path, source: &Path) -> Result<Slot> {
    claim_within(base, source, Duration::ZERO)
}

/// 同 [`claim`]，但第一个挂载点被锁着时先等一会儿（见 [`try_lock_within`]）：写时复制的层
/// 同时只挂一次，第一个挂载点只是被短暂占着，不该换到别的号、换了挂载点的路径。
pub fn claim_within(base: &Path, source: &Path, patience: Duration) -> Result<Slot> {
    if base.starts_with(source) {
        return Err(Error::new(
            "mount",
            format!(
                "挂载点所在的目录 {} 在要挂的目录 {} 里面，会自己挂自己",
                base.display(),
                source.display()
            ),
        ));
    }
    let stem = format!("{}-{:016x}", name_of(source), fnv(source));
    for n in 0..MAX_SLOTS {
        let mountpoint = base.join(format!("{stem}-{n}"));
        let wait = if n == 0 { patience } else { Duration::ZERO };
        let Some(lock) = try_claim_slot(&mountpoint, wait)? else {
            continue;
        };
        return Ok(Slot {
            mountpoint,
            _lock: Some(lock),
        });
    }
    Err(Error::new(
        "busy",
        format!("{} 已经同时挂了 {MAX_SLOTS} 次", source.display()),
    ))
}

/// `source` 第一次挂时的挂载点（写时复制的层同时只挂一次，挂的就是它）。
pub fn first_mountpoint(base: &Path, source: &Path) -> PathBuf {
    base.join(format!("{}-{:016x}-0", name_of(source), fnv(source)))
}

/// 挂着写时复制层 `layer` 的进程收命令的地方（换下层，见 `docs/plus/cow/`）。
/// 只用编号、不用名字：套接字的路径有长度上限。
pub fn control_path(base: &Path, layer: &Path) -> PathBuf {
    base.join(format!("{:016x}.ctl", fnv(layer)))
}

/// 尝试占住单个槽位：先等该槽位可能正在进行的 `clean_stale` 结束（`.clean.lock`），
/// 再抢 `.lock`，避免把“别的进程正在帮着清残留”误判成“活挂载占着槽位”而顺延到 `-1`。
fn try_claim_slot(mountpoint: &Path, patience: Duration) -> Result<Option<Lock>> {
    let slot_lock = lock_path(mountpoint);
    let clean_lock = clean_lock_path(mountpoint);
    let start = Instant::now();
    loop {
        let _clean = lock_blocking(&clean_lock)?;
        if let Some(file) = try_lock(&slot_lock)? {
            let lock = Lock(file);
            if imp::is_mounted(mountpoint)? {
                imp::force_unmount(mountpoint)?;
            }
            std::fs::create_dir_all(mountpoint).map_err(|e| io_error(mountpoint, e))?;
            return Ok(Some(lock));
        }
        drop(_clean);
        if start.elapsed() >= patience {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 挂到指定路径（或层目录之前记着的挂载点）。返回挂载点槽位和挂载瞬间护住并发的目录锁
/// （调完 `imp::mount` 就该放掉，不留着挡卸载）。
pub fn claim_explicit(
    mountpoint: &Path,
    lower: &Path,
    layer: &Path,
    patience: Duration,
) -> Result<(Slot, Option<Lock>)> {
    let mp = prepare_mountpoint_path(mountpoint)?;
    if is_slot_mountpoint(&mp) && lock_path(&mp).exists() {
        let Some(slot_lock) = try_claim_slot(&mp, patience)? else {
            return Err(Error::new(
                "busy",
                format!("挂载点 {} 已经挂着了", mp.display()),
            ));
        };
        let mp = std::fs::canonicalize(&mp).map_err(|e| io_error(&mp, e))?;
        check_not_nested(&mp, lower, layer)?;
        return Ok((
            Slot {
                mountpoint: mp,
                _lock: Some(slot_lock),
            },
            None,
        ));
    }
    if imp::is_mounted(&mp)? {
        if imp::is_dead_readfs_mount(&mp)? {
            imp::force_unmount(&mp)?;
        } else {
            return Err(Error::new(
                "busy",
                format!("挂载点 {} 已经挂着了", mp.display()),
            ));
        }
    }
    if mp.exists() && !mp.is_dir() {
        return Err(Error::new("io", format!("{} 不是目录", mp.display())));
    }
    std::fs::create_dir_all(&mp).map_err(|e| io_error(&mp, e))?;
    let mp = std::fs::canonicalize(&mp).map_err(|e| io_error(&mp, e))?;
    if imp::is_mounted(&mp)? {
        if imp::is_dead_readfs_mount(&mp)? {
            imp::force_unmount(&mp)?;
        } else {
            return Err(Error::new(
                "busy",
                format!("挂载点 {} 已经挂着了", mp.display()),
            ));
        }
    }
    check_not_nested(&mp, lower, layer)?;
    let dir_lock = try_lock_dir_within(&mp, patience)?.ok_or_else(|| {
        Error::new(
            "busy",
            format!("挂载点 {} 正在被另一个挂载占用", mp.display()),
        )
    })?;
    if imp::is_mounted(&mp)? {
        return Err(Error::new(
            "busy",
            format!("挂载点 {} 已经挂着了", mp.display()),
        ));
    }
    if std::fs::read_dir(&mp)
        .map_err(|e| io_error(&mp, e))?
        .next()
        .is_some()
    {
        return Err(Error::new(
            "busy",
            format!(
                "挂载点 {} 不是空的：请换一个空目录，或先清理再挂",
                mp.display()
            ),
        ));
    }
    Ok((
        Slot {
            mountpoint: mp,
            _lock: None,
        },
        Some(dir_lock),
    ))
}

/// 规范化可能正挂着断连 FUSE（`ENOTCONN`）的挂载点路径：先规范化上级目录，不直接 `stat` 末段。
pub fn prepare_mountpoint_path(mountpoint: &Path) -> Result<PathBuf> {
    let abs = std::path::absolute(mountpoint).map_err(|e| io_error(mountpoint, e))?;
    let Some(parent) = abs.parent() else {
        return Err(Error::new("mount", "不能挂到文件系统根目录"));
    };
    let Some(name) = abs.file_name() else {
        return Err(Error::new(
            "mount",
            format!("挂载点路径 {} 无效", mountpoint.display()),
        ));
    };
    std::fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
    let parent = std::fs::canonicalize(parent).map_err(|e| io_error(parent, e))?;
    Ok(parent.join(name))
}

fn check_not_nested(mp: &Path, lower: &Path, layer: &Path) -> Result<()> {
    if mp.starts_with(lower) || lower.starts_with(mp) {
        return Err(Error::new(
            "mount",
            format!(
                "挂载点 {} 和下层 {} 套在一起了",
                mp.display(),
                lower.display()
            ),
        ));
    }
    if mp.starts_with(layer) || layer.starts_with(mp) {
        return Err(Error::new(
            "mount",
            format!(
                "挂载点 {} 和层目录 {} 套在一起了",
                mp.display(),
                layer.display()
            ),
        ));
    }
    Ok(())
}

/// 卸掉指定挂载点上的残留挂载；活着的或没挂着返回 `false`。
pub fn clean_stale_at(mountpoint: &Path) -> Result<bool> {
    let abs = std::path::absolute(mountpoint).map_err(|e| io_error(mountpoint, e))?;
    let mp = match (abs.parent(), abs.file_name()) {
        (Some(parent), Some(name)) if parent.exists() => std::fs::canonicalize(parent)
            .map(|p| p.join(name))
            .unwrap_or(abs),
        _ => abs,
    };
    let mp = if !imp::is_mounted(&mp)? {
        match std::fs::canonicalize(&mp) {
            Ok(canon) if imp::is_mounted(&canon)? => canon,
            _ => return Ok(false),
        }
    } else {
        mp
    };
    if is_slot_mountpoint(&mp) && lock_path(&mp).exists() {
        let clean = lock_blocking(&clean_lock_path(&mp))?;
        let mut removed = false;
        if let Some(slot_lock) = try_lock_within(&lock_path(&mp), Duration::ZERO)? {
            if imp::is_mounted(&mp)? {
                imp::force_unmount(&mp)?;
                removed = true;
            }
            drop(slot_lock);
        }
        drop(clean);
        return Ok(removed);
    }
    if imp::is_dead_readfs_mount(&mp)? {
        imp::force_unmount(&mp)?;
        return Ok(true);
    }
    Ok(false)
}

/// 卸掉 `base` 下以及所有挂在指定路径上的断连残留挂载点，供 `aigit-readfs clean` 用。
pub fn clean_stale_all(base: &Path) -> Result<Vec<PathBuf>> {
    let mut cleaned = clean_stale(base)?;
    for mp in imp::dead_explicit_mounts()? {
        imp::force_unmount(&mp)?;
        cleaned.push(mp);
    }
    cleaned.sort();
    cleaned.dedup();
    Ok(cleaned)
}

fn try_lock_dir_within(dir: &Path, patience: Duration) -> Result<Option<Lock>> {
    let start = Instant::now();
    loop {
        let file = OpenOptions::new()
            .read(true)
            .open(dir)
            .map_err(|e| io_error(dir, e))?;
        match file.try_lock() {
            Ok(()) => return Ok(Some(Lock(file))),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(io_error(dir, e)),
        }
        if start.elapsed() >= patience {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 卸掉 `base` 下所有没人在用却还挂着的挂载点，返回卸了哪些。
///
/// 单次读 `/proc/self/mountinfo` 筛出位于 `base` 下的挂载点，再只对它们检锁，
/// 避免对着永不删除的历史 `.lock` 逐个重读 `mountinfo`。
/// 清理前先持 `.clean.lock` 再抢 `.lock`（先放 `.lock` 再放 `.clean.lock`），
/// 保证并发的 `clean` 不会在卸载未完成时提前返回，并发的 `claim` 也不会误跳过 `-0`。
pub fn clean_stale(base: &Path) -> Result<Vec<PathBuf>> {
    let mounted = imp::mounted_under(base)?;
    let mut cleaned = Vec::new();
    for mountpoint in mounted {
        let lock = lock_path(&mountpoint);
        if !lock.exists() {
            continue;
        }
        let clean = lock_blocking(&clean_lock_path(&mountpoint))?;
        if let Some(slot_lock) = try_lock_within(&lock, Duration::ZERO)? {
            if imp::is_mounted(&mountpoint)? {
                imp::force_unmount(&mountpoint)?;
                cleaned.push(mountpoint);
            }
            // 先释放槽位锁再释放清理锁：唤醒的 `claim` 立刻能拿到同一个槽位。
            drop(slot_lock);
        }
        drop(clean);
    }
    Ok(cleaned)
}

fn lock_path(mountpoint: &Path) -> PathBuf {
    let mut name = mountpoint.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

fn clean_lock_path(mountpoint: &Path) -> PathBuf {
    let mut name = mountpoint.as_os_str().to_owned();
    name.push(".clean.lock");
    PathBuf::from(name)
}

fn lock_blocking(path: &Path) -> Result<Lock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    file.lock().map_err(|e| io_error(path, e))?;
    Ok(Lock(file))
}

/// 锁上就返回守卫；别人锁着，等到 `patience` 还锁着，返回 `None`。
///
/// 除丢掉守卫时显式 `unlock()` 外，这里还保留短暂等待以兜底进程被强杀或并发卸载的间隙。
pub fn try_lock_within(path: &Path, patience: Duration) -> Result<Option<Lock>> {
    let start = Instant::now();
    loop {
        if let Some(file) = try_lock(path)? {
            return Ok(Some(Lock(file)));
        }
        if start.elapsed() >= patience {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 锁上就返回文件；别人锁着返回 `None`。
pub fn try_lock(path: &Path) -> Result<Option<File>> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(io_error(path, e)),
    }
}

/// 目录名里只留字母、数字和 `-_.`，给人认得出是哪个目录。
fn name_of(source: &Path) -> String {
    let name: String = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".into())
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    name
}

/// FNV-1a：稳定、不依赖别的包，够用来分开不同的目录。
fn fnv(path: &Path) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.as_os_str().as_encoded_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn io_error(path: &Path, e: std::io::Error) -> Error {
    Error::new("io", format!("{}：{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_stable_and_tidy() {
        assert_eq!(name_of(Path::new("/a/my dir!")), "my_dir_");
        assert_eq!(fnv(Path::new("/a/b")), fnv(Path::new("/a/b")));
        assert_ne!(fnv(Path::new("/a/b")), fnv(Path::new("/a/c")));
        assert_eq!(lock_path(Path::new("/t/x-1")), PathBuf::from("/t/x-1.lock"));
        assert_eq!(
            clean_lock_path(Path::new("/t/x-1")),
            PathBuf::from("/t/x-1.clean.lock")
        );
        assert!(is_slot_mountpoint(Path::new("/tmp/aigit-readfs-1000/x-0")));
        assert!(!is_slot_mountpoint(Path::new(
            "/tmp/aigit-readfs-test-1/wt"
        )));
        assert!(!is_slot_mountpoint(Path::new("/home/user/wt/w1")));
    }

    #[test]
    fn claim_waits_for_active_clean_instead_of_skipping_to_slot_one() {
        let dir =
            std::env::temp_dir().join(format!("aigit-readfs-clean-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let base = dir.join("base");
        let src = dir.join("src");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&src).unwrap();

        let stem = format!("{}-{:016x}", name_of(&src), fnv(&src));
        let mp0 = base.join(format!("{stem}-0"));
        let clean = lock_blocking(&clean_lock_path(&mp0)).unwrap();
        let slot = Lock(try_lock(&lock_path(&mp0)).unwrap().unwrap());

        let base_t = base.clone();
        let src_t = src.clone();
        let handle = std::thread::spawn(move || claim(&base_t, &src_t).unwrap());

        // 模拟 `clean_stale` 正在跑 `fusermount3 -u -z`，随后按规定先放槽位锁再放清理锁。
        std::thread::sleep(Duration::from_millis(60));
        drop(slot);
        drop(clean);

        let claimed = handle.join().unwrap();
        assert_eq!(claimed.mountpoint, mp0, "并发清理结束后应复用 -0 槽位");

        // 活挂载只持 `.lock` 不持 `.clean.lock`，并发再挂应立刻拿到 `-1`。
        let second = claim(&base, &src).unwrap();
        assert_eq!(second.mountpoint, base.join(format!("{stem}-1")));
        drop(second);
        drop(claimed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_drop_releases_even_when_fd_is_cloned() {
        let dir = std::env::temp_dir().join(format!("aigit-readfs-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("layer.lock");

        let lock = try_lock_within(&path, Duration::ZERO).unwrap().unwrap();
        // `try_clone` 共享同一个打开文件描述，模拟同进程另一线程 `fork` 后、`execve` 前的继承。
        let inherited = lock.0.try_clone().unwrap();
        assert!(try_lock(&path).unwrap().is_none());

        drop(lock);
        // 即使继承的 fd 尚未关闭，显式 unlock 已经立刻释放锁，不报 busy。
        let again = try_lock(&path).unwrap();
        assert!(again.is_some());
        drop(again);
        drop(inherited);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
