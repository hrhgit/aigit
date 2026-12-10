//! Linux：用 FUSE 把目录照穿着挂出来。aigit-readfs 里所有只有 Linux 才有的代码都在这个目录里：
//! 这里管挂载、卸载、基础平台原语；`security.rs` 统一校验私有目录与套接字；
//! `mountinfo.rs` 读挂载表快照与复用线程探活；`holders.rs` 按 `st_dev` 查占用进程；
//! `signal.rs` 管信号；`control.rs` 管控制套接字；`fs.rs` 和 `ops.rs` 是照穿与写时复制文件系统。

mod control;
mod control_client;
mod fs;
pub(crate) mod holders;
mod mountinfo;
mod ops;
mod security;
mod signal;
#[cfg(test)]
mod tests;

pub use control_client::{
    cleanup_dead_socket_file, cleanup_dead_sockets, request as control_request,
};
pub use mountinfo::{MountTable, is_enotconn_timeout, is_mounted};
pub use security::create_private_dir;
pub use signal::{
    SIGKILL, block_stop_signals, pgrp_alive, prepare_child, prepare_detached, send_signal,
    stdin_is_tty, try_take_stop_signal, wait_stop_signal,
};

use crate::identity::{MountIdentity, fsname_for_cow, fsname_for_run, random_hex_id};
use crate::layers::Layers;
use crate::record::Recorder;
use crate::teardown::{How, unmount_fuse};
use crate::{Error, Result, StopReason};
use fs::Fs;
use fuser::{BackgroundSession, Config, MountOption};
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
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

/// 这些硬链接错误说明底层文件系统或挂载边界不支持硬链接，退化为全量写入并只告警一次（C12）。
pub fn is_hardlink_degraded(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::Unsupported | ErrorKind::PermissionDenied
    ) || matches!(
        e.raw_os_error(),
        Some(libc::EXDEV | libc::EOPNOTSUPP | libc::ENOSYS | libc::EPERM)
    )
}

/// 正常的逐文件回退（源文件缺失或链接数达上限 `EMLINK`），静默回退写入即可（C12）。
pub fn is_hardlink_benign_fallback(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(libc::EMLINK)
}

/// 每个用户一份放挂载点的目录，只有自己能进（经 S18 严格校验）。
pub fn base_dir() -> Result<PathBuf> {
    let uid = security::current_uid();
    create_private_dir(&std::env::temp_dir().join(format!("aigit-readfs-{uid}")))
}

/// 兜底用的短路径目录（`/tmp/aigit-readfs-<uid>`），同样经 S18 严格校验。
pub fn short_control_dir() -> Result<PathBuf> {
    let uid = security::current_uid();
    create_private_dir(&PathBuf::from(format!("/tmp/aigit-readfs-{uid}")))
}

/// 跨 `$TMPDIR` 共用的挂载点清理锁目录（S15）：放在经 S18 校验的 `/tmp/aigit-readfs-<uid>/clean-locks`。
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

/// 严格卸载（`fusermount3 -u` 不加 `-z`）：遇忙在收尾时间（`RELEASE_SETTLE`）内翻倍退避重试，
/// 给内核异步释放留出窗口；到时仍忙才返回 `Busy` 且不动挂载点（S14）。
pub fn strict_unmount(mountpoint: &Path) -> Result<StrictUnmount> {
    let prog = fusermount().ok_or_else(|| unsupported("找不到 fusermount3".into()))?;
    match crate::timeouts::wait_release(|| try_strict_unmount_once(&prog, mountpoint))? {
        crate::timeouts::Settle::Ready(()) => Ok(StrictUnmount::Clean),
        crate::timeouts::Settle::Busy(stderr) => Ok(StrictUnmount::Busy(stderr)),
    }
}

fn try_strict_unmount_once(
    prog: &Path,
    mountpoint: &Path,
) -> Result<crate::timeouts::Settle<(), String>> {
    let out = Command::new(prog)
        .args(["-u", "--"])
        .arg(mountpoint)
        .output()
        .map_err(|e| crate::slots::io_error(prog, e))?;
    if out.status.success() || !is_mounted(mountpoint)? {
        return Ok(crate::timeouts::Settle::Ready(()));
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Ok(crate::timeouts::Settle::Busy(stderr))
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

impl<'a> ControlConfig<'a> {
    pub(crate) fn new(
        candidates: &'a [PathBuf],
        layer_path: &'a Path,
        identity: MountIdentity,
        allow_stop: bool,
    ) -> Self {
        Self {
            candidates,
            layer_path,
            identity,
            allow_stop,
        }
    }
}

pub struct Session {
    // 先停收命令，再卸载。
    control: Option<control::Control>,
    session: BackgroundSession,
    unmount_state: Arc<AtomicU8>,
    stop_event_fd: Option<Arc<OwnedFd>>,
}

impl Session {
    /// 控制套接字实际绑定的路径（照穿挂载时为 `None`）。
    pub fn control_path(&self) -> Option<&Path> {
        self.control.as_ref().map(control::Control::path)
    }

    /// 等待控制端 `stop`（eventfd）或外部停止信号（signalfd），区分退出原因（C2）。
    pub fn wait_stop(&self) -> Result<StopReason> {
        match &self.stop_event_fd {
            Some(fd) => signal::wait_stop_or_event(fd.as_raw_fd()),
            None => signal::wait_stop_signal().map(StopReason::Signal),
        }
    }

    /// 卸载；进程退出或 `Drop` 时用 `How::Lazy`，如实回传是否懒卸载（C2）。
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
            _ => {
                let lazy = unmount_fuse(mountpoint, How::Lazy).map_err(|e| e.error)?;
                let _ = self.session.umount_and_join();
                Ok(lazy)
            }
        }
    }
}

/// 挂上。给了 `control`（写时复制时）就按候选路径绑定控制套接字并把层身份写进 FUSE `FSName`。
pub(crate) fn mount(
    layers: Arc<Layers>,
    mountpoint: &Path,
    recorder: Arc<Recorder>,
    control: Option<ControlConfig<'_>>,
) -> Result<Session> {
    let fs = Fs::new(layers, recorder);
    let (layers, nodes, files, dir_meta) = (
        fs.layers.clone(),
        fs.nodes.clone(),
        fs.files.clone(),
        fs.dir_meta.clone(),
    );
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
    // 挂上时 fusermount3 只给内核传了文件类型位（rootmode=040000，权限位 0000、uid/gid 0），
    // 内核根 inode 处于尚未刷过属性的占位态。必须在开放控制套接字接受并发 swap（其失效通知会推进
    // 根 inode 的 attr_version）之前同步触发一次无并发干扰的 FUSE_GETATTR(ROOT)，把真实目录属性
    // 写入内核缓存；否则 DefaultPermissions 下首次访问与 swap 失效交错时，内核 fuse_change_attributes
    // 按 attr_version 丢弃回复，fuse_permission 拿 040000 占位属性直接报 EACCES。
    if let Err(e) = std::fs::symlink_metadata(mountpoint) {
        let _ = unmount_fuse(mountpoint, How::Lazy);
        let _ = session.umount_and_join();
        return Err(Error::new(
            "mount",
            format!("刷新挂载点 {} 根属性失败：{e}", mountpoint.display()),
        ));
    }
    let unmount_state = Arc::new(AtomicU8::new(control::UNMOUNT_ACTIVE));
    let (control, stop_event_fd) = match control {
        Some(cfg) => {
            let ev = control::create_eventfd()?;
            let ctl = control::serve_candidates(
                cfg.candidates,
                control::ControlContext {
                    layer_path: cfg.layer_path.to_path_buf(),
                    mountpoint: mountpoint.to_path_buf(),
                    socket_path: PathBuf::new(),
                    identity: cfg.identity,
                    layers,
                    nodes,
                    files,
                    dir_meta,
                    notifier: session.notifier(),
                    allow_stop: cfg.allow_stop,
                    unmount_state: unmount_state.clone(),
                    stop_event_fd: ev.clone(),
                },
            )?;
            (Some(ctl), Some(ev))
        }
        None => (None, None),
    };
    Ok(Session {
        control,
        session,
        unmount_state,
        stop_event_fd,
    })
}
