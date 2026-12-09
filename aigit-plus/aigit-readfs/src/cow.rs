//! 写时复制：一个层目录（上层的文件和白名单）叠在一个只读的下层上。和系统无关。
//!
//! 层目录里有 `id`（持久随机层身份）、`tree/`（上层的文件）、`whiteouts`（删掉的路径）、
//! `work/`（复制与换下层暂存）、`lower`（当前下层）、`mountpoint`（挂载点）、
//! `control`（控制套接字路径与活挂载身份 JSON）、`pid`（守护 PID）和 `lock`（层锁）。

use crate::identity::{
    ControlRecord, MountIdentity, ensure_layer_id, identity_matches, inspect_layer_identity,
    read_control_record, read_layer_id, remove_control_record, remove_pid, write_control_record,
    write_pid,
};
use crate::layers::{
    LOWER, Layers, SwapHooks, Swapped, TREE, WHITEOUTS, read_path_file, write_record,
};
use crate::record::key;
use crate::slots::{Lock, io_error};
use crate::whiteouts::Whiteouts;
use crate::{Error, Result};
use aigit_plugin_kit::fsutil;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 层目录里记着的挂载点路径。
pub(crate) const MOUNTPOINT: &str = "mountpoint";
/// Unix 套接字路径的安全字节上限（Linux `sun_path` 为 108 字节含末尾 NUL）。
const MAX_SOCKET_BYTES: usize = 100;

/// 经控制套接字停下守护进程的结果（S14）。
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct StopOutcome {
    pub pid: Option<u32>,
    pub lazy: bool,
}

/// 停下守护进程失败时的结构化信息（遇占用时带 `holders` 列表，S14）。
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct StopError {
    pub error: Error,
    pub holders: Option<serde_json::Value>,
}

impl From<Error> for StopError {
    fn from(error: Error) -> Self {
        Self {
            error,
            holders: None,
        }
    }
}

/// 把当前下层路径原子写进层目录（仅在 `imp::mount` 成功后调用，M21）。
pub(crate) fn write_lower(layer: &Path, lower: &Path) -> Result<()> {
    write_record(&layer.join(LOWER), lower).map_err(|e| io_error(layer, e))
}

/// 层目录记着的挂载点；没记过是 `None`。
pub fn read_mountpoint(layer: &Path) -> Result<Option<PathBuf>> {
    read_path_file(&layer.join(MOUNTPOINT)).map_err(|e| io_error(layer, e))
}

/// 把挂载点路径原子写进层目录。
pub(crate) fn write_mountpoint(layer: &Path, mountpoint: &Path) -> Result<()> {
    write_record(&layer.join(MOUNTPOINT), mountpoint).map_err(|e| io_error(layer, e))
}

pub(crate) fn write_session_records(
    layer: &Path,
    control: &Path,
    identity: &MountIdentity,
    write_daemon_pid: bool,
) -> Result<()> {
    write_control_record(layer, control, identity)?;
    if write_daemon_pid {
        write_pid(layer, identity.pid)?;
    }
    Ok(())
}

pub(crate) fn clear_session_records(layer: &Path) {
    if let Ok(Some(rec)) = read_control_record(layer) {
        crate::imp::cleanup_dead_socket_file(&rec.socket);
    }
    remove_control_record(layer);
    remove_pid(layer);
}

/// 为挂载构造按优先级排列的控制套接字候选路径（均满足 `<= 100` 字节）：
/// 1. `<layer>/run/ctl`（0700，完全不碰 `$TMPDIR`）；
/// 2. `<base_dir>/<layer_id>.ctl`（遇路径超长或文件系统不支持 Unix 套接字时回退，M17）；
/// 3. `<short_control_dir>/<layer_id>.ctl`。
pub(crate) fn control_candidates(layer: &Path, layer_id: &str) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let run = layer.join("run");
    let local = run.join("ctl");
    if crate::imp::path_bytes(&local).len() <= MAX_SOCKET_BYTES {
        let run = crate::imp::create_private_dir(&run)?;
        let sock = run.join("ctl");
        if crate::imp::path_bytes(&sock).len() <= MAX_SOCKET_BYTES {
            out.push(sock);
        }
    }
    if let Ok(base) = crate::imp::base_dir() {
        let sock = crate::slots::control_path_for_id(&base, layer_id);
        if crate::imp::path_bytes(&sock).len() <= MAX_SOCKET_BYTES && !out.contains(&sock) {
            out.push(sock);
        }
    }
    let short = crate::imp::short_control_dir()?;
    let sock = crate::slots::control_path_for_id(&short, layer_id);
    if !out.contains(&sock) {
        out.push(sock);
    }
    Ok(out)
}

/// 解析目标层当前可用的控制套接字与实测身份，并在客户端侧先拦截 `cp -a` 副本（S13）。
fn prepare_control_target(layer: &Path) -> Result<Option<(Vec<PathBuf>, MountIdentity)>> {
    let record: Option<ControlRecord> = read_control_record(layer)?;
    let actual = inspect_layer_identity(
        layer,
        record
            .as_ref()
            .and_then(|r| r.identity.as_ref())
            .map(|id| id.mount_id.as_str()),
    )?;

    if let Some(rec) = record {
        if let Some(ref recorded_id) = rec.identity
            && !identity_matches(recorded_id, &actual)
        {
            return Err(Error::new(
                "conflict",
                format!(
                    "层目录 {} 与记录的活挂载身份不符（可能是复制出来的层副本），拒绝操作原挂载",
                    layer.display()
                ),
            ));
        }
        let mut paths = vec![rec.socket];
        // 若层目录活挂期间被 mv 走（inode 仍与 recorded_id 一致），尝试当前层内的 `run/ctl` 以便 `stop`。
        let local = layer.join("run").join("ctl");
        if !paths.contains(&local) && local.exists() {
            paths.push(local);
        }
        return Ok(Some((paths, actual)));
    }

    // 兼容旧版：`<layer>/control` 缺失时再看默认 `$TMPDIR` 下的历史套接字路径。
    let mut fallback = Vec::new();
    if let Ok(base) = crate::imp::base_dir() {
        if let Ok(Some(id)) = read_layer_id(layer) {
            fallback.push(crate::slots::control_path_for_id(&base, &id));
        }
        fallback.push(crate::slots::control_path(&base, layer));
    }
    if fallback.is_empty() {
        Ok(None)
    } else {
        Ok(Some((fallback, actual)))
    }
}

fn send_control(paths: &[PathBuf], req: &serde_json::Value) -> Result<Option<serde_json::Value>> {
    for path in paths {
        if let Some(reply) = crate::imp::control_request(path, req)? {
            return Ok(Some(reply));
        }
    }
    Ok(None)
}

/// 层锁是否正被活进程持有（只读探测，不建文件）。
#[doc(hidden)]
pub fn is_layer_locked(layer: &Path) -> Result<bool> {
    crate::imp::check_platform()?;
    let lock = layer.join("lock");
    fsutil::probe_lock_busy(&lock).map_err(|e| io_error(&lock, e))
}

/// 挂载点是否仍在内核挂载表里。
#[doc(hidden)]
pub fn is_mounted_path(mountpoint: &Path) -> Result<bool> {
    crate::imp::check_platform()?;
    crate::imp::is_mounted(mountpoint)
}

/// 让挂着 `layer` 的 `cow mount` 守护进程干净卸载并退出（严格卸载，遇占用报 `busy`）。
/// 没挂着时返回 `Ok(None)`。
pub fn stop_mount(layer: &Path) -> Result<Option<u32>> {
    match stop_mount_with(layer, false) {
        Ok(Some(done)) => Ok(done.pid),
        Ok(None) => Ok(None),
        Err(e) => Err(e.error),
    }
}

/// 带 `lazy` 选项和占用者列表的停止接口（S13、S14）。
#[doc(hidden)]
pub fn stop_mount_with(
    layer: &Path,
    lazy: bool,
) -> std::result::Result<Option<StopOutcome>, StopError> {
    crate::imp::check_platform()?;
    let layer = std::fs::canonicalize(layer).map_err(|e| io_error(layer, e))?;
    let Some((paths, identity)) = prepare_control_target(&layer)? else {
        return Ok(None);
    };
    let req = serde_json::json!({
        "op": "stop",
        "lazy": lazy,
        "identity": identity,
    });
    let Some(reply) = send_control(&paths, &req)? else {
        return Ok(None);
    };
    if reply["ok"] == true {
        return Ok(Some(StopOutcome {
            pid: reply["pid"].as_u64().and_then(|p| u32::try_from(p).ok()),
            lazy: reply["lazy_unmount"].as_bool().unwrap_or(false),
        }));
    }
    let code = match reply["error"].as_str() {
        Some("busy") => "busy",
        Some("conflict") => "conflict",
        Some("unsupported") => "unsupported",
        Some("usage") => "usage",
        Some("unmount") => "unmount",
        _ => "io",
    };
    let msg = reply["message"].as_str().unwrap_or("没能停下挂载进程");
    let holders = reply.get("holders").cloned().filter(|v| !v.is_null());
    Err(StopError {
        error: Error::new(code, msg),
        holders,
    })
}

/// 等 `layer` 释放层锁并从 `mountpoint` 卸掉；超时返回 `false`。
pub fn wait_unmounted(
    layer: &Path,
    mountpoint: Option<&Path>,
    timeout: std::time::Duration,
) -> Result<bool> {
    crate::imp::check_platform()?;
    let lock_path = layer.join("lock");
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if let Some(lock) = crate::slots::try_lock(&lock_path)? {
            drop(lock);
            let still_mounted = match mountpoint {
                Some(mp) => crate::imp::is_mounted(mp).unwrap_or(false),
                None => false,
            };
            if !still_mounted {
                return Ok(true);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Ok(false)
}

/// 上层比下层改了什么。路径相对根、用 `/` 分隔。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Changes {
    /// 上层里有的文件和符号链接（不算目录）：新建的、改过的、复制上来过的。
    pub changed: Vec<String>,
    /// 删掉了的路径（白名单里有，且上层里不再存在；删掉一个目录只记一条）。
    pub deleted: Vec<String>,
    /// 上层重建或改名覆写过的目录（白名单里有，且上层里是目录；下层原目录内容不可见）。
    pub opaque: Vec<String>,
}

/// 层目录 `layer` 比下层改了什么。只读，挂着的时候也能看。层目录本身不存在时显式报错（M14）。
pub fn changes(layer: &Path) -> Result<Changes> {
    crate::imp::check_platform()?;
    if !layer.is_dir() {
        return Err(Error::new(
            "io",
            format!("层目录不存在或不是目录：{}", layer.display()),
        ));
    }
    let tree = layer.join(TREE);
    let mut changed_paths = Vec::new();
    if tree.is_dir() {
        walk_files(&tree, Path::new(""), &mut changed_paths).map_err(|e| io_error(&tree, e))?;
    }
    let mut changed: Vec<String> = changed_paths.iter().map(|p| key(p)).collect();
    changed.sort();

    let wo_path = layer.join(WHITEOUTS);
    let whiteouts = Whiteouts::read(&wo_path).map_err(|e| io_error(&wo_path, e))?;
    let mut deleted = Vec::new();
    let mut opaque = Vec::new();
    for p in whiteouts {
        let up = tree.join(&p);
        match std::fs::symlink_metadata(&up) {
            Ok(meta) if meta.is_dir() => opaque.push(key(&p)),
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                deleted.push(key(&p));
            }
            Err(e) => return Err(io_error(&up, e)),
        }
    }
    deleted.sort();
    opaque.sort();
    Ok(Changes {
        changed,
        deleted,
        opaque,
    })
}

fn walk_files(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(rel))? {
        let entry = entry?;
        let child = rel.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            walk_files(root, &child, out)?;
        } else {
            out.push(child);
        }
    }
    Ok(())
}

/// 层目录和它的挂载点被锁着时等多久再报 `busy`（见 `slots::try_lock_within`）。
pub const PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// 占住层目录：建好、锁上并确保写有持久随机 `<layer>/id`。别人挂着时报 `busy`。
pub fn claim(lower: &Path, layer: &Path) -> Result<(PathBuf, PathBuf, Lock, String)> {
    let lower = std::fs::canonicalize(lower).map_err(|e| io_error(lower, e))?;
    if !lower.is_dir() {
        return Err(Error::new("io", format!("{} 不是目录", lower.display())));
    }
    std::fs::create_dir_all(layer).map_err(|e| io_error(layer, e))?;
    let layer = std::fs::canonicalize(layer).map_err(|e| io_error(layer, e))?;
    if lower.starts_with(&layer) || layer.starts_with(&lower) {
        return Err(Error::new(
            "mount",
            format!(
                "下层 {} 和层目录 {} 套在一起了",
                lower.display(),
                layer.display()
            ),
        ));
    }
    let lock_path = layer.join("lock");
    let lock = crate::slots::try_lock_within(&lock_path, PATIENCE)?.ok_or_else(|| {
        Error::new(
            "busy",
            format!(
                "层目录 {} 已经挂着了，同一层同时只能挂一次",
                layer.display()
            ),
        )
    })?;
    let layer_id = ensure_layer_id(&layer)?;
    Ok((lower, layer, lock, layer_id))
}

/// 十六进制编码原始路径字节（用于经 JSON 控制协议无损传递非 UTF-8 路径，M21）。
pub(crate) fn encode_path_hex(path: &Path) -> String {
    let bytes = crate::imp::path_bytes(path);
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn decode_path_hex(hex: &str) -> Result<PathBuf> {
    let (chunks, rem) = hex.as_bytes().as_chunks::<2>();
    if !rem.is_empty() {
        return Err(Error::new("usage", "控制请求里的路径编码长度非法"));
    }
    let mut bytes = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let s = std::str::from_utf8(chunk)
            .map_err(|_| Error::new("usage", "控制请求里的路径编码非法"))?;
        let byte = u8::from_str_radix(s, 16)
            .map_err(|_| Error::new("usage", "控制请求里的路径编码非法"))?;
        bytes.push(byte);
    }
    Ok(crate::imp::path_from_bytes(&bytes))
}

/// 在层 `layers` 上换下层（挂着的进程收到命令时走完整钩子，没挂着时用默认空钩子）。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn swap_in_with<FActive, FSwitched, R>(
    layers: &Layers,
    lower: &Path,
    old: Option<&Path>,
    must_update: &[PathBuf],
    rebase_only: &[PathBuf],
    hooks: SwapHooks<FActive, FSwitched>,
) -> Result<(Swapped, R)>
where
    FActive: FnOnce() -> HashSet<PathBuf>,
    FSwitched: FnOnce(&Layers, &crate::layers::Cow, &Path, &Swapped) -> R,
{
    let lower = std::fs::canonicalize(lower).map_err(|e| io_error(lower, e))?;
    if !lower.is_dir() {
        return Err(Error::new("io", format!("{} 不是目录", lower.display())));
    }
    let old = match old {
        Some(p) => {
            let p = std::fs::canonicalize(p).map_err(|e| io_error(p, e))?;
            if !p.is_dir() {
                return Err(Error::new("io", format!("{} 不是目录", p.display())));
            }
            Some(p)
        }
        None => None,
    };
    layers
        .swap_lower_with(&lower, old.as_deref(), must_update, rebase_only, hooks)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidInput => Error::new("conflict", e.to_string()),
            _ => io_error(&lower, e),
        })
}

pub(crate) fn swap_in(
    layers: &Layers,
    lower: &Path,
    old: Option<&Path>,
    paths: &[PathBuf],
) -> Result<Swapped> {
    let (swapped, ()) = swap_in_with(
        layers,
        lower,
        old,
        paths,
        &[],
        SwapHooks {
            active_writes: HashSet::new,
            on_switched: |_: &Layers, _: &crate::layers::Cow, _: &Path, _: &Swapped| {},
        },
    )?;
    Ok(swapped)
}

/// 把层目录 `layer` 的下层换成 `lower`。
pub fn swap(
    layer: &Path,
    lower: &Path,
    old: Option<&Path>,
    paths: &[PathBuf],
) -> Result<serde_json::Value> {
    swap_with_mode(layer, lower, old, paths, &[], false)
}

/// 仅在层目录当前正挂着时经控制套接字在线换下层；没挂着时报 `unmounted`。
pub fn swap_online(
    layer: &Path,
    lower: &Path,
    old: Option<&Path>,
    paths: &[PathBuf],
) -> Result<serde_json::Value> {
    swap_with_mode(layer, lower, old, paths, &[], true)
}

/// 供 `cow follow` 使用：区分 `must_update` 与 `rebase_only`。
#[doc(hidden)]
pub fn swap_online_with_rebase(
    layer: &Path,
    lower: &Path,
    old: Option<&Path>,
    must_update: &[PathBuf],
    rebase_only: &[PathBuf],
) -> Result<serde_json::Value> {
    swap_with_mode(layer, lower, old, must_update, rebase_only, true)
}

fn build_swap_request(
    lower: &Path,
    old: Option<&Path>,
    paths: &[PathBuf],
    rebase_only: &[PathBuf],
    identity: &MountIdentity,
) -> serde_json::Value {
    let paths_text: Vec<String> = paths.iter().map(|p| key(p)).collect();
    let rebase_text: Vec<String> = rebase_only.iter().map(|p| key(p)).collect();
    let mut req = serde_json::json!({
        "op": "swap",
        "identity": identity,
        "lower": lower.display().to_string(),
        "old": old.map(|p| p.display().to_string()),
        "paths": paths_text,
        "rebase_paths": rebase_text,
    });
    if lower.to_str().is_none() {
        req["lower_raw"] = serde_json::json!(encode_path_hex(lower));
    }
    if let Some(o) = old
        && o.to_str().is_none()
    {
        req["old_raw"] = serde_json::json!(encode_path_hex(o));
    }
    if paths.iter().any(|p| p.to_str().is_none()) {
        let raw: Vec<String> = paths.iter().map(|p| encode_path_hex(p)).collect();
        req["paths_raw"] = serde_json::json!(raw);
    }
    if rebase_only.iter().any(|p| p.to_str().is_none()) {
        let raw: Vec<String> = rebase_only.iter().map(|p| encode_path_hex(p)).collect();
        req["rebase_paths_raw"] = serde_json::json!(raw);
    }
    req
}

fn swap_with_mode(
    layer: &Path,
    lower: &Path,
    old: Option<&Path>,
    paths: &[PathBuf],
    rebase_only: &[PathBuf],
    online_only: bool,
) -> Result<serde_json::Value> {
    crate::imp::check_platform()?;
    let layer = std::fs::canonicalize(layer).map_err(|e| io_error(layer, e))?;
    let lower = std::fs::canonicalize(lower).map_err(|e| io_error(lower, e))?;
    // 两次：第一次问的时候没人收、去锁层目录时又有人正挂上，再问一次挂着的。
    for _ in 0..2 {
        if let Some((control_paths, identity)) = prepare_control_target(&layer)? {
            let req = build_swap_request(&lower, old, paths, rebase_only, &identity);
            if let Some(reply) = send_control(&control_paths, &req)? {
                if reply["ok"] == true {
                    return Ok(reply);
                }
                let code = match reply["error"].as_str() {
                    Some("conflict") => "conflict",
                    Some("usage") => "usage",
                    _ => "io",
                };
                return Err(Error::new(
                    code,
                    reply["message"].as_str().unwrap_or("换不了下层"),
                ));
            }
        }
        let Some(_lock) = crate::slots::try_lock_within(&layer.join("lock"), PATIENCE)? else {
            continue;
        };
        if online_only {
            return Err(Error::new(
                "unmounted",
                format!("层目录 {} 当前没挂着，不离线换下层", layer.display()),
            ));
        }
        let current = crate::layers::read_record(&layer)
            .map_err(|e| io_error(&layer, e))?
            .ok_or_else(|| {
                Error::new(
                    "usage",
                    format!("层目录 {} 没记着下层：先挂一次", layer.display()),
                )
            })?;
        let layers = Layers::cow_result(&current, &layer)?;
        let swapped = swap_in(&layers, &lower, Some(old.unwrap_or(&current)), paths)?;
        return Ok(serde_json::json!({
            "ok": true, "mounted": false, "lower": lower.display().to_string(),
            "dropped": swapped.dropped, "unwhited": swapped.unwhited,
        }));
    }
    Err(Error::new(
        "busy",
        format!("层目录 {} 挂着，但挂着的进程不收命令", layer.display()),
    ))
}
