//! 挂载点放在哪、谁在用、统一死挂载清理（M1、S15、M18）。和系统无关，真正卸载交给 `imp`。
//!
//! 规则：
//! - 不靠目录名猜测槽位（删除旧的 `is_slot_mountpoint`）：所有 `fuse.aigit-readfs` 挂载统一从
//!   `/proc/self/mountinfo` 发现；旁边存在真实 `.lock` 的走槽位锁协议，否则走跨 `$TMPDIR`
//!   共享的清理锁 + 带超时 `statfs` + 内核 `mount_id` 复核；
//! - 指定挂载点重挂全程持同一把清理锁直到 `imp::mount` 完成，杜绝 `clean` 与重挂竞态（S15）；
//! - 残留死挂载记录了别的层身份时拒绝直接顶替（M18）。

pub use aigit_plugin_kit::fsutil::FileLock as Lock;

use crate::config::normalize_path_best_effort;
use crate::identity::parse_cow_fsname;
use crate::{Error, Result, imp};
use aigit_plugin_kit::fsutil;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 同一个目录最多同时挂几次。
const MAX_SLOTS: u32 = 64;

/// 占住的一个挂载点。锁跟着它走，丢掉就放开（指定挂载点不旁建 `.lock`，由层锁和内核挂载表护着）。
#[derive(Debug)]
pub struct Slot {
    pub mountpoint: PathBuf,
    _lock: Option<Lock>,
}

/// 指定挂载点在挂载瞬间持有的两把锁（清理锁防 S15 并发 `clean` 误卸，目录锁防并发双挂），
/// 等 `imp::mount` 成功后再一并释放。
#[derive(Debug)]
pub struct ExplicitMountGuard {
    _dir_lock: Lock,
    _clean_lock: Lock,
}

/// 给 `source`（已经是绝对路径）找一个挂载点并占住；上次没卸掉的先卸掉。
pub fn claim(base: &Path, source: &Path) -> Result<Slot> {
    claim_within(base, source, Duration::ZERO)
}

/// 同 [`claim`]，但第一个挂载点被锁着时先等一会儿（见 [`try_lock_within`]）。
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

/// 挂着写时复制层的进程在私有目录里的控制套接字路径（优先用 `layer_id` 短名）。
pub fn control_path_for_id(base: &Path, layer_id: &str) -> PathBuf {
    let short = &layer_id[..layer_id.len().min(16)];
    base.join(format!("{short}.ctl"))
}

/// 兼容旧版按层路径哈希命名的控制套接字路径。
pub fn control_path(base: &Path, layer: &Path) -> PathBuf {
    base.join(format!("{:016x}.ctl", fnv(layer)))
}

fn has_slot_lock_file(mountpoint: &Path) -> bool {
    std::fs::symlink_metadata(lock_path(mountpoint)).is_ok_and(|m| m.file_type().is_file())
}

fn explicit_clean_lock_path(mountpoint: &Path) -> Result<PathBuf> {
    let dir = imp::runtime_lock_dir()?;
    Ok(dir.join(format!("mp-{:016x}.clean.lock", fnv(mountpoint))))
}

/// 尝试占住单个槽位：先持 `.clean.lock` 再抢 `.lock`。
fn try_claim_slot(mountpoint: &Path, patience: Duration) -> Result<Option<Lock>> {
    let slot_lock = lock_path(mountpoint);
    let clean_lock = clean_lock_path(mountpoint);
    let start = Instant::now();
    loop {
        let _clean = lock_blocking(&clean_lock)?;
        if let Some(lock) = try_lock(&slot_lock)? {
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

/// 挂到指定路径（或层目录之前记着的挂载点）。
/// 返回槽位和必须在 `imp::mount` 完成后才释放的守卫（持清理锁防 S15 竞态）。
pub fn claim_explicit(
    mountpoint: &Path,
    lower: &Path,
    layer: &Path,
    layer_id: &str,
    patience: Duration,
) -> Result<(Slot, Option<ExplicitMountGuard>)> {
    let mp = prepare_mountpoint_path(mountpoint)?;
    if has_slot_lock_file(&mp) {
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

    // S15：先持跨 `$TMPDIR` 共享的清理锁，再检查/清死挂载并一路护到 `imp::mount` 完成。
    let clean_lock = lock_blocking(&explicit_clean_lock_path(&mp)?)?;
    clean_own_dead_mount_locked(&mp, layer_id)?;

    if mp.exists() && !mp.is_dir() {
        return Err(Error::new("io", format!("{} 不是目录", mp.display())));
    }
    std::fs::create_dir_all(&mp).map_err(|e| io_error(&mp, e))?;
    let mp_canon = std::fs::canonicalize(&mp).map_err(|e| io_error(&mp, e))?;
    // 若 `mp` 本身是符号链接，对其规范化目标再加一道核对。
    if mp_canon != mp {
        clean_own_dead_mount_locked(&mp_canon, layer_id)?;
    }
    check_not_nested(&mp_canon, lower, layer)?;
    let dir_lock = try_lock_dir_within(&mp_canon, patience)?.ok_or_else(|| {
        Error::new(
            "busy",
            format!("挂载点 {} 正在被另一个挂载占用", mp_canon.display()),
        )
    })?;
    if imp::is_mounted(&mp_canon)? {
        return Err(Error::new(
            "busy",
            format!("挂载点 {} 已经挂着了", mp_canon.display()),
        ));
    }
    if std::fs::read_dir(&mp_canon)
        .map_err(|e| io_error(&mp_canon, e))?
        .next()
        .is_some()
    {
        return Err(Error::new(
            "busy",
            format!(
                "挂载点 {} 不是空的：请换一个空目录，或先清理再挂",
                mp_canon.display()
            ),
        ));
    }
    Ok((
        Slot {
            mountpoint: mp_canon,
            _lock: None,
        },
        Some(ExplicitMountGuard {
            _dir_lock: dir_lock,
            _clean_lock: clean_lock,
        }),
    ))
}

/// 在持有清理锁期间核对 `mp`：若挂着自己的死挂载则清掉；若挂着别的层或活挂载则拒绝（M18）。
fn clean_own_dead_mount_locked(mp: &Path, layer_id: &str) -> Result<()> {
    if let Some(existing) = imp::find_readfs_mount(mp)? {
        if !imp::is_enotconn_timeout(mp) {
            return Err(Error::new(
                "busy",
                format!("挂载点 {} 已经挂着了", mp.display()),
            ));
        }
        if let Some((owner_layer_id, _)) = parse_cow_fsname(&existing.fsname)
            && owner_layer_id != layer_id
        {
            return Err(Error::new(
                "busy",
                format!(
                    "挂载点 {} 上残留着另一个层（id={}）的断连挂载，不能由当前层顶替；请先用 aigit-readfs clean 清理",
                    mp.display(),
                    &owner_layer_id[..8.min(owner_layer_id.len())]
                ),
            ));
        }
        imp::force_unmount(mp)?;
        return Ok(());
    }
    if imp::is_mounted(mp)? {
        return Err(Error::new(
            "busy",
            format!("挂载点 {} 已经挂着了", mp.display()),
        ));
    }
    Ok(())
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

/// 统一清理单条 `fuse.aigit-readfs` 挂载（M1、S15、M13）：
/// - 旁边有真实 `.lock` 文件的按槽位 `.clean.lock` + `.lock` 协议清；
/// - 否则持跨 `$TMPDIR` 清理锁，复核 `kernel_mount_id` 与超时 `ENOTCONN` 后再卸载。
fn clean_one_mount(m: &imp::ReadfsMount) -> Result<bool> {
    if has_slot_lock_file(&m.mountpoint) {
        let clean = lock_blocking(&clean_lock_path(&m.mountpoint))?;
        let mut removed = false;
        if let Some(slot_lock) = try_lock_within(&lock_path(&m.mountpoint), Duration::ZERO)? {
            if imp::find_readfs_mount(&m.mountpoint)?
                .is_some_and(|cur| cur.kernel_mount_id == m.kernel_mount_id)
            {
                crate::pause::test_pause("clean_before_force_unmount");
                if imp::find_readfs_mount(&m.mountpoint)?
                    .is_some_and(|cur| cur.kernel_mount_id == m.kernel_mount_id)
                {
                    imp::force_unmount(&m.mountpoint)?;
                    removed = true;
                }
            }
            // 先释放槽位锁再释放清理锁：唤醒的 `claim` 立刻能拿到同一个槽位。
            drop(slot_lock);
        }
        drop(clean);
        return Ok(removed);
    }

    let clean = lock_blocking(&explicit_clean_lock_path(&m.mountpoint)?)?;
    let still_same = || -> Result<bool> {
        Ok(imp::find_readfs_mount(&m.mountpoint)?
            .is_some_and(|cur| cur.kernel_mount_id == m.kernel_mount_id))
    };
    if !still_same()? || !imp::is_enotconn_timeout(&m.mountpoint) {
        drop(clean);
        return Ok(false);
    }
    crate::pause::test_pause("clean_before_force_unmount");
    let removed = if still_same()? {
        imp::force_unmount(&m.mountpoint)?;
        true
    } else {
        false
    };
    drop(clean);
    Ok(removed)
}

/// 卸掉指定挂载点上的残留挂载；活着的或没挂着返回 `false`。
pub fn clean_stale_at(mountpoint: &Path) -> Result<bool> {
    let mp = normalize_path_best_effort(mountpoint);
    let Some(found) = imp::find_readfs_mount(&mp)? else {
        return Ok(false);
    };
    clean_one_mount(&found)
}

/// 统一清理当前用户全部断连 `fuse.aigit-readfs` 挂载（不受 `$TMPDIR` 或是否缺少 `.lock` 限制，M1），
/// 并顺手回收私有目录里无监听进程的死 `*.ctl` 套接字（M17）。
pub fn clean_stale_all() -> Result<Vec<PathBuf>> {
    let mounts = imp::read_readfs_mounts()?;
    let mut cleaned = Vec::new();
    for m in mounts {
        if clean_one_mount(&m)? {
            cleaned.push(m.mountpoint);
        }
    }
    if let Ok(base) = imp::base_dir() {
        imp::cleanup_dead_sockets(&base);
    }
    if let Ok(short) = imp::short_control_dir() {
        imp::cleanup_dead_sockets(&short);
    }
    cleaned.sort();
    cleaned.dedup();
    Ok(cleaned)
}

/// 只清 `base` 下的残留挂载（供 `Mount::new` / `Mount::cow` 建默认槽位前顺手清理）。
pub fn clean_stale(base: &Path) -> Result<Vec<PathBuf>> {
    let mounts = imp::read_readfs_mounts()?;
    let mut cleaned = Vec::new();
    for m in mounts {
        if m.mountpoint.parent() == Some(base) && clean_one_mount(&m)? {
            cleaned.push(m.mountpoint);
        }
    }
    imp::cleanup_dead_sockets(base);
    Ok(cleaned)
}

fn try_lock_dir_within(dir: &Path, patience: Duration) -> Result<Option<Lock>> {
    fsutil::try_lock_dir_within(dir, patience).map_err(|e| io_error(dir, e))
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
    fsutil::lock_exclusive(path).map_err(|e| io_error(path, e))
}

/// 锁上就返回守卫；别人锁着，等到 `patience` 还锁着，返回 `None`。
pub fn try_lock_within(path: &Path, patience: Duration) -> Result<Option<Lock>> {
    fsutil::try_lock_exclusive_within(path, patience).map_err(|e| io_error(path, e))
}

/// 锁上就返回守卫；别人锁着返回 `None`。
pub fn try_lock(path: &Path) -> Result<Option<Lock>> {
    fsutil::try_lock_exclusive(path).map_err(|e| io_error(path, e))
}

/// 目录名里只留字母、数字和 `-_.`，给人认得出是哪个目录。
fn name_of(source: &Path) -> String {
    source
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
        .collect()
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
        let slot = try_lock(&lock_path(&mp0)).unwrap().unwrap();

        let base_t = base.clone();
        let src_t = src.clone();
        let handle = std::thread::spawn(move || claim(&base_t, &src_t).unwrap());

        std::thread::sleep(Duration::from_millis(60));
        drop(slot);
        drop(clean);

        let claimed = handle.join().unwrap();
        assert_eq!(claimed.mountpoint, mp0, "并发清理结束后应复用 -0 槽位");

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
        let inherited = lock.file().try_clone().unwrap();
        assert!(try_lock(&path).unwrap().is_none());

        drop(lock);
        let again = try_lock(&path).unwrap();
        assert!(again.is_some());
        drop(again);
        drop(inherited);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
