//! 私有目录与控制套接字的统一安全校验（S18 / C11）。
//!
//! 唯一一套规则：
//! - 私有目录本身必须不是符号链接（`O_NOFOLLOW | O_DIRECTORY` + `fstat`）、属主是当前用户、权限精确为 `0700`（无组/其他位且当前用户 rwx 齐全）；
//! - 它的父目录必须不能被其他用户无 sticky 保护地写入（有 sticky 位，或他人不可写且属主为自己或组也不可写）；
//! - `create_private_dir`、`verify_private_dir`、`verify_socket_bind_dir`、`verify_socket_safe`、`remove_if_dead_socket` 全部共用这套校验。

use crate::{Error, Result};
use std::ffi::CString;
use std::io::ErrorKind;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// 当前进程的有效用户 ID。
pub(super) fn current_uid() -> u32 {
    // SAFETY: geteuid 不会失败，不访问内存。
    unsafe { libc::geteuid() }
}

/// 校验私有目录的父目录安全：别人不可写，或有 sticky 位（`0o1000`）。
fn verify_parent_safe(parent_canon: &Path, uid: u32) -> Result<()> {
    let pmeta =
        std::fs::metadata(parent_canon).map_err(|e| crate::slots::io_error(parent_canon, e))?;
    if !pmeta.is_dir() {
        return Err(Error::new(
            "io",
            format!("{} 不是目录", parent_canon.display()),
        ));
    }
    let mode = pmeta.mode();
    let has_sticky = (mode & 0o1000) != 0;
    let world_writable = (mode & 0o002) != 0;
    let group_writable = (mode & 0o020) != 0;
    // 有 sticky 位安全（如 /tmp）；否则绝不能允许他人写，且非本人属主时也不允许组写。
    let safe = has_sticky || (!world_writable && (pmeta.uid() == uid || !group_writable));
    if !safe {
        return Err(Error::new(
            "io",
            format!(
                "私有目录的父目录 {} 可被其他用户写入且没有 sticky 位（uid={} mode={:04o}），拒绝使用",
                parent_canon.display(),
                pmeta.uid(),
                mode & 0o7777
            ),
        ));
    }
    Ok(())
}

/// 打开并按 S18 校验已存在的私有目录；返回规范路径与已校验目录 fd（防后续 `fstatat` TOCTOU）。
/// 若目标或其父目录不存在，返回 `Ok(None)`（供客户端只读探测区分“不存在”与“不安全”）。
fn open_verified_private_dir_opt(dir: &Path) -> Result<Option<(PathBuf, OwnedFd)>> {
    let abs = std::path::absolute(dir).map_err(|e| crate::slots::io_error(dir, e))?;
    let (parent, name) = match (abs.parent(), abs.file_name()) {
        (Some(p), Some(n)) => (p, n),
        _ => {
            return Err(Error::new(
                "io",
                format!("无效的私有目录路径：{}", dir.display()),
            ));
        }
    };
    let parent_canon = match std::fs::canonicalize(parent) {
        Ok(p) => p,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(crate::slots::io_error(parent, e)),
    };
    let uid = current_uid();
    verify_parent_safe(&parent_canon, uid)?;

    let target = parent_canon.join(name);
    let c = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| Error::new("io", format!("路径含 NUL：{}", target.display())))?;
    // SAFETY: `c` 是有效 C 字符串，以 O_NOFOLLOW | O_DIRECTORY 原子拒绝符号链接和非目录。
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() == ErrorKind::NotFound {
            return Ok(None);
        }
        if e.raw_os_error() == Some(libc::ELOOP) {
            return Err(Error::new(
                "io",
                format!("私有目录 {} 是符号链接，拒绝使用", target.display()),
            ));
        }
        return Err(crate::slots::io_error(&target, e));
    }
    // SAFETY: `fd` 刚由 libc::open 成功返回且未关闭。
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    verify_private_dir_fd(&owned, &target, uid)?;
    Ok(Some((target, owned)))
}

fn verify_private_dir_fd(dir_fd: &OwnedFd, target: &Path, uid: u32) -> Result<()> {
    use std::os::fd::AsRawFd;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir_fd` 是已打开目录描述符，`st` 可写。
    let rc = unsafe { libc::fstat(dir_fd.as_raw_fd(), &mut st) };
    if rc != 0 {
        return Err(crate::slots::io_error(
            target,
            std::io::Error::last_os_error(),
        ));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(Error::new("io", format!("{} 不是目录", target.display())));
    }
    if st.st_uid != uid {
        return Err(Error::new(
            "io",
            format!(
                "私有目录 {} 属主（uid={}）不是当前用户（uid={uid}），拒绝使用",
                target.display(),
                st.st_uid
            ),
        ));
    }
    let perm = st.st_mode & 0o7777;
    if (perm & 0o077) != 0 {
        return Err(Error::new(
            "io",
            format!(
                "私有目录 {} 权限过宽（mode={perm:04o}，必须仅当前用户可访问 0700），拒绝使用",
                target.display()
            ),
        ));
    }
    if (perm & 0o700) != 0o700 {
        return Err(Error::new(
            "io",
            format!(
                "私有目录 {} 缺少当前用户读写执行权限（mode={perm:04o}），拒绝使用",
                target.display()
            ),
        ));
    }
    Ok(())
}

/// 建一个只有当前用户能进的目录（`0700`）并做统一 S18 校验。
pub fn create_private_dir(path: &Path) -> Result<PathBuf> {
    let abs = std::path::absolute(path).map_err(|e| crate::slots::io_error(path, e))?;
    let (parent, name) = match (abs.parent(), abs.file_name()) {
        (Some(p), Some(n)) => (p, n),
        _ => {
            return Err(Error::new(
                "io",
                format!("无效的私有目录路径：{}", path.display()),
            ));
        }
    };
    std::fs::create_dir_all(parent).map_err(|e| crate::slots::io_error(parent, e))?;
    let parent_canon =
        std::fs::canonicalize(parent).map_err(|e| crate::slots::io_error(parent, e))?;
    verify_parent_safe(&parent_canon, current_uid())?;

    let target = parent_canon.join(name);
    match std::fs::DirBuilder::new().mode(0o700).create(&target) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(crate::slots::io_error(&target, e)),
    }
    verify_private_dir(&target)
}

/// 校验一个已存在的私有目录是否满足全部 S18 安全要求（不新建目录）。
pub(super) fn verify_private_dir(dir: &Path) -> Result<PathBuf> {
    match open_verified_private_dir_opt(dir)? {
        Some((canon, _fd)) => Ok(canon),
        None => Err(crate::slots::io_error(
            dir,
            std::io::Error::from(ErrorKind::NotFound),
        )),
    }
}

/// 校验控制套接字路径及其父目录安全（供 `control_client::request` 与 `remove_if_dead_socket` 共用）。
/// - 套接字或父目录不存在时返回 `Ok(false)`；
/// - 套接字存在且父目录与套接字全部安全时返回 `Ok(true)`；
/// - 任何一项安全条件不满足时返回 `Err("io", ...)`。
pub(super) fn verify_socket_safe(path: &Path) -> Result<bool> {
    use std::os::fd::AsRawFd;
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(Error::new(
            "io",
            format!("无效的控制套接字路径：{}", path.display()),
        ));
    };
    // 若套接字和父目录压根不存在，直接视为未建套接字，避免无意义的报错。
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(crate::slots::io_error(path, e)),
    }
    let Some((_canon, parent_fd)) = open_verified_private_dir_opt(parent)? else {
        return Ok(false);
    };
    let cname = CString::new(name.as_bytes())
        .map_err(|_| Error::new("io", format!("路径含 NUL：{}", path.display())))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `parent_fd` 是已校验的目录 fd，`cname` 是有效 C 字符串，不跟随符号链接。
    let rc = unsafe {
        libc::fstatat(
            parent_fd.as_raw_fd(),
            cname.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() == ErrorKind::NotFound {
            return Ok(false);
        }
        return Err(crate::slots::io_error(path, e));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFSOCK {
        return Err(Error::new(
            "io",
            format!(
                "控制套接字 {} 类型非法（符号链接或非套接字），拒绝使用",
                path.display()
            ),
        ));
    }
    let uid = current_uid();
    if st.st_uid != uid {
        return Err(Error::new(
            "io",
            format!(
                "控制套接字 {} 属主（uid={}）不是当前用户（uid={uid}），拒绝使用",
                path.display(),
                st.st_uid
            ),
        ));
    }
    Ok(true)
}

/// 绑定控制套接字前复核其父目录满足 S18 安全要求。
pub(super) fn verify_socket_bind_dir(socket_path: &Path) -> Result<()> {
    let Some(parent) = socket_path.parent() else {
        return Err(Error::new(
            "io",
            format!("无效的控制套接字路径：{}", socket_path.display()),
        ));
    };
    verify_private_dir(parent)?;
    Ok(())
}
