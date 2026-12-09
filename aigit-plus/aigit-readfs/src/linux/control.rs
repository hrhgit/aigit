//! 写时复制挂着的时候收命令：换下层（`docs/plus/cow/follow.md`）。
//!
//! 挂着的进程在每个用户自己的挂载点目录里开一个 Unix 套接字（`slots::control_path`），
//! 一个连接一问一答，各一行 JSON。换的时候拿着层的写锁换，放开锁以后才让内核丢掉
//! `paths` 和它们上面各级目录的缓存：拿着锁去通知，内核在等的查找可能正卡在这把锁上。

use crate::layers::Layers;
use crate::nodes::{Nodes, ROOT};
use crate::{Error, Result};
use fuser::{INodeNo, Notifier};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// 收命令的线程。丢掉时停下、删掉套接字。
pub struct Control {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// 挂载期间刷新下层 `last_used` 的默认间隔（30 分钟）；测试可通过环境变量缩短。
const DEFAULT_TOUCH_INTERVAL_MS: i32 = 30 * 60 * 1000;

fn touch_interval_ms() -> i32 {
    std::env::var("AIGIT_READFS_TOUCH_INTERVAL_MS")
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(DEFAULT_TOUCH_INTERVAL_MS)
}

/// 开始在 `path` 上收命令。调用方拿着层目录的锁：那里原有的套接字是死掉的进程留下的。
/// `allow_stop` 为真时（`cow mount` 守护进程）接受 `{"op":"stop"}`，给自己发 `SIGTERM` 干净卸载。
pub fn serve(
    path: &Path,
    layers: Arc<Layers>,
    nodes: Arc<Nodes>,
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
                    let _ = answer(conn, &layers, &nodes, &notifier, allow_stop);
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
        // 叫醒在等连接的线程。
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
    notifier: &Notifier,
    allow_stop: bool,
) -> Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut line = String::new();
    BufReader::new(&conn)
        .read_line(&mut line)
        .map_err(|e| Error::new("io", e.to_string()))?;
    if line.trim().is_empty() {
        return Ok(()); // 叫醒用的空连接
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
        Ok(req) => swap(&req, layers, nodes, notifier).unwrap_or_else(|e| e.to_json()),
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

fn swap(req: &Value, layers: &Layers, nodes: &Nodes, notifier: &Notifier) -> Result<Value> {
    if req["op"] != "swap" {
        return Err(Error::new("usage", format!("不认得的命令：{}", req["op"])));
    }
    let start = Instant::now();
    let lower = PathBuf::from(req["lower"].as_str().unwrap_or_default());
    let old = req["old"].as_str().map(PathBuf::from);
    let paths: Vec<PathBuf> = req["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str().map(PathBuf::from))
        .collect();
    let swapped = crate::cow::swap_in(layers, &lower, old.as_deref(), &paths)?;
    let swap_ms = start.elapsed().as_secs_f64() * 1000.0;
    let invalidated = invalidate(&paths, layers, nodes, notifier);
    Ok(json!({
        "ok": true, "mounted": true, "lower": lower.display().to_string(),
        "dropped": swapped.dropped, "unwhited": swapped.unwhited,
        "invalidated": invalidated, "swap_ms": swap_ms,
        "ms": start.elapsed().as_secs_f64() * 1000.0,
    }))
}

/// 让内核丢掉 `paths` 的缓存（名字、属性、页缓存），和它们上面各级目录的属性。上面的
/// 目录还在的不丢它的名字：丢掉一个目录的名字，内核会把它下面所有的名字一起丢掉，下一次
/// 扫整个目录就全要重新问一遍。只通知内核认得的编号；没发过号的路径内核也没缓存。内核说
/// 不认得的（已经忘了）不算错。返回通知了几条。
fn invalidate(paths: &[PathBuf], layers: &Layers, nodes: &Nodes, notifier: &Notifier) -> usize {
    let mut inodes = BTreeSet::new();
    let mut entries = BTreeSet::new();
    for rel in paths {
        for (depth, at) in rel
            .ancestors()
            .filter(|a| !a.as_os_str().is_empty())
            .enumerate()
        {
            if let Some(ino) = nodes.known(at) {
                inodes.insert(ino);
            }
            // 路径自己，和换完不在了的上级目录。
            if depth > 0 && layers.locate(at).is_ok() {
                continue;
            }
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
    }
    let mut told = 0;
    for (parent, name) in &entries {
        told += usize::from(notifier.inval_entry(INodeNo(*parent), name).is_ok());
    }
    for ino in inodes {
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
