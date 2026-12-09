//! 写时复制：一个层目录（上层的文件和白名单）叠在一个只读的下层上。和系统无关。
//!
//! 层目录里有 `tree/`（上层的文件）、`whiteouts`（删掉的路径）、`work/`（复制时的临时文件）
//! 和 `lock`（挂着的进程一直锁着，同一个层同时只能挂一次）。

use crate::layers::{
    LOWER, Layers, SwapHooks, Swapped, TREE, WHITEOUTS, read_path_file, write_record,
};
use crate::record::key;
use crate::slots::{Lock, io_error};
use crate::whiteouts::Whiteouts;
use crate::{Error, Result};
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 层目录里记着的挂载点路径和控制套接字路径（不依赖调用方的 `$TMPDIR`）。
pub(crate) const MOUNTPOINT: &str = "mountpoint";
pub(crate) const CONTROL: &str = "control";
/// Unix 套接字路径的安全字节上限（Linux `sun_path` 为 108 字节含末尾 NUL）。
const MAX_SOCKET_BYTES: usize = 100;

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

/// 层目录记着的控制套接字路径；没记过是 `None`。
pub(crate) fn read_control(layer: &Path) -> Result<Option<PathBuf>> {
    read_path_file(&layer.join(CONTROL)).map_err(|e| io_error(layer, e))
}

pub(crate) fn write_control(layer: &Path, control: &Path) -> Result<()> {
    write_record(&layer.join(CONTROL), control).map_err(|e| io_error(layer, e))
}

pub(crate) fn remove_control(layer: &Path) {
    let _ = std::fs::remove_file(layer.join(CONTROL));
}

/// 选一个控制套接字路径：优先放层目录自己的 `run/ctl`（0700，完全不碰 `$TMPDIR`）；
/// 层路径太长超过 Unix 套接字上限时回退到用户临时目录，再长则回退到 `/tmp/aigit-readfs-<uid>`。
pub(crate) fn pick_control_path(layer: &Path) -> Result<PathBuf> {
    let run = layer.join("run");
    let local = run.join("ctl");
    if crate::imp::path_bytes(&local).len() <= MAX_SOCKET_BYTES {
        let run = crate::imp::create_private_dir(&run)?;
        let sock = run.join("ctl");
        if crate::imp::path_bytes(&sock).len() <= MAX_SOCKET_BYTES {
            return Ok(sock);
        }
    }
    let base = crate::imp::base_dir()?;
    let sock = crate::slots::control_path(&base, layer);
    if crate::imp::path_bytes(&sock).len() <= MAX_SOCKET_BYTES {
        return Ok(sock);
    }
    let short = crate::imp::short_control_dir()?;
    Ok(crate::slots::control_path(&short, layer))
}

/// 找 `layer` 当前挂着的控制套接字：优先读层目录记着的，兼容旧版再查当前 `$TMPDIR`。
fn control_of(layer: &Path) -> Option<PathBuf> {
    if let Ok(Some(path)) = read_control(layer) {
        return Some(path);
    }
    crate::imp::base_dir()
        .ok()
        .map(|base| crate::slots::control_path(&base, layer))
}

/// 让挂着 `layer` 的 `cow mount` 守护进程干净卸载并退出。没挂着时返回 `Ok(None)`。
pub fn stop_mount(layer: &Path) -> Result<Option<u32>> {
    let layer = std::fs::canonicalize(layer).map_err(|e| io_error(layer, e))?;
    let Some(control) = control_of(&layer) else {
        return Ok(None);
    };
    let req = serde_json::json!({"op": "stop"});
    let Some(reply) = crate::imp::control_request(&control, &req)? else {
        return Ok(None);
    };
    if reply["ok"] == true {
        return Ok(reply["pid"].as_u64().and_then(|p| u32::try_from(p).ok()));
    }
    let code = match reply["error"].as_str() {
        Some("unsupported") => "unsupported",
        Some("usage") => "usage",
        _ => "io",
    };
    Err(Error::new(
        code,
        reply["message"].as_str().unwrap_or("没能停下挂载进程"),
    ))
}

/// 等 `layer` 释放层锁并从 `mountpoint` 卸掉；超时返回 `false`。
pub fn wait_unmounted(
    layer: &Path,
    mountpoint: Option<&Path>,
    timeout: std::time::Duration,
) -> Result<bool> {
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
///
/// 三组互不相交：`changed` 是上层现存的文件和符号链接，`deleted` 是确实不再存在的路径，
/// `opaque` 是上层重建或改名覆写过的目录（目录本身还在，下层原目录内容被盖住）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Changes {
    /// 上层里有的文件和符号链接（不算目录）：新建的、改过的、复制上来过的。
    pub changed: Vec<String>,
    /// 删掉了的路径（白名单里有，且上层里不再存在；删掉一个目录只记一条）。
    pub deleted: Vec<String>,
    /// 上层重建或改名覆写过的目录（白名单里有，且上层里是目录；下层原目录内容不可见）。
    pub opaque: Vec<String>,
}

/// 层目录 `layer` 比下层改了什么。只读，挂着的时候也能看。
pub fn changes(layer: &Path) -> Result<Changes> {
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
            // 上层存在同名文件或符号链接：逻辑上是改过（已在 changed 里），不是删了。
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

/// 占住层目录：建好，锁上。别人挂着时报 `busy`。下层和层目录不能互相套着。
pub fn claim(lower: &Path, layer: &Path) -> Result<(PathBuf, PathBuf, Lock)> {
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
    Ok((lower, layer, lock))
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

/// 把层目录 `layer` 的下层换成 `lower`。`paths` 是两个下层不一样的路径（相对根），
/// `old` 是比对用的旧下层（不给就是现在的，见 `layers/swap.rs`）。
///
/// 挂着时交给挂着的进程换：不卸载，只让内核丢掉这些路径的缓存。没挂着时直接换层目录
/// 里记的下层，下次挂上用新的。返回给命令行的 JSON（`mounted` 说是哪一种）。
pub fn swap(
    layer: &Path,
    lower: &Path,
    old: Option<&Path>,
    paths: &[PathBuf],
) -> Result<serde_json::Value> {
    swap_with_mode(layer, lower, old, paths, &[], false)
}

/// 仅在层目录当前正挂着时经控制套接字在线换下层；没挂着时报 `unmounted`，绝不离线改写
/// `<layer>/lower`（给 `cow follow` 用，避免卸载瞬间把下层换走导致和工作树 HEAD 脱节）。
pub fn swap_online(
    layer: &Path,
    lower: &Path,
    old: Option<&Path>,
    paths: &[PathBuf],
) -> Result<serde_json::Value> {
    swap_with_mode(layer, lower, old, paths, &[], true)
}

/// 供 `cow follow` 使用：区分本次必须更新的 `must_update` 与旧主干已并入上层的 `rebase_only`（S12）。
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

fn swap_with_mode(
    layer: &Path,
    lower: &Path,
    old: Option<&Path>,
    paths: &[PathBuf],
    rebase_only: &[PathBuf],
    online_only: bool,
) -> Result<serde_json::Value> {
    let layer = std::fs::canonicalize(layer).map_err(|e| io_error(layer, e))?;
    let lower = std::fs::canonicalize(lower).map_err(|e| io_error(lower, e))?;
    let paths_text: Vec<String> = paths.iter().map(|p| key(p)).collect();
    let rebase_text: Vec<String> = rebase_only.iter().map(|p| key(p)).collect();
    let mut req = serde_json::json!({
        "op": "swap",
        "lower": lower.display().to_string(),
        "old": old.map(|p| p.display().to_string()),
        "paths": paths_text,
        "rebase_paths": rebase_text,
    });
    // M21：含非 UTF-8 路径时附带无损十六进制字节编码，保证守护进程不丢字节。
    if lower.to_str().is_none() {
        req["lower_raw"] = serde_json::json!(encode_path_hex(&lower));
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
    // 两次：第一次问的时候没人收、去锁层目录时又有人正挂上，再问一次挂着的。
    for _ in 0..2 {
        if let Some(control) = control_of(&layer)
            && let Some(reply) = crate::imp::control_request(&control, &req)?
        {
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
        let layers = Layers::cow(&current, &layer).map_err(|e| io_error(&layer, e))?;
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
