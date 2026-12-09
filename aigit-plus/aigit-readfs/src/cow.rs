//! 写时复制层操作：层认领、控制候选路径、变更统计（`changes`）与在线/离线换下层（`swap`）。
//!
//! 持久状态：`<layer>/id`（层身份）、`<layer>/lower`（当前下层）、`<layer>/tree/`、`<layer>/whiteouts`；
//! 活状态：`<layer>/control`（唯一 JSON 活记录，`identity.rs`）与 `<layer>/lock`；
//! 卸载/停止/清理与统一控制端调用全部收口在 `teardown.rs`（C1 / C2 / C5）。

use crate::identity::{MountIdentity, current_or_home_mountpoint, ensure_layer_id, read_layer_id};
use crate::layers::{LOWER, Layers, SwapHooks, Swapped, TREE, WHITEOUTS, write_record};
use crate::record::key;
use crate::slots::io_error;
use crate::teardown::{How, Target, control_call, known_error_code, teardown};
use crate::whiteouts::Whiteouts;
use crate::{Error, Result, imp};
use aigit_plugin_kit::fsutil::{self, FileLock};
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Unix 套接字路径的安全字节上限（Linux `sun_path` 为 108 字节含末尾 NUL）。
const MAX_SOCKET_BYTES: usize = 100;

/// 把当前下层路径原子写进层目录（仅在 `imp::mount` 成功后调用，M21）。
pub(crate) fn write_lower(layer: &Path, lower: &Path) -> Result<()> {
    write_record(&layer.join(LOWER), lower).map_err(|e| io_error(layer, e))
}

/// 查层当前已核对 `mountinfo` 的挂载点，或未挂载时登记它的工作树“家”挂载点（不再持久化 `<layer>/mountpoint`，C1）。
pub fn read_mountpoint(layer: &Path) -> Result<Option<PathBuf>> {
    imp::check_platform()?;
    let table = imp::MountTable::read()?;
    current_or_home_mountpoint(layer, &table)
}

/// 为挂载构造按优先级排列的控制套接字候选路径（均满足 `<= 100` 字节）：
/// 1. `<layer>/run/ctl`（0700，完全不碰 `$TMPDIR`）；
/// 2. `<base_dir>/<layer_id>.ctl`（遇路径超长或文件系统不支持 Unix 套接字时回退，M17）；
/// 3. `<short_control_dir>/<layer_id>.ctl`。
pub(crate) fn control_candidates(layer: &Path, layer_id: &str) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let run = layer.join("run");
    let local = run.join("ctl");
    if imp::path_bytes(&local).len() <= MAX_SOCKET_BYTES {
        let run = imp::create_private_dir(&run)?;
        let sock = run.join("ctl");
        if imp::path_bytes(&sock).len() <= MAX_SOCKET_BYTES {
            out.push(sock);
        }
    }
    if let Ok(base) = imp::base_dir() {
        let sock = crate::slots::control_path_for_id(&base, layer_id);
        if imp::path_bytes(&sock).len() <= MAX_SOCKET_BYTES && !out.contains(&sock) {
            out.push(sock);
        }
    }
    let short = imp::short_control_dir()?;
    let sock = crate::slots::control_path_for_id(&short, layer_id);
    if !out.contains(&sock) {
        out.push(sock);
    }
    Ok(out)
}

/// 层锁是否正被活进程持有（只读探测，不建文件）。
#[doc(hidden)]
pub fn is_layer_locked(layer: &Path) -> Result<bool> {
    imp::check_platform()?;
    let lock = layer.join("lock");
    fsutil::probe_lock_busy(&lock).map_err(|e| io_error(&lock, e))
}

/// 挂载点是否仍在内核挂载表里（读 `mountinfo` 出错直接传播，C2）。
#[doc(hidden)]
pub fn is_mounted_path(mountpoint: &Path) -> Result<bool> {
    imp::check_platform()?;
    imp::is_mounted(mountpoint)
}

/// 让挂着 `layer` 的 `cow mount` 守护进程干净卸载并退出（严格卸载，遇占用报 `busy`）。
/// 没挂着时返回 `Ok(None)`。
pub fn stop_mount(layer: &Path) -> Result<Option<u32>> {
    let outcome = teardown(
        Target::Layer {
            layer,
            mountpoint: None,
            expected_layer_id: None,
            wait_timeout: Duration::ZERO,
        },
        How::Polite,
    )
    .map_err(|e| e.error)?;
    Ok(outcome.pid)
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
    imp::check_platform()?;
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

/// 占住层目录：建好、只试一次抢 `<layer>/lock`（删除 `PATIENCE = 2s`，C5），并确保写有持久 `<layer>/id`。
pub fn claim(lower: &Path, layer: &Path) -> Result<(PathBuf, PathBuf, FileLock, String)> {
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
    let lock = fsutil::try_lock_exclusive(&lock_path)
        .map_err(|e| io_error(&lock_path, e))?
        .ok_or_else(|| {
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
    let bytes = imp::path_bytes(path);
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
    Ok(imp::path_from_bytes(&bytes))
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
    layers.swap_lower_with(&lower, old.as_deref(), must_update, rebase_only, hooks)
}

pub(crate) fn swap_in(
    layers: &Layers,
    lower: &Path,
    old: Option<&Path>,
    must_update: &[PathBuf],
    rebase_only: &[PathBuf],
) -> Result<Swapped> {
    let (swapped, ()) = swap_in_with(
        layers,
        lower,
        old,
        must_update,
        rebase_only,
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

/// 供 `cow follow` / `cow swap` / `cow connect` 共用的统一换下层入口（支持 `must_update` + `rebase_only`）。
#[doc(hidden)]
pub fn swap_with_rebase(
    layer: &Path,
    lower: &Path,
    old: Option<&Path>,
    must_update: &[PathBuf],
    rebase_only: &[PathBuf],
    online_only: bool,
) -> Result<serde_json::Value> {
    swap_with_mode(layer, lower, old, must_update, rebase_only, online_only)
}

/// 保留旧内部导出名供兼容过渡调用。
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
    imp::check_platform()?;
    let layer = std::fs::canonicalize(layer).map_err(|e| io_error(layer, e))?;
    let lower = std::fs::canonicalize(lower).map_err(|e| io_error(lower, e))?;

    // 统一经 `control_call` 联系活挂载（含启动交接期重试，C2 / C5）。
    if let Some(reply) = control_call(&layer, |id| {
        build_swap_request(&lower, old, paths, rebase_only, id)
    })? {
        if reply["ok"] == true {
            return Ok(reply);
        }
        let code = known_error_code(reply["error"].as_str(), "io");
        return Err(Error::new(
            code,
            reply["message"].as_str().unwrap_or("换不了下层"),
        ));
    }

    // 未连上控制端：只试一次抢层锁（不等待 2s，C5），锁被拿着说明层挂着但不收命令。
    let lock_path = layer.join("lock");
    let Some(_lock) =
        fsutil::try_lock_exclusive(&lock_path).map_err(|e| io_error(&lock_path, e))?
    else {
        return Err(Error::new(
            "busy",
            format!("层目录 {} 挂着，但挂着的进程不收命令", layer.display()),
        ));
    };
    if online_only {
        return Err(Error::new(
            "unmounted",
            format!("层目录 {} 当前没挂着，不离线换下层", layer.display()),
        ));
    }
    let _ = read_layer_id(&layer)?;
    let current = crate::layers::read_record(&layer)
        .map_err(|e| io_error(&layer, e))?
        .ok_or_else(|| {
            Error::new(
                "usage",
                format!("层目录 {} 没记着下层：先挂一次", layer.display()),
            )
        })?;
    let layers = Layers::cow(&current, &layer)?;
    let swapped = swap_in(
        &layers,
        &lower,
        Some(old.unwrap_or(&current)),
        paths,
        rebase_only,
    )?;
    Ok(serde_json::json!({
        "ok": true, "mounted": false, "lower": lower.display().to_string(),
        "dropped": swapped.dropped, "unwhited": swapped.unwhited,
    }))
}
