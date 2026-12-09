//! Linux：用 FUSE 把目录照穿着挂出来。aigit-readfs 里所有只有 Linux 才有的代码都在这个目录里：
//! 这里管挂载、卸载、找残留；`fs.rs` 是照穿的文件系统，`ops.rs` 是它回答内核的每种请求。
//!
//! 挂载、卸载走 `fusermount3`（不要 root）。编号和路径的对应在 `../nodes.rs`，记录在
//! `../record.rs`。

mod control;
mod fs;
mod ops;

pub use control::request as control_request;

use crate::layers::Layers;
use crate::record::Recorder;
use crate::{Error, Result};
use fs::Fs;
use fuser::{BackgroundSession, Config, MountOption};
use std::fs::OpenOptions;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

fn unsupported(why: String) -> Error {
    Error::new("unsupported", why)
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

/// 建一个只有当前用户能进的目录（0700），并返回规范化路径。
pub fn create_private_dir(path: &Path) -> Result<PathBuf> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| crate::slots::io_error(parent, e))?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(crate::slots::io_error(path, e)),
    }
    let canon = std::fs::canonicalize(path).map_err(|e| crate::slots::io_error(path, e))?;
    if !canon.is_dir() {
        return Err(Error::new("io", format!("{} 不是目录", canon.display())));
    }
    Ok(canon)
}

/// 每个用户一份放挂载点的目录，只有自己能进。
/// 规范化路径：`$TMPDIR` 含符号链接时仍与 `/proc/self/mountinfo` 对得上。
pub fn base_dir() -> Result<PathBuf> {
    // SAFETY: geteuid 不会失败，也不碰内存。
    let uid = unsafe { libc::geteuid() };
    create_private_dir(&std::env::temp_dir().join(format!("aigit-readfs-{uid}")))
}

/// 兜底用的短路径目录（`/tmp/aigit-readfs-<uid>`），当层路径和 `$TMPDIR` 都超过 Unix 套接字上限时用。
pub fn short_control_dir() -> Result<PathBuf> {
    // SAFETY: geteuid 不会失败，也不碰内存。
    let uid = unsafe { libc::geteuid() };
    create_private_dir(&PathBuf::from(format!("/tmp/aigit-readfs-{uid}")))
}

fn parse_mountpoints(info: &[u8]) -> impl Iterator<Item = PathBuf> + '_ {
    info.split(|&b| b == b'\n')
        .filter_map(|line| line.split(|&b| b == b' ').nth(4))
        .map(|field| path_from_bytes(&unescape(field)))
}

/// `/proc/self/mountinfo` 里属于当前用户的 `fuse.aigit-readfs` 挂载点。
fn parse_readfs_mounts(info: &[u8], uid: u32) -> Vec<PathBuf> {
    let want_uid = format!("user_id={uid}");
    let mut out = Vec::new();
    for line in info.split(|&b| b == b'\n') {
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        let Some(mp) = fields.get(4) else { continue };
        let Some(sep) = fields.iter().skip(6).position(|f| *f == b"-") else {
            continue;
        };
        let sep = sep + 6;
        if fields.get(sep + 1) != Some(&b"fuse.aigit-readfs".as_slice()) {
            continue;
        }
        if let Some(opts) = fields.get(sep + 3) {
            let mut uid_opt = opts
                .split(|&b| b == b',')
                .filter(|o| o.starts_with(b"user_id="));
            if let Some(found) = uid_opt.next()
                && found != want_uid.as_bytes()
            {
                continue;
            }
        }
        out.push(path_from_bytes(&unescape(mp)));
    }
    out.sort();
    out.dedup();
    out
}

/// 用 `statfs` 探测断连（`ENOTCONN`）：不能用 `lstat`，写时复制根节点的属性在内核缓存 60 秒，
/// 强杀后 60 秒内 `lstat` 会命中缓存返回成功，而 `statfs` 不缓存且不污染 `Recorder`。
fn is_enotconn(path: &Path) -> bool {
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut buf: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` 是以 0 结尾的有效 C 字符串，`buf` 可写。
    let rc = unsafe { libc::statfs(c.as_ptr(), &mut buf) };
    rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOTCONN)
}

/// `mountpoint` 是不是一个已断连（进程被强杀、`ENOTCONN`）的 `aigit-readfs` 残留挂载。
pub fn is_dead_readfs_mount(mountpoint: &Path) -> Result<bool> {
    let info = std::fs::read("/proc/self/mountinfo")
        .map_err(|e| crate::slots::io_error(Path::new("/proc/self/mountinfo"), e))?;
    // SAFETY: geteuid 不会失败，也不碰内存。
    let uid = unsafe { libc::geteuid() };
    let ours = parse_readfs_mounts(&info, uid)
        .into_iter()
        .any(|p| p == mountpoint);
    Ok(ours && is_enotconn(mountpoint))
}

/// 所有挂在指定路径（不在 `aigit-readfs-<uid>` 槽位目录下）且已断连的 `aigit-readfs` 残留挂载。
pub fn dead_explicit_mounts() -> Result<Vec<PathBuf>> {
    let info = std::fs::read("/proc/self/mountinfo")
        .map_err(|e| crate::slots::io_error(Path::new("/proc/self/mountinfo"), e))?;
    // SAFETY: geteuid 不会失败，也不碰内存。
    let uid = unsafe { libc::geteuid() };
    Ok(parse_readfs_mounts(&info, uid)
        .into_iter()
        .filter(|mp| !crate::slots::is_slot_mountpoint(mp) && is_enotconn(mp))
        .collect())
}

/// `/proc/self/mountinfo` 里有没有挂在 `mountpoint` 上的。
pub fn is_mounted(mountpoint: &Path) -> Result<bool> {
    let info = std::fs::read("/proc/self/mountinfo")
        .map_err(|e| crate::slots::io_error(Path::new("/proc/self/mountinfo"), e))?;
    Ok(parse_mountpoints(&info).any(|p| p == mountpoint))
}

/// `/proc/self/mountinfo` 里挂在 `base` 下的全部挂载点（单次读完）。
pub fn mounted_under(base: &Path) -> Result<Vec<PathBuf>> {
    let info = std::fs::read("/proc/self/mountinfo")
        .map_err(|e| crate::slots::io_error(Path::new("/proc/self/mountinfo"), e))?;
    let mut found: Vec<PathBuf> = parse_mountpoints(&info)
        .filter(|p| p.parent() == Some(base))
        .collect();
    found.sort();
    found.dedup();
    Ok(found)
}

/// mountinfo 把空格等写成 `\040` 这样的八进制。
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let oct = field
            .get(i + 1..i + 4)
            .filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match (field[i], oct) {
            (b'\\', Some(d)) => {
                out.push(
                    d.iter()
                        .fold(0u8, |acc, c| acc.wrapping_mul(8) + (c - b'0')),
                );
                i += 4;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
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
    use std::os::unix::fs::MetadataExt;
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

/// 叫停的信号：`SIGINT`、`SIGTERM`、`SIGHUP`。
fn stop_signals() -> libc::sigset_t {
    // SAFETY: sigemptyset/sigaddset 只写这个本地的集合。
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaddset(&mut set, sig);
        }
        set
    }
}

/// 挡住叫停的信号，留给 [`wait_stop_signal`] 收。要在起别的线程之前调，它们照样挡着。
pub fn block_stop_signals() -> Result<()> {
    let set = stop_signals();
    // SAFETY: `set` 是合法的信号集合，不要旧的。
    let rc = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) };
    if rc != 0 {
        return Err(Error::new("io", format!("挡不住信号：{rc}")));
    }
    Ok(())
}

/// 等到收到叫停的信号，返回信号号。
pub fn wait_stop_signal() -> Result<i32> {
    let set = stop_signals();
    let mut sig = 0;
    // SAFETY: `set` 合法，`sig` 可写。
    let rc = unsafe { libc::sigwait(&set, &mut sig) };
    if rc != 0 {
        return Err(Error::new("io", format!("等信号失败：{rc}")));
    }
    Ok(sig)
}

/// 非阻塞取走一个待处理的叫停信号；没有则返回 `None`。
pub fn try_take_stop_signal() -> Option<i32> {
    let set = stop_signals();
    let ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `set`、`ts` 均合法；info 指针可为 null。
    let rc = unsafe { libc::sigtimedwait(&set, std::ptr::null_mut(), &ts) };
    (rc > 0).then_some(rc)
}

/// 标准输入是不是终端（TTY）。交互终端里保留前台进程组，非交互时给子命令建独立进程组。
pub fn stdin_is_tty() -> bool {
    // SAFETY: isatty 只查询 fd 属性，无内存副作用。
    unsafe { libc::isatty(libc::STDIN_FILENO) != 0 }
}

/// 为子进程配置信号屏蔽字与独立进程组（`exec` 前生效）。
pub fn prepare_child(cmd: &mut Command, unblock_stop: bool, own_pgrp: bool) {
    use std::os::unix::process::CommandExt;
    if own_pgrp {
        cmd.process_group(0);
    }
    if unblock_stop {
        let set = stop_signals();
        // SAFETY: `sigprocmask` 是 POSIX 异步信号安全函数，只读局部拷贝的 `set`。
        unsafe {
            cmd.pre_exec(move || {
                if libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

/// 给子进程或整个子进程组转发信号（`sig <= 0` 或非正 PID 时忽略）。
pub fn send_signal(pid: u32, sig: i32, pgrp: bool) {
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
        && sig > 0
    {
        let target = if pgrp { -pid } else { pid };
        // SAFETY: 向已确认的子进程或子进程组发信号。
        unsafe {
            libc::kill(target, sig);
        }
    }
}

/// 进程组 `pid` 里是否还有活着的进程。
pub fn pgrp_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: 信号 0 只探测进程组存在性，不发送真实信号。
    let rc = unsafe { libc::kill(-pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// 让后台守护子进程建独立会话（`setsid`），不随调用方终端退出收到 `SIGHUP`。
pub fn prepare_detached(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `setsid` 是 POSIX 异步信号安全函数，无内存访问。
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// 强杀信号号（`SIGKILL`）。
pub const SIGKILL: i32 = libc::SIGKILL;

pub struct Session {
    // 先停收命令，再卸载。
    control: Option<control::Control>,
    session: BackgroundSession,
}

/// 挂上。给了 `control`（写时复制时）就在那里收换下层的命令；`allow_stop` 为真时也收停止命令。
pub fn mount(
    layers: Layers,
    mountpoint: &Path,
    recorder: Arc<Recorder>,
    control: Option<&Path>,
    allow_stop: bool,
) -> Result<Session> {
    let fs = Fs::new(layers, recorder);
    let (layers, nodes, files) = (fs.layers.clone(), fs.nodes.clone(), fs.files.clone());
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName("aigit-readfs".into()),
        MountOption::Subtype("aigit-readfs".into()),
        MountOption::DefaultPermissions,
    ];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    config.n_threads = Some(threads);
    config.clone_fd = true;
    let session = fuser::spawn_mount(fs, mountpoint, &config)
        .map_err(|e| Error::new("mount", format!("挂不上 {}：{e}", mountpoint.display())))?;
    let control = match control {
        Some(path) => Some(control::serve(
            path,
            layers,
            nodes,
            files,
            session.notifier(),
            allow_stop,
        )?),
        None => None,
    };
    Ok(Session { control, session })
}

impl Session {
    /// 卸载；有进程还在用、只能懒卸载时返回 `true`。
    pub fn unmount(mut self, mountpoint: &Path) -> Result<bool> {
        drop(self.control.take());
        match self.session.umount_and_join() {
            Ok(()) => Ok(false),
            Err(_) if !is_mounted(mountpoint)? => Ok(true),
            Err(_) => force_unmount(mountpoint).map(|()| true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountinfo_escapes_and_filtering() {
        assert_eq!(unescape(br"/tmp/a\040b"), b"/tmp/a b");
        assert_eq!(unescape(br"/tmp/x\\y"), br"/tmp/x\\y");
        assert_eq!(unescape(b"/plain"), b"/plain");

        let sample = b"1 0 0:1 / /tmp/base/dir-1 rw - fuse.aigit-readfs aigit-readfs rw\n\
                       2 0 0:2 / /tmp/base/dir\\0402 rw - fuse.aigit-readfs aigit-readfs rw\n\
                       3 0 0:3 / /tmp/base/dir-1/nested rw - fuse.aigit-readfs aigit-readfs rw\n\
                       4 0 0:4 / /tmp/other/dir-3 rw - fuse.aigit-readfs aigit-readfs rw\n";
        let base = Path::new("/tmp/base");
        let under: Vec<PathBuf> = parse_mountpoints(sample)
            .filter(|p| p.parent() == Some(base))
            .collect();
        assert_eq!(
            under,
            vec![
                PathBuf::from("/tmp/base/dir-1"),
                PathBuf::from("/tmp/base/dir 2")
            ]
        );

        let mixed = b"1 0 0:1 / /work/w1 rw shared:1 - fuse.aigit-readfs aigit-readfs rw,user_id=1000,group_id=1000\n\
                      2 0 0:2 / /work/w2 rw - fuse.aigit-readfs aigit-readfs rw,user_id=2000\n\
                      3 0 0:3 / /work/ext rw - ext4 /dev/sda1 rw\n\
                      4 0 0:4 / /work/w\\0403 rw master:2 shared:3 - fuse.aigit-readfs aigit-readfs rw,user_id=1000\n";
        assert_eq!(
            parse_readfs_mounts(mixed, 1000),
            vec![PathBuf::from("/work/w 3"), PathBuf::from("/work/w1")]
        );
    }

    fn rename_exchange(a: &Path, b: &Path) -> std::io::Result<()> {
        let a = std::ffi::CString::new(a.as_os_str().as_bytes()).unwrap();
        let b = std::ffi::CString::new(b.as_os_str().as_bytes()).unwrap();
        // SAFETY: 两个路径都是以 0 结尾的有效 C 字符串。
        let rc = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                a.as_ptr(),
                libc::AT_FDCWD,
                b.as_ptr(),
                libc::RENAME_EXCHANGE,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    #[test]
    fn concurrent_rename_exchange_over_fuse() {
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicBool, Ordering};

        if let Err(e) = crate::check() {
            eprintln!("跳过 concurrent_rename_exchange_over_fuse：{}", e.message);
            return;
        }
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            std::env::temp_dir().join(format!("aigit-readfs-p0-exchange-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        for (rel, body) in [
            ("c1/a", "C1_A"),
            ("c1/b", "C1_B"),
            ("c2/c", "C2_C"),
            ("c2/d", "C2_D"),
            ("d1/f1", "F1"),
            ("d2/f2", "F2"),
            ("same.txt", "SAME"),
        ] {
            let p = dir.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
        }

        let mount = crate::Mount::new(&dir.0).unwrap();
        let mp = mount.mountpoint().to_path_buf();
        let read = |rel: &str| std::fs::read_to_string(mp.join(rel)).unwrap();

        // 同路径改名不该把节点从编号表里解绑；带子文件的目录对调后子路径跟着换。
        assert_eq!(read("same.txt"), "SAME");
        std::fs::rename(mp.join("same.txt"), mp.join("same.txt")).unwrap();
        assert_eq!(read("same.txt"), "SAME");
        assert_eq!((read("d1/f1"), read("d2/f2")), ("F1".into(), "F2".into()));
        rename_exchange(&mp.join("d1"), &mp.join("d2")).unwrap();
        assert_eq!((read("d1/f2"), read("d2/f1")), ("F2".into(), "F1".into()));

        // 多线程并发跨目录 RENAME_EXCHANGE + 并发读：绝不串目录、不报 ENOENT/EIO。
        let start = Arc::new(Barrier::new(4));
        let done = Arc::new(AtomicBool::new(false));
        let spawn_ex = |a: &'static str, b: &'static str| {
            let (mp, start) = (mp.clone(), Arc::clone(&start));
            std::thread::spawn(move || {
                start.wait();
                for _ in 0..1000 {
                    rename_exchange(&mp.join(a), &mp.join(b)).unwrap();
                }
            })
        };
        let spawn_rd = |paths: [&'static str; 2], ok: [&'static str; 2]| {
            let (mp, start, done) = (mp.clone(), Arc::clone(&start), Arc::clone(&done));
            std::thread::spawn(move || {
                start.wait();
                while !done.load(Ordering::Relaxed) {
                    for p in paths {
                        let s = std::fs::read_to_string(mp.join(p))
                            .unwrap_or_else(|e| panic!("read {p} failed: {e}"));
                        assert!(ok.contains(&s.as_str()), "cross-dir read on {p}: {s:?}");
                    }
                }
            })
        };

        let ex1 = spawn_ex("c1/a", "c1/b");
        let ex2 = spawn_ex("c2/c", "c2/d");
        let rd1 = spawn_rd(["c1/a", "c1/b"], ["C1_A", "C1_B"]);
        let rd2 = spawn_rd(["c2/c", "c2/d"], ["C2_C", "C2_D"]);
        ex1.join().unwrap();
        ex2.join().unwrap();
        done.store(true, Ordering::Relaxed);
        rd1.join().unwrap();
        rd2.join().unwrap();
        mount.unmount().unwrap();
    }
}
