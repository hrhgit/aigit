//! 挂载点唯一认领路径、唯一死挂载清理函数与锁文件回收（C3 / C5 / M18）。
//!
//! 规则：
//! - 不再按 `<mp>.lock` 分双轨：默认槽位只是“自动选在 `base` 下的路径”，与显式挂载点走同一条 5 步认领路：
//!   1. 规范化路径（`kit::fsutil::normalize_path`，不预先 `create_dir_all`，断连 FUSE 规范化父目录再拼末段）；
//!   2. 在统一目录 `/tmp/aigit-readfs-<uid>/clean-locks` 取清理锁；
//!   3. 处理死挂载（唯一 `clean_dead_mount_locked`）；
//!   4. 校验目标（非目录 `usage`、悬空软链 `usage`、非空 `busy`、挂着别的东西 `busy`、嵌套 `mount`）；
//!   5. 取挂载点目录锁（不重试 2s，`PATIENCE` 已删除），护到 `imp::mount` 完成后释放；
//! - 只直接用 `kit::fsutil::FileLock`，删除 `Lock` 别名与薄包装；
//! - 清理时顺手回收 `clean-locks/` 与历史遗留的 `<base>/*.lock`/`*.clean.lock`。

use crate::identity::parse_cow_fsname;
use crate::{Error, Result, imp};
use aigit_plugin_kit::fsutil::{self, FileLock, normalize_path};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 同一个目录最多同时挂几次（默认槽位）。
const MAX_SLOTS: u32 = 64;

/// 认领好的挂载点与挂载期间必须持有的两把锁（`imp::mount` 成功后释放）。
#[derive(Debug)]
pub struct ClaimedMount {
    pub mountpoint: PathBuf,
    pub guard: MountGuard,
}

#[derive(Debug)]
pub struct MountGuard {
    _dir_lock: FileLock,
    _clean_lock: FileLock,
}

/// 唯一死挂载清理函数的归属策略（C3 / M18）。
#[derive(Debug, Clone, Copy)]
pub(crate) enum DeadMountPolicy<'a> {
    /// 写时复制层认领或 `clean --layer`：只清属于该 `layer_id` 的死挂载（或非 CoW 死挂载）；
    /// 别的层的死挂载报 `busy`，要求显式 `aigit-readfs clean`。
    OwnLayer(&'a str),
    /// 照穿 `Mount::new` 默认槽位认领：只清非 CoW 死挂载，不碰任何 CoW 层死挂载。
    RunSlot,
    /// 显式 `aigit-readfs clean` / `clean --mountpoint` / `cow unmount <未登记死挂载>`：
    /// 清理任意已断连的本用户 `fuse.aigit-readfs` 死挂载，活挂载与非 readfs 挂载一律不动。
    ExplicitClean { expected_kernel_id: Option<u64> },
}

/// 统一清理锁目录里的锁路径：按规范路径 FNV 定位，跨 `$TMPDIR` 共用同一把锁。
pub(crate) fn clean_lock_path(mp_norm: &Path) -> Result<PathBuf> {
    let dir = imp::runtime_lock_dir()?;
    Ok(dir.join(format!("mp-{:016x}.clean.lock", fnv(mp_norm))))
}

/// `source` 第一次挂时的默认槽位路径。
pub fn first_mountpoint(base: &Path, source: &Path) -> PathBuf {
    base.join(format!("{}-{:016x}-0", name_of(source), fnv(source)))
}

/// 挂着写时复制层的进程在私有目录里的控制套接字路径（优先用 `layer_id` 短名）。
pub fn control_path_for_id(base: &Path, layer_id: &str) -> PathBuf {
    let short = &layer_id[..layer_id.len().min(16)];
    base.join(format!("{short}.ctl"))
}

/// 在 `base` 下按统一认领路自动选一个空闲默认槽位（`Mount::new` 与无显式挂载点的 `Mount::cow` 共用）。
pub(crate) fn claim_default_slot(
    base: &Path,
    source_key: &Path,
    nest_roots: &[&Path],
    policy: DeadMountPolicy<'_>,
) -> Result<ClaimedMount> {
    let base_norm = normalize_path(base);
    for &root in nest_roots {
        if base_norm.starts_with(root) {
            return Err(Error::new(
                "mount",
                format!(
                    "挂载点所在的目录 {} 在 {} 里面，会自己挂自己",
                    base_norm.display(),
                    root.display()
                ),
            ));
        }
    }
    let stem = format!("{}-{:016x}", name_of(source_key), fnv(source_key));
    for n in 0..MAX_SLOTS {
        let candidate = base_norm.join(format!("{stem}-{n}"));
        match claim_mountpoint(&candidate, nest_roots, policy) {
            Ok(claimed) => return Ok(claimed),
            Err(e) if e.code == "busy" => continue,
            Err(e) => return Err(e),
        }
    }
    Err(Error::new(
        "busy",
        format!("{} 已经同时挂了 {MAX_SLOTS} 次", source_key.display()),
    ))
}

/// 唯一挂载点认领路径（默认槽位与显式挂载点全部走这一条 5 步路，C3）：
/// 1. 规范化路径；2. 取统一清理锁；3. 处理死挂载；4. 校验目标并按需建目录；5. 取目录锁。
pub(crate) fn claim_mountpoint(
    mountpoint: &Path,
    nest_roots: &[&Path],
    policy: DeadMountPolicy<'_>,
) -> Result<ClaimedMount> {
    let mp = normalize_mountpoint(mountpoint)?;
    let clean_lock = acquire_clean_lock(&mp)?;
    let table = imp::MountTable::read()?;
    clean_dead_mount_locked(&mp, &table, policy)?;

    let existed = validate_target_uncreated(&mp)?;
    if !existed {
        std::fs::create_dir_all(&mp).map_err(|e| io_error(&mp, e))?;
    }
    let mp_canon = std::fs::canonicalize(&mp).map_err(|e| io_error(&mp, e))?;
    check_not_nested(&mp_canon, nest_roots)?;

    let dir_lock = fsutil::try_lock_dir_within(&mp_canon, Duration::ZERO)
        .map_err(|e| io_error(&mp_canon, e))?
        .ok_or_else(|| {
            Error::new(
                "busy",
                format!("挂载点 {} 正在被另一个挂载占用", mp_canon.display()),
            )
        })?;
    // 若规范路径因软链变化与 `mp` 不同，补做一次现时挂载复核；否则已由 `clean_dead_mount_locked` 核过。
    if mp_canon != mp && imp::MountTable::read()?.is_mounted(&mp_canon) {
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
    Ok(ClaimedMount {
        mountpoint: mp_canon,
        guard: MountGuard {
            _dir_lock: dir_lock,
            _clean_lock: clean_lock,
        },
    })
}

/// 供 `cow connect`/`cow init` 在 `git worktree add` 前做唯一一次前置目标校验（替代已删除的 `check_target_empty`，C3）：
/// 复用相同的规范化、清理锁、死挂载保护（M18 绝不绕过）与统一错误码；不新建目录，返回 `(规范路径, 目标原是否存在)`。
#[doc(hidden)]
pub fn preflight_mountpoint(
    mountpoint: &Path,
    owner_layer_id: Option<&str>,
) -> Result<(PathBuf, bool)> {
    imp::check_platform()?;
    let mp = normalize_mountpoint(mountpoint)?;
    let _clean_lock = acquire_clean_lock(&mp)?;
    let table = imp::MountTable::read()?;
    // 尚无层 ID 的全新工作树也用占位 ID 走 `OwnLayer`，确保绝不悄悄强卸别的层的死挂载（M18）。
    let policy = DeadMountPolicy::OwnLayer(owner_layer_id.unwrap_or(""));
    clean_dead_mount_locked(&mp, &table, policy)?;
    let existed = validate_target_uncreated(&mp)?;
    Ok((mp, existed))
}

fn normalize_mountpoint(mountpoint: &Path) -> Result<PathBuf> {
    let mp = normalize_path(mountpoint);
    if mp.parent().is_none() || mp.file_name().is_none() {
        return Err(Error::new("usage", "不能挂到文件系统根目录"));
    }
    Ok(mp)
}

fn acquire_clean_lock(mp_norm: &Path) -> Result<FileLock> {
    let lock_path = clean_lock_path(mp_norm)?;
    fsutil::lock_exclusive_checked(&lock_path).map_err(|e| io_error(&lock_path, e))
}

/// 统一目标校验（错误码唯一口径，C3）：
/// - 悬空符号链接 → `usage`；
/// - 存在但不是目录（含指向非目录的符号链接）→ `usage`；
/// - 非空目录 → `busy`；
/// - 不存在 → `Ok(false)`；空目录 → `Ok(true)`。
fn validate_target_uncreated(mp: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(mp) {
        Ok(lmeta) => {
            if lmeta.file_type().is_symlink() {
                match std::fs::metadata(mp) {
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => {
                        return Err(Error::new(
                            "usage",
                            format!("挂载点 {} 是指向非目录的符号链接", mp.display()),
                        ));
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        return Err(Error::new(
                            "usage",
                            format!(
                                "挂载点 {} 是悬空符号链接（目标不存在）：请删除该链接或指定有效目录",
                                mp.display()
                            ),
                        ));
                    }
                    Err(e) => return Err(io_error(mp, e)),
                }
            } else if !lmeta.is_dir() {
                return Err(Error::new(
                    "usage",
                    format!("挂载点 {} 已存在且不是目录", mp.display()),
                ));
            }
            if std::fs::read_dir(mp)
                .map_err(|e| io_error(mp, e))?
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
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // 若某个祖先已存在且不是目录，按 `usage` 明确拒绝，不交给 `create_dir_all` 报模糊 `io`。
            for anc in mp.ancestors().skip(1) {
                match std::fs::metadata(anc) {
                    Ok(m) if m.is_dir() => break,
                    Ok(_) => {
                        return Err(Error::new(
                            "usage",
                            format!(
                                "挂载点 {} 的上级路径 {} 不是目录",
                                mp.display(),
                                anc.display()
                            ),
                        ));
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(e) => return Err(io_error(anc, e)),
                }
            }
            Ok(false)
        }
        Err(e) => Err(io_error(mp, e)),
    }
}

fn check_not_nested(mp: &Path, roots: &[&Path]) -> Result<()> {
    for &root in roots {
        if mp.starts_with(root) || root.starts_with(mp) {
            return Err(Error::new(
                "mount",
                format!(
                    "挂载点 {} 和目录 {} 套在一起了",
                    mp.display(),
                    root.display()
                ),
            ));
        }
    }
    Ok(())
}

/// 唯一死挂载清理函数（调用方已持 `mp_norm` 对应的统一清理锁，C3 / M18）：
/// - 只强卸 `fsname` 属于本用户 `fuse.aigit-readfs` 且已断连（`ENOTCONN`）的挂载；
/// - `OwnLayer`/`RunSlot` 遇到别的层的死挂载报 `busy`（要清须显式 `aigit-readfs clean`）；
/// - 遇到活挂载或非 `fuse.aigit-readfs` 挂载绝不卸载（认领路径报 `busy`，`ExplicitClean` 返回 `Ok(false)`）。
pub(crate) fn clean_dead_mount_locked(
    mp_norm: &Path,
    table: &imp::MountTable,
    policy: DeadMountPolicy<'_>,
) -> Result<bool> {
    let explicit = matches!(policy, DeadMountPolicy::ExplicitClean { .. });
    let Some(existing) = table.find_readfs(mp_norm) else {
        if table.is_mounted(mp_norm) {
            if explicit {
                return Ok(false);
            }
            return Err(Error::new(
                "busy",
                format!("挂载点 {} 已经挂着其他文件系统", mp_norm.display()),
            ));
        }
        return Ok(false);
    };

    if let DeadMountPolicy::ExplicitClean {
        expected_kernel_id: Some(want),
    } = policy
        && existing.kernel_mount_id != want
    {
        return Ok(false);
    }

    if !imp::is_enotconn_timeout(mp_norm) {
        if explicit {
            return Ok(false);
        }
        return Err(Error::new(
            "busy",
            format!("挂载点 {} 已经挂着了", mp_norm.display()),
        ));
    }

    match policy {
        DeadMountPolicy::OwnLayer(want_id) => {
            if let Some((owner_id, _)) = parse_cow_fsname(&existing.fsname)
                && owner_id != want_id
            {
                return Err(Error::new(
                    "busy",
                    format!(
                        "挂载点 {} 上残留着另一个层（id={}）的断连挂载，不能由当前层顶替；请先用 aigit-readfs clean 清理",
                        mp_norm.display(),
                        &owner_id[..8.min(owner_id.len())]
                    ),
                ));
            }
        }
        DeadMountPolicy::RunSlot => {
            if let Some((owner_id, _)) = parse_cow_fsname(&existing.fsname) {
                return Err(Error::new(
                    "busy",
                    format!(
                        "挂载点 {} 上残留着写时复制层（id={}）的断连挂载，请先用 aigit-readfs clean 清理",
                        mp_norm.display(),
                        &owner_id[..8.min(owner_id.len())]
                    ),
                ));
            }
        }
        DeadMountPolicy::ExplicitClean { .. } => {
            crate::testhook::pause("clean_before_force_unmount");
        }
    }

    // 卸载前在清理锁内按 `kernel_mount_id` 复核（S15）：避免清理与刚完成重挂的新实例撞车。
    let still_same = imp::MountTable::read()?
        .find_readfs(mp_norm)
        .is_some_and(|cur| cur.kernel_mount_id == existing.kernel_mount_id);
    if !still_same {
        return Ok(false);
    }
    imp::force_unmount(mp_norm)?;
    Ok(true)
}

/// 持清理锁清理单个指定挂载点上的死挂载。
pub(crate) fn clean_dead_mount_at(
    mountpoint: &Path,
    table: &imp::MountTable,
    policy: DeadMountPolicy<'_>,
) -> Result<bool> {
    let mp = normalize_mountpoint(mountpoint)?;
    if !table.is_mounted(&mp) {
        return Ok(false);
    }
    let _clean = acquire_clean_lock(&mp)?;
    let fresh = imp::MountTable::read()?;
    clean_dead_mount_locked(&mp, &fresh, policy)
}

/// 回收无人持有的清理锁与历史遗留槽位锁文件（`clean-locks/*.clean.lock` 与 `<base>/*.lock`/`*.clean.lock`，C2）。
pub(crate) fn sweep_stale_locks() {
    if let Ok(lock_dir) = imp::runtime_lock_dir() {
        sweep_lock_dir(&lock_dir, |s| {
            s.starts_with("mp-") && s.ends_with(".clean.lock")
        });
    }
    if let Ok(base) = imp::base_dir() {
        sweep_lock_dir(&base, |s| {
            s.ends_with(".lock") || s.ends_with(".clean.lock")
        });
    }
    if let Ok(short) = imp::short_control_dir() {
        sweep_lock_dir(&short, |s| {
            s.ends_with(".lock") || s.ends_with(".clean.lock")
        });
    }
}

fn sweep_lock_dir(dir: &Path, matches_name: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !matches_name(s) {
            continue;
        }
        let path = entry.path();
        if let Ok(Some(ex)) = fsutil::try_lock_exclusive_checked(&path) {
            let _ = std::fs::remove_file(&path);
            drop(ex);
        }
    }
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

/// 64 位 FNV-1a（经 `aigit-plugin-kit` 共用实现），用来分开不同的目录。
fn fnv(path: &Path) -> u64 {
    aigit_plugin_kit::util::fnv1a64(path.as_os_str().as_encoded_bytes())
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
    }

    #[test]
    fn fnv_pins_pre_migration_slot_and_clean_lock_hashes() {
        assert_eq!(fnv(Path::new("")), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv(Path::new("/a/b")), 0x363e_289c_b38e_e0cc);
        assert_eq!(fnv(Path::new("/a/c")), 0x363e_299c_b38e_e27f);
        assert_eq!(fnv(Path::new("/home/user/repo")), 0x96e5_ae60_e8ca_f52a);
        assert_eq!(
            first_mountpoint(Path::new("/tmp/base"), Path::new("/home/user/repo")),
            PathBuf::from("/tmp/base/repo-96e5ae60e8caf52a-0")
        );
    }

    #[test]
    fn claim_waits_for_active_clean_instead_of_skipping_to_slot_one() {
        let dir = crate::testutil::TempDir::new("clean-wait");
        let base = dir.path().join("base");
        let src = dir.path().join("src");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        let base = std::fs::canonicalize(&base).unwrap();
        let src = std::fs::canonicalize(&src).unwrap();

        let mp0 = first_mountpoint(&base, &src);
        let clean = acquire_clean_lock(&mp0).unwrap();

        let base_t = base.clone();
        let src_t = src.clone();
        let handle = std::thread::spawn(move || {
            claim_default_slot(&base_t, &src_t, &[&src_t], DeadMountPolicy::RunSlot).unwrap()
        });

        std::thread::sleep(Duration::from_millis(60));
        drop(clean);

        let claimed = handle.join().unwrap();
        assert_eq!(claimed.mountpoint, mp0, "并发清理结束后应复用 -0 槽位");

        // 挂载完成后释放清理锁，由目录锁模拟 -0 正被占用，第二个认领立刻去占 -1。
        drop(claimed.guard);
        let dir_busy = fsutil::try_lock_dir_within(&mp0, Duration::ZERO)
            .unwrap()
            .unwrap();
        let second = claim_default_slot(&base, &src, &[&src], DeadMountPolicy::RunSlot).unwrap();
        assert_eq!(
            second.mountpoint,
            base.join(format!("{}-{:016x}-1", name_of(&src), fnv(&src)))
        );
        drop(second);
        drop(dir_busy);
    }

    #[test]
    fn validate_target_returns_unified_usage_and_busy_codes() {
        let dir = crate::testutil::TempDir::new("validate-target");

        let file = dir.path().join("regular");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(validate_target_uncreated(&file).unwrap_err().code, "usage");

        let nonempty = dir.path().join("nonempty");
        std::fs::create_dir_all(&nonempty).unwrap();
        std::fs::write(nonempty.join("a"), "1").unwrap();
        assert_eq!(
            validate_target_uncreated(&nonempty).unwrap_err().code,
            "busy"
        );

        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(validate_target_uncreated(&empty).unwrap());
        assert!(!validate_target_uncreated(&dir.path().join("fresh")).unwrap());
    }
}
