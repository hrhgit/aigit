//! 写时复制挂着的时候收命令：换下层（`docs/plus/cow/follow.md`）与停下挂载。
//!
//! 关键约束：
//! - S13：每次请求必须携带与活挂载一致的层/挂载身份（`layer_id`/`mount_id`/层与锁 inode），核不上即拒；
//! - S14：`stop` 先尝试严格卸载（`fusermount3 -u`），遇占用默认报 `busy` 并列出占用者且保持守护存活；
//!   仅 `lazy: true` 时回退懒卸载并如实回传 `lazy_unmount`；
//! - S17：使用 `eventfd` 唤醒 `poll` 循环，`Control::drop` 永不依赖文件系统路径、永不死锁；
//! - S18：连接前校验控制套接字及其父目录的符号链接、属主与权限；
//! - M17：绑定遇 `EOPNOTSUPP` 等自动回退到候选临时目录，并提供死 `.ctl` 清理。

use super::fs::{OpenFiles, active_upper_write_paths};
use super::holders::{find_mount_holders, format_holders};
use super::{StrictUnmount, dev_ino_path, force_unmount, strict_unmount};
use crate::cow::decode_path_hex;
use crate::identity::{MountIdentity, identity_matches};
use crate::layers::{Cow, Layers, SwapHooks, Swapped};
use crate::nodes::{Nodes, ROOT};
use crate::{Error, Result};
use fuser::{INodeNo, Notifier};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// 挂载期间刷新下层 `last_used` 的默认间隔（30 分钟）；测试可通过环境变量缩短。
const DEFAULT_TOUCH_INTERVAL_MS: i32 = 30 * 60 * 1000;

/// 共享给 `Session::unmount` 的卸载状态。
pub(crate) const UNMOUNT_ACTIVE: u8 = 0;
pub(crate) const UNMOUNT_CLEAN: u8 = 1;
pub(crate) const UNMOUNT_LAZY: u8 = 2;

fn touch_interval_ms() -> i32 {
    std::env::var("AIGIT_READFS_TOUCH_INTERVAL_MS")
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(DEFAULT_TOUCH_INTERVAL_MS)
}

/// 传给控制线程的上下文。
pub(crate) struct ControlContext {
    pub layer_path: PathBuf,
    pub mountpoint: PathBuf,
    pub identity: MountIdentity,
    pub layers: Arc<Layers>,
    pub nodes: Arc<Nodes>,
    pub files: OpenFiles,
    pub notifier: Notifier,
    pub allow_stop: bool,
    pub unmount_state: Arc<AtomicU8>,
}

/// 收命令的线程。丢掉时经 `eventfd` 立刻停下并删掉自己的套接字（S17）。
pub struct Control {
    path: PathBuf,
    socket_dev_ino: Option<(u64, u64)>,
    wake_fd: RawFd,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Control {
    /// 实际绑定的控制套接字路径（可能经 M17 回退到私有临时目录）。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn is_socket_unsupported(e: &std::io::Error) -> bool {
    if e.kind() == ErrorKind::Unsupported {
        return true;
    }
    matches!(
        e.raw_os_error(),
        Some(libc::EOPNOTSUPP | libc::ENOSYS | libc::EROFS | libc::ENAMETOOLONG | libc::EINVAL)
    )
}

fn test_forces_socket_unsupported(path: &Path) -> bool {
    let Ok(prefix) = std::env::var("AIGIT_READFS_TEST_SOCKET_UNSUPPORTED_PREFIX") else {
        return false;
    };
    !prefix.is_empty() && path.starts_with(Path::new(&prefix))
}

fn bind_first_supported(candidates: &[PathBuf]) -> Result<(PathBuf, UnixListener)> {
    let mut last_err: Option<Error> = None;
    for path in candidates {
        if test_forces_socket_unsupported(path) {
            last_err = Some(Error::new(
                "io",
                format!("{}：测试注入不支持 Unix 套接字", path.display()),
            ));
            continue;
        }
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() {
                return Err(Error::new(
                    "io",
                    format!("控制套接字路径 {} 是符号链接，拒绝覆盖", path.display()),
                ));
            }
            let _ = std::fs::remove_file(path);
        }
        match UnixListener::bind(path) {
            Ok(listener) => return Ok((path.clone(), listener)),
            Err(e) if is_socket_unsupported(&e) => {
                last_err = Some(crate::slots::io_error(path, e));
                continue;
            }
            Err(e) => return Err(crate::slots::io_error(path, e)),
        }
    }
    Err(last_err.unwrap_or_else(|| Error::new("io", "没有可用的控制套接字路径")))
}

/// 按候选顺序绑定控制套接字（遇 `EOPNOTSUPP` 自动回退，M17）并启动处理线程。
pub(crate) fn serve_candidates(candidates: &[PathBuf], ctx: ControlContext) -> Result<Control> {
    let (path, listener) = bind_first_supported(candidates)?;
    let socket_dev_ino = dev_ino_path(&path).ok();
    let _ = listener.set_nonblocking(true);

    // SAFETY: eventfd 参数有效，不碰指针。
    let wake_fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if wake_fd < 0 {
        let e = std::io::Error::last_os_error();
        let _ = std::fs::remove_file(&path);
        return Err(Error::new("io", format!("创建 eventfd 失败：{e}")));
    }

    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let timeout_ms = touch_interval_ms();
    let thread = std::thread::spawn(move || {
        serve_loop(listener, wake_fd, flag, timeout_ms, ctx);
    });
    Ok(Control {
        path,
        socket_dev_ino,
        wake_fd,
        stop,
        thread: Some(thread),
    })
}

fn serve_loop(
    listener: UnixListener,
    wake_fd: RawFd,
    flag: Arc<AtomicBool>,
    timeout_ms: i32,
    ctx: ControlContext,
) {
    let listener_fd = listener.as_raw_fd();
    while !flag.load(Ordering::SeqCst) {
        let mut pfds = [
            libc::pollfd {
                fd: listener_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pfds` 是栈上长度为 2 的有效 `pollfd` 数组。
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
        if flag.load(Ordering::SeqCst) || (pfds[1].revents & libc::POLLIN) != 0 {
            break;
        }
        if rc == 0 {
            ctx.layers.touch_lower();
            continue;
        }
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if (pfds[0].revents & libc::POLLIN) != 0 {
            match listener.accept() {
                Ok((conn, _)) => {
                    let _ = conn.set_nonblocking(false);
                    let _ = answer(conn, &ctx);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
                Err(_) => break,
            }
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let one: u64 = 1;
        // SAFETY: 向有效的 eventfd 写入 8 字节唤醒 `poll`，绝不依赖文件系统路径（S17）。
        unsafe {
            let _ = libc::write(
                self.wake_fd,
                (&one as *const u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            );
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // SAFETY: 线程已结束，此处独占关闭 wake_fd。
        unsafe {
            libc::close(self.wake_fd);
        }
        if let Some(want) = self.socket_dev_ino {
            if dev_ino_path(&self.path).ok() == Some(want) {
                let _ = std::fs::remove_file(&self.path);
            }
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn verify_request_identity(req: &Value, ctx: &ControlContext) -> Result<()> {
    let Some(id_val) = req.get("identity") else {
        return Err(Error::new(
            "conflict",
            "控制请求缺少层身份信息，拒绝操作活挂载",
        ));
    };
    let req_id: MountIdentity = serde_json::from_value(id_val.clone())
        .map_err(|e| Error::new("usage", format!("控制请求里的身份格式非法：{e}")))?;
    if !identity_matches(&ctx.identity, &req_id) {
        return Err(Error::new(
            "conflict",
            "层目录身份与当前活挂载不匹配（可能是复制出来的层副本），拒绝操作",
        ));
    }
    Ok(())
}

fn answer(conn: UnixStream, ctx: &ControlContext) -> Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut line = String::new();
    BufReader::new(&conn)
        .read_line(&mut line)
        .map_err(|e| Error::new("io", e.to_string()))?;
    if line.trim().is_empty() {
        return Ok(());
    }
    let mut should_stop = false;
    let reply = match serde_json::from_str::<Value>(&line) {
        Ok(req) => match verify_request_identity(&req, ctx) {
            Err(e) => e.to_json(),
            Ok(()) if req["op"] == "stop" => handle_stop(&req, ctx, &mut should_stop),
            Ok(()) => swap(&req, ctx).unwrap_or_else(|e| e.to_json()),
        },
        Err(e) => Error::new("usage", format!("看不懂的命令：{e}")).to_json(),
    };
    let res = (&conn)
        .write_all(format!("{reply}\n").as_bytes())
        .map_err(|e| Error::new("io", e.to_string()));
    if should_stop {
        super::send_signal(std::process::id(), libc::SIGTERM, false);
    }
    res
}

fn handle_stop(req: &Value, ctx: &ControlContext, should_stop: &mut bool) -> Value {
    if !ctx.allow_stop {
        return Error::new(
            "unsupported",
            "这个挂载不是由 cow mount 守护的，不能经控制套接字停下",
        )
        .to_json();
    }
    let lazy = req["lazy"].as_bool().unwrap_or(false);
    // 遇瞬时 `delayed_fput` 或刚退出子进程导致 `EBUSY` 且无可见占用者时，短重试几次；
    // 一旦存在真实占用者立刻返回 `busy` 并列出占用者，绝不静默懒卸载（S14）。
    let mut attempt = 0u32;
    let busy_info = loop {
        match strict_unmount(&ctx.mountpoint) {
            Ok(StrictUnmount::Clean) => {
                ctx.unmount_state.store(UNMOUNT_CLEAN, Ordering::SeqCst);
                *should_stop = true;
                return json!({
                    "ok": true,
                    "stopping": true,
                    "lazy_unmount": false,
                    "pid": std::process::id(),
                });
            }
            Ok(StrictUnmount::Busy(why)) => {
                if lazy {
                    break (why, Vec::new());
                }
                let holders = find_mount_holders(&ctx.mountpoint);
                if holders.is_empty() && attempt < 5 {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(40));
                    continue;
                }
                break (why, holders);
            }
            Err(e) => return e.to_json(),
        }
    };
    let (why, holders) = busy_info;
    if !lazy {
        let detail = format_holders(&holders);
        let msg = if detail.is_empty() {
            format!(
                "挂载点 {} 正被占用，未卸载（{}）；请先关闭占用进程，或加 --lazy 强行懒卸载",
                ctx.mountpoint.display(),
                why
            )
        } else {
            format!(
                "挂载点 {} 正被占用，未卸载（{}）；请先关闭占用进程，或加 --lazy 强行懒卸载",
                ctx.mountpoint.display(),
                detail
            )
        };
        return json!({
            "ok": false,
            "error": "busy",
            "message": msg,
            "holders": holders,
        });
    }
    match force_unmount(&ctx.mountpoint) {
        Ok(()) => {
            ctx.unmount_state.store(UNMOUNT_LAZY, Ordering::SeqCst);
            *should_stop = true;
            json!({
                "ok": true,
                "stopping": true,
                "lazy_unmount": true,
                "pid": std::process::id(),
            })
        }
        Err(e) => e.to_json(),
    }
}

fn decode_path_field(req: &Value, raw_key: &str, str_key: &str) -> Result<Option<PathBuf>> {
    if let Some(hex) = req[raw_key].as_str() {
        return Ok(Some(decode_path_hex(hex)?));
    }
    Ok(req[str_key].as_str().map(PathBuf::from))
}

fn decode_path_list(req: &Value, raw_key: &str, str_key: &str) -> Result<Vec<PathBuf>> {
    if let Some(arr) = req[raw_key].as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            if let Some(hex) = v.as_str() {
                out.push(decode_path_hex(hex)?);
            }
        }
        return Ok(out);
    }
    Ok(req[str_key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str().map(PathBuf::from))
        .collect())
}

struct InvalPlan {
    entries: BTreeSet<(u64, OsString)>,
    inodes: BTreeSet<u64>,
}

fn swap(req: &Value, ctx: &ControlContext) -> Result<Value> {
    if req["op"] != "swap" {
        return Err(Error::new("usage", format!("不认得的命令：{}", req["op"])));
    }
    // 若活挂载期间层目录被移走，拒绝在线换下层，防止操作写错路径（M14）。
    let cur_dev_ino = dev_ino_path(&ctx.layer_path).ok();
    if cur_dev_ino != Some((ctx.identity.layer_dev, ctx.identity.layer_ino)) {
        return Err(Error::new(
            "conflict",
            format!(
                "层目录 {} 已不在原位置（可能被移动），拒绝在线换下层",
                ctx.layer_path.display()
            ),
        ));
    }
    let start = Instant::now();
    let lower = decode_path_field(req, "lower_raw", "lower")?.unwrap_or_default();
    let old = decode_path_field(req, "old_raw", "old")?;
    let paths = decode_path_list(req, "paths_raw", "paths")?;
    let rebase_paths = decode_path_list(req, "rebase_paths_raw", "rebase_paths")?;

    let (swapped, inval) = crate::cow::swap_in_with(
        &ctx.layers,
        &lower,
        old.as_deref(),
        &paths,
        &rebase_paths,
        SwapHooks {
            active_writes: || active_upper_write_paths(&ctx.files, &ctx.nodes),
            on_switched: |layers: &Layers, cow: &Cow, old_dir: &Path, plan: &Swapped| {
                collect_and_unbind_locked(layers, cow, old_dir, &paths, plan, &ctx.nodes)
            },
        },
    )?;
    let swap_ms = start.elapsed().as_secs_f64() * 1000.0;
    let invalidated = flush_invalidations(inval, &ctx.notifier);
    Ok(json!({
        "ok": true, "mounted": true, "lower": lower.display().to_string(),
        "dropped": swapped.dropped, "unwhited": swapped.unwhited,
        "invalidated": invalidated, "swap_ms": swap_ms,
        "ms": start.elapsed().as_secs_f64() * 1000.0,
    }))
}

fn collect_and_unbind_locked(
    layers: &Layers,
    cow: &Cow,
    old_dir: &Path,
    must_update: &[PathBuf],
    plan: &Swapped,
    nodes: &Nodes,
) -> InvalPlan {
    let mut inodes = BTreeSet::new();
    let mut entries = BTreeSet::new();
    let mut seen_ancestors: HashSet<PathBuf> = HashSet::new();

    let touched: BTreeSet<&Path> = must_update
        .iter()
        .chain(plan.dropped.iter())
        .chain(plan.unwhited.iter())
        .map(PathBuf::as_path)
        .collect();

    let mut anc_to_unbind: Vec<PathBuf> = Vec::new();
    for &rel in &touched {
        for anc in rel
            .ancestors()
            .skip(1)
            .filter(|a| !a.as_os_str().is_empty())
        {
            if !seen_ancestors.insert(anc.to_path_buf()) {
                continue;
            }
            let new_is_dir = layers
                .locate_unlocked(cow, anc)
                .is_ok_and(|(_, m, _)| m.is_dir());
            let old_was_dir = old_dir
                .join(anc)
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir())
                || std::fs::symlink_metadata(layers.upper_root().join(anc))
                    .is_ok_and(|m| m.is_dir());
            if let Some(ino) = nodes.known(anc) {
                inodes.insert(ino);
            }
            if old_was_dir && new_is_dir {
                continue;
            }
            record_parent_entry(anc, nodes, &mut entries, &mut inodes);
            if !new_is_dir {
                anc_to_unbind.push(anc.to_path_buf());
            }
        }
    }

    let mut unbind_single: Vec<&Path> = Vec::new();
    let mut unbind_tree: Vec<&Path> = Vec::new();
    for &rel in &touched {
        if let Some(ino) = nodes.known(rel) {
            inodes.insert(ino);
        }
        record_parent_entry(rel, nodes, &mut entries, &mut inodes);
        let old_is_dir = old_dir
            .join(rel)
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir());
        let new_is_dir = layers
            .locate_unlocked(cow, rel)
            .is_ok_and(|(_, m, _)| m.is_dir());
        if old_is_dir || new_is_dir {
            unbind_tree.push(rel);
        } else {
            unbind_single.push(rel);
        }
    }

    for anc in anc_to_unbind {
        nodes.remove_subtree(&anc);
    }
    for rel in unbind_tree {
        nodes.remove_subtree(rel);
    }
    for rel in unbind_single {
        nodes.remove(rel);
    }

    InvalPlan { entries, inodes }
}

fn record_parent_entry(
    at: &Path,
    nodes: &Nodes,
    entries: &mut BTreeSet<(u64, OsString)>,
    inodes: &mut BTreeSet<u64>,
) {
    let parent = at.parent().unwrap_or(Path::new(""));
    let parent_ino = if parent.as_os_str().is_empty() {
        Some(ROOT)
    } else {
        nodes.known(parent)
    };
    if let (Some(ino), Some(name)) = (parent_ino, at.file_name()) {
        entries.insert((ino, name.to_os_string()));
        inodes.insert(ino);
    }
}

fn flush_invalidations(plan: InvalPlan, notifier: &Notifier) -> usize {
    let mut told = 0;
    for (parent, name) in &plan.entries {
        told += usize::from(notifier.inval_entry(INodeNo(*parent), name).is_ok());
    }
    for ino in plan.inodes {
        told += usize::from(notifier.inval_inode(INodeNo(ino), 0, 0).is_ok());
    }
    told
}
