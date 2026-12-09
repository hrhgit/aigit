//! Linux：用 FUSE 把目录照穿着挂出来。aigit-readfs 里所有只有 Linux 才有的代码都在这个目录里：
//! 这里管挂载、卸载、安全私有目录校验；`mountinfo.rs` 读挂载表与带超时探活；
//! `holders.rs` 查占用进程；`signal.rs` 管信号；`control.rs` 管控制套接字；
//! `fs.rs` 和 `ops.rs` 是照穿与写时复制文件系统。

mod control;
mod control_client;
mod fs;
mod holders;
mod mountinfo;
mod ops;
mod signal;
#[cfg(test)]
mod tests;

pub use control_client::{
    cleanup_dead_socket_file, cleanup_dead_sockets, request as control_request,
};
pub use mountinfo::{
    ReadfsMount, find_readfs_mount, is_dead_readfs_mount, is_enotconn_timeout, is_mounted,
    read_readfs_mounts,
};
pub use signal::{
    SIGKILL, block_stop_signals, pgrp_alive, prepare_child, prepare_detached, send_signal,
    stdin_is_tty, try_take_stop_signal, wait_stop_signal,
};

use crate::identity::{MountIdentity, fsname_for_cow, fsname_for_run, random_hex_id};
use crate::layers::Layers;
use crate::record::Recorder;
use crate::{Error, Result};
use fs::Fs;
use fuser::{BackgroundSession, Config, MountOption};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

fn unsupported(why: String) -> Error {
    Error::new("unsupported", why)
}

/// 平台级支持检查（Linux 上恒为 `Ok(())`；非 Linux 在 `unsupported.rs` 报 `unsupported`）。
pub fn check_platform() -> Result<()> {
    Ok(())
}

/// 挂载、卸载用的程序：和 fuser 一样先认 `FUSERMOUNT_PATH`，再找 `fusermount3`、`fusermount`。
fn fusermount() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FUSERMOUNT_PATH") {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    ["fusermount3", "fusermount"]
        .into_iter()
        .find_map(aigit_plugin_kit::platform::on_path)
}

pub fn check() -> Result<()> {
    if let Err(e) = OpenOptions::new().read(true).write(true).open("/dev/fuse") {
        return Err(unsupported(format!(
            "打不开 /dev/fuse（{e}）：这台机器没有 FUSE，或者没有权限用它"
        )));
    }
    if fusermount().is_none() {
        return Err(unsupported(
            "找不到 fusermount3 或 fusermount（装 fuse3 包），不用 root 挂不上".into(),
        ));
    }
    Ok(())
}

/// 建一个只有当前用户能进的目录（0700），照 OpenSSH / tmux 做法严格校验：
/// 用 `O_NOFOLLOW | O_DIRECTORY` 打开再 `fstat`，拒绝符号链接、非当前用户属主和任何组/其他权限（S18）。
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
    // SAFETY: geteuid 不会失败。
    let uid = unsafe { libc::geteuid() };
    let pmeta =
        std::fs::metadata(&parent_canon).map_err(|e| crate::slots::io_error(&parent_canon, e))?;
    if !pmeta.is_dir() {
        return Err(Error::new(
            "io",
            format!("{} 不是目录", parent_canon.display()),
        ));
    }
    let parent_mode = pmeta.mode();
    let parent_safe =
        pmeta.uid() == uid || (parent_mode & 0o1000) != 0 || (parent_mode & 0o022) == 0;
    if !parent_safe {
        return Err(Error::new(
            "io",
            format!(
                "私有目录的父目录 {} 可被其他用户写入且没有 sticky 位（uid={} mode={:o}），拒绝使用",
                parent_canon.display(),
                pmeta.uid(),
                parent_mode & 0o7777
            ),
        ));
    }

    let target = parent_canon.join(name);
    match std::fs::DirBuilder::new().mode(0o700).create(&target) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(crate::slots::io_error(&target, e)),
    }

    verify_private_dir_fd(&target, uid)?;
    Ok(target)
}

fn verify_private_dir_fd(target: &Path, uid: u32) -> Result<()> {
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
        if e.raw_os_error() == Some(libc::ELOOP) {
            return Err(Error::new(
                "io",
                format!("私有目录 {} 是符号链接，拒绝使用", target.display()),
            ));
        }
        return Err(crate::slots::io_error(target, e));
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` 刚成功打开，`st` 可写。
    let rc = unsafe { libc::fstat(fd, &mut st) };
    // SAFETY: 立即关闭临时探测 fd。
    unsafe {
        libc::close(fd);
    }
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

/// 每个用户一份放挂载点的目录，只有自己能进（经 S18 严格校验）。
pub fn base_dir() -> Result<PathBuf> {
    // SAFETY: geteuid 不会失败，也不碰内存。
    let uid = unsafe { libc::geteuid() };
    create_private_dir(&std::env::temp_dir().join(format!("aigit-readfs-{uid}")))
}

/// 兜底用的短路径目录（`/tmp/aigit-readfs-<uid>`），同样经 S18 严格校验。
pub fn short_control_dir() -> Result<PathBuf> {
    // SAFETY: geteuid 不会失败，也不碰内存。
    let uid = unsafe { libc::geteuid() };
    create_private_dir(&PathBuf::from(format!("/tmp/aigit-readfs-{uid}")))
}

/// 跨 `$TMPDIR` 共用的显式挂载点清理锁目录（S15）：放在经 S18 校验的 `/tmp/aigit-readfs-<uid>/clean-locks`。
pub fn runtime_lock_dir() -> Result<PathBuf> {
    let dir = short_control_dir()?.join("clean-locks");
    create_private_dir(&dir)
}

/// 路径的 `(st_dev, st_ino)`（不跟随符号链接）。
pub fn dev_ino_path(path: &Path) -> Result<(u64, u64)> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| crate::slots::io_error(path, e))?;
    Ok((meta.dev(), meta.ino()))
}

/// 已打开文件句柄的 `(st_dev, st_ino)`。
pub fn dev_ino_file(file: &File) -> Result<(u64, u64)> {
    let meta = file
        .metadata()
        .map_err(|e| Error::new("io", e.to_string()))?;
    Ok((meta.dev(), meta.ino()))
}

/// 严格卸载结果：干净卸载成功，或因有进程占用报忙（挂载保持原样存活）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StrictUnmount {
    Clean,
    Busy(String),
}

/// 严格卸载（`fusermount3 -u` 不加 `-z`）：遇占用立刻返回 `Busy` 且不动挂载点（S14）。
pub fn strict_unmount(mountpoint: &Path) -> Result<StrictUnmount> {
    let prog = fusermount().ok_or_else(|| unsupported("找不到 fusermount3".into()))?;
    let out = Command::new(&prog)
        .args(["-u", "--"])
        .arg(mountpoint)
        .output()
        .map_err(|e| crate::slots::io_error(&prog, e))?;
    if out.status.success() || !is_mounted(mountpoint)? {
        return Ok(StrictUnmount::Clean);
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Ok(StrictUnmount::Busy(stderr))
}

/// 懒卸载：马上从路径上拿掉，还在用的进程用完再断开。
pub fn force_unmount(mountpoint: &Path) -> Result<()> {
    let prog = fusermount().ok_or_else(|| unsupported("找不到 fusermount3".into()))?;
    let out = Command::new(&prog)
        .args(["-u", "-z", "--"])
        .arg(mountpoint)
        .output()
        .map_err(|e| crate::slots::io_error(&prog, e))?;
    if out.status.success() || !is_mounted(mountpoint)? {
        return Ok(());
    }
    Err(Error::new(
        "unmount",
        format!(
            "卸不掉 {}：{}",
            mountpoint.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    ))
}

/// 命令的退出码；被信号杀掉时照 shell 的习惯是 128 加信号号，并给出信号号。
pub fn exit_code(status: &std::process::ExitStatus) -> (i32, Option<i32>) {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => (code, None),
        (None, Some(sig)) => (128 + sig, Some(sig)),
        (None, None) => (1, None),
    }
}

/// 路径的原始字节（白名单文件里存的样子）。
pub fn path_bytes(p: &Path) -> Vec<u8> {
    p.as_os_str().as_bytes().to_vec()
}

pub fn path_from_bytes(b: &[u8]) -> PathBuf {
    PathBuf::from(std::ffi::OsStr::from_bytes(b))
}

pub fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// 加上可执行位（照 git 检出 `100755` 的文件：谁能读谁就能执行）。
pub fn set_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    let mode = perms.mode();
    perms.set_mode(mode | ((mode & 0o444) >> 2));
    std::fs::set_permissions(path, perms)
}

/// 权限位（低 12 位：rwxrwxrwx + suid/sgid/sticky），用于换下层比对是否改过权限（S8）与只读目录复制（M24）。
pub fn file_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}

/// 设置权限位（低 12 位），用于 `copy_up` 在只读下层目录内建子文件时临时放开并恢复原权限（M24）。
pub fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7777))
}

/// 文件快照指纹（用于 `swap_lower` 写锁外预比对后锁内快速复核是否被改过，M6）。
pub fn file_stamp(meta: &std::fs::Metadata) -> [i64; 8] {
    [
        meta.dev() as i64,
        meta.ino() as i64,
        meta.size() as i64,
        (meta.mode() & 0o7777) as i64,
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    ]
}

/// 写时复制挂载时传给控制服务的配置。
pub(crate) struct ControlConfig<'a> {
    pub candidates: &'a [PathBuf],
    pub layer_path: &'a Path,
    pub identity: MountIdentity,
    pub allow_stop: bool,
}

pub struct Session {
    // 先停收命令，再卸载。
    control: Option<control::Control>,
    session: BackgroundSession,
    unmount_state: Arc<AtomicU8>,
}

impl Session {
    /// 控制套接字实际绑定的路径（照穿挂载时为 `None`）。
    pub fn control_path(&self) -> Option<&Path> {
        self.control.as_ref().map(control::Control::path)
    }

    /// 卸载；有进程还在用、只能懒卸载时返回 `true`。
    pub fn unmount(mut self, mountpoint: &Path) -> Result<bool> {
        drop(self.control.take());
        match self.unmount_state.load(Ordering::SeqCst) {
            control::UNMOUNT_CLEAN => {
                let _ = self.session.umount_and_join();
                Ok(false)
            }
            control::UNMOUNT_LAZY => {
                let _ = self.session.umount_and_join();
                Ok(true)
            }
            _ => match strict_unmount(mountpoint)? {
                StrictUnmount::Clean => {
                    let _ = self.session.umount_and_join();
                    Ok(false)
                }
                StrictUnmount::Busy(_) => {
                    force_unmount(mountpoint)?;
                    let _ = self.session.umount_and_join();
                    Ok(true)
                }
            },
        }
    }
}

/// 挂上。给了 `control`（写时复制时）就按候选路径绑定控制套接字并把层身份写进 FUSE `FSName`。
pub(crate) fn mount(
    layers: Layers,
    mountpoint: &Path,
    recorder: Arc<Recorder>,
    control: Option<ControlConfig<'_>>,
) -> Result<Session> {
    let fs = Fs::new(layers, recorder);
    let (layers, nodes, files) = (fs.layers.clone(), fs.nodes.clone(), fs.files.clone());
    let fsname = match &control {
        Some(cfg) => fsname_for_cow(&cfg.identity.layer_id, &cfg.identity.mount_id),
        None => fsname_for_run(&random_hex_id()),
    };
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName(fsname),
        MountOption::Subtype("aigit-readfs".into()),
        MountOption::DefaultPermissions,
    ];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    config.n_threads = Some(threads);
    config.clone_fd = true;
    let session = fuser::spawn_mount(fs, mountpoint, &config)
        .map_err(|e| Error::new("mount", format!("挂不上 {}：{e}", mountpoint.display())))?;
    let unmount_state = Arc::new(AtomicU8::new(control::UNMOUNT_ACTIVE));
    let control = match control {
        Some(cfg) => Some(control::serve_candidates(
            cfg.candidates,
            control::ControlContext {
                layer_path: cfg.layer_path.to_path_buf(),
                mountpoint: mountpoint.to_path_buf(),
                identity: cfg.identity,
                layers,
                nodes,
                files,
                notifier: session.notifier(),
                allow_stop: cfg.allow_stop,
                unmount_state: unmount_state.clone(),
            },
        )?),
        None => None,
    };
    Ok(Session {
        control,
        session,
        unmount_state,
    })
}
