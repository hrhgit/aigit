//! 写时复制挂着的时候收命令：换下层（`docs/plus/cow/follow.md`）与停下挂载。
//!
//! 换的时候拿着层的写锁查活跃写句柄（S7）、完成原子事务（S9）、解绑旧 inode 并收集失效项（S6/M6），
//! 放开锁以后再让内核丢掉对应路径的缓存：拿着锁去通知，内核在等的查找可能正卡在这把锁上。

use super::fs::{OpenFiles, active_upper_write_paths};
use crate::cow::decode_path_hex;
use crate::layers::{Cow, Layers, SwapHooks, Swapped};
use crate::nodes::{Nodes, ROOT};
use crate::{Error, Result};
use fuser::{INodeNo, Notifier};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// 挂载期间刷新下层 `last_used` 的默认间隔（30 分钟）；测试可通过环境变量缩短。
const DEFAULT_TOUCH_INTERVAL_MS: i32 = 30 * 60 * 1000;

fn touch_interval_ms() -> i32 {
    std::env::var("AIGIT_READFS_TOUCH_INTERVAL_MS")
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(DEFAULT_TOUCH_INTERVAL_MS)
}

/// 收命令的线程。丢掉时停下、删掉套接字。
pub struct Control {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// 开始在 `path` 上收命令。调用方拿着层目录的锁：那里原有的套接字是死掉的进程留下的。
/// `allow_stop` 为真时（`cow mount` 守护进程）接受 `{"op":"stop"}`，给自己发 `SIGTERM` 干净卸载。
pub fn serve(
    path: &Path,
    layers: Arc<Layers>,
    nodes: Arc<Nodes>,
    files: OpenFiles,
    notifier: Notifier,
    allow_stop: bool,
) -> Result<Control> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).map_err(|e| crate::slots::io_error(path, e))?;
    let _ = listener.set_nonblocking(true);
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let timeout_ms = touch_interval_ms();
    let thread = std::thread::spawn(move || {
        let fd = listener.as_raw_fd();
        while !flag.load(Ordering::SeqCst) {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` 是栈上单个有效的 `pollfd`。
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if flag.load(Ordering::SeqCst) {
                break;
            }
            if rc == 0 {
                layers.touch_lower();
                continue;
            }
            if rc < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            match listener.accept() {
                Ok((conn, _)) => {
                    let _ = conn.set_nonblocking(false);
                    let _ = answer(conn, &layers, &nodes, &files, &notifier, allow_stop);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(_) => break,
            }
        }
    });
    Ok(Control {
        path: path.to_path_buf(),
        stop,
        thread: Some(thread),
    })
}

impl Drop for Control {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.path);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn answer(
    conn: UnixStream,
    layers: &Layers,
    nodes: &Nodes,
    files: &OpenFiles,
    notifier: &Notifier,
    allow_stop: bool,
) -> Result<()> {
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
        Ok(req) if req["op"] == "stop" => {
            if allow_stop {
                should_stop = true;
                json!({"ok": true, "stopping": true, "pid": std::process::id()})
            } else {
                Error::new(
                    "unsupported",
                    "这个挂载不是由 cow mount 守护的，不能经控制套接字停下",
                )
                .to_json()
            }
        }
        Ok(req) => swap(&req, layers, nodes, files, notifier).unwrap_or_else(|e| e.to_json()),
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

fn swap(
    req: &Value,
    layers: &Layers,
    nodes: &Nodes,
    files: &OpenFiles,
    notifier: &Notifier,
) -> Result<Value> {
    if req["op"] != "swap" {
        return Err(Error::new("usage", format!("不认得的命令：{}", req["op"])));
    }
    let start = Instant::now();
    let lower = decode_path_field(req, "lower_raw", "lower")?.unwrap_or_default();
    let old = decode_path_field(req, "old_raw", "old")?;
    let paths = decode_path_list(req, "paths_raw", "paths")?;
    let rebase_paths = decode_path_list(req, "rebase_paths_raw", "rebase_paths")?;

    let (swapped, inval) = crate::cow::swap_in_with(
        layers,
        &lower,
        old.as_deref(),
        &paths,
        &rebase_paths,
        SwapHooks {
            active_writes: || active_upper_write_paths(files, nodes),
            on_switched: |layers: &Layers, cow: &Cow, old_dir: &Path, plan: &Swapped| {
                collect_and_unbind_locked(layers, cow, old_dir, &paths, plan, nodes)
            },
        },
    )?;
    let swap_ms = start.elapsed().as_secs_f64() * 1000.0;
    let invalidated = flush_invalidations(inval, notifier);
    Ok(json!({
        "ok": true, "mounted": true, "lower": lower.display().to_string(),
        "dropped": swapped.dropped, "unwhited": swapped.unwhited,
        "invalidated": invalidated, "swap_ms": swap_ms,
        "ms": start.elapsed().as_secs_f64() * 1000.0,
    }))
}

/// 在 `cow.op` 写锁内（下层已切换到 `new`）同步解绑旧 inode 并汇总需要发给内核的失效通知（S6/M6）：
/// - 对所有实际变动的路径（`must_update ∪ dropped ∪ unwhited`）先记下旧 `ino` 供内核失效，
///   再从 `Nodes` 解绑，使旧打开句柄停留在旧 `ino`、新 `lookup` 拿到全新 `ino`，
///   彻底杜绝双向页缓存污染、文件↔目录切换 `EIO` 与 `fstat` 错乱；
/// - 对祖先目录按路径去重（M6），仅对新增/消失/变类型的祖先通知 `inval_entry` 与父目录（含 `ROOT`）属性失效，
///   保持未变祖先目录的 dentry 缓存温热。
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

    // 1. 先检查并去重全部祖先目录（在解绑任何子节点前先查 `nodes.known`）。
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
            // 新增、消失或类型变化的祖先目录：必须使父目录（含 ROOT）项与属性失效。
            record_parent_entry(anc, nodes, &mut entries, &mut inodes);
            if !new_is_dir {
                anc_to_unbind.push(anc.to_path_buf());
            }
        }
    }

    // 2. 记录所有变动路径自身的失效项，并确定是否需要子树解绑。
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

    // 3. 在 `cow.op` 写锁内原子解绑旧 inode（新 `lookup` 必得全新 inode，S6）。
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

/// 问挂着层的进程。没有人在收（没挂着）时是 `None`。
pub fn request(path: &Path, req: &Value) -> Result<Option<Value>> {
    let conn = match UnixStream::connect(path) {
        Ok(conn) => conn,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(crate::slots::io_error(path, e)),
    };
    let io = |e: std::io::Error| crate::slots::io_error(path, e);
    conn.set_read_timeout(Some(Duration::from_secs(60)))
        .map_err(io)?;
    (&conn)
        .write_all(format!("{req}\n").as_bytes())
        .map_err(io)?;
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line).map_err(io)?;
    serde_json::from_str(&line)
        .map(Some)
        .map_err(|e| Error::new("io", format!("挂着的进程回的不是 JSON：{e}")))
}
