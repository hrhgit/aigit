//! 层目录与活挂载的身份认定：不靠路径猜，统一由随机身份与 inode 核对（S13、S15、M14、M18、L4）。
//!
//! - `<layer>/id`：层目录首次建好时写下的 32 位十六进制随机号，终身不变；
//! - 每次挂载另起一个 32 位随机 `mount_id`，与层目录及锁文件的 `(dev, ino)` 一起写进
//!   `<layer>/control`，同时把 `aigit-readfs.<layer_id>.<mount_id>` 带进 FUSE 挂载源名
//!   （`/proc/self/mountinfo` 可直接读到）；
//! - `<layer>/pid`：守护进程挂上后写下自己的 PID，卸载或清死挂载时删除；
//! - 所有“这个挂载/控制套接字是不是我的”的判断均核对身份，核不上直接拒绝。

use crate::slots::io_error;
use crate::{Error, Result, imp};
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 层目录持久随机身份文件。
pub const LAYER_ID_FILE: &str = "id";
/// 守护进程 PID 记录文件（L4）。
pub const PID_FILE: &str = "pid";
/// 控制套接字与会话身份记录文件。
pub(crate) const CONTROL_FILE: &str = "control";

const FSNAME_PREFIX: &str = "aigit-readfs.";
const FSNAME_RUN_PREFIX: &str = "aigit-readfs.run.";

/// 一次活挂载的完整身份：控制通道和层副本校验共用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountIdentity {
    pub layer_id: String,
    pub mount_id: String,
    pub layer_dev: u64,
    pub layer_ino: u64,
    pub lock_dev: u64,
    pub lock_ino: u64,
    pub pid: u32,
}

/// 存在 `<layer>/control` 里的控制记录（兼容旧版纯路径单行格式）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRecord {
    pub socket: PathBuf,
    #[serde(default)]
    pub identity: Option<MountIdentity>,
}

/// 生成 128 位（32 位小写十六进制）随机身份号。
pub fn random_hex_id() -> String {
    let mut bytes = [0u8; 16];
    let filled = File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !filled {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let t = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let pid = u64::from(std::process::id());
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let hi = t ^ (pid.rotate_left(32)) ^ 0x9e37_79b9_7f4a_7c15;
        let lo = seq.wrapping_mul(0xbf58_476d_1ce4_e5b9) ^ t.rotate_right(17);
        bytes[..8].copy_from_slice(&hi.to_le_bytes());
        bytes[8..].copy_from_slice(&lo.to_le_bytes());
    }
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// 合法的 32 位小写十六进制身份号。
pub fn is_valid_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 读取 `<layer>/id`（不新建）；不存在或为空返回 `Ok(None)`。
pub fn read_layer_id(layer: &Path) -> Result<Option<String>> {
    let path = layer.join(LAYER_ID_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if !is_valid_id(trimmed) {
                return Err(Error::new(
                    "io",
                    format!("{} 里的层身份格式非法：{trimmed:?}", path.display()),
                ));
            }
            Ok(Some(trimmed.to_string()))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(&path, e)),
    }
}

/// 确保 `<layer>/id` 存在并返回层身份号（首次建层时原子写入并落盘）。
pub fn ensure_layer_id(layer: &Path) -> Result<String> {
    if let Some(existing) = read_layer_id(layer)? {
        return Ok(existing);
    }
    let id = random_hex_id();
    let path = layer.join(LAYER_ID_FILE);
    fsutil::write_private_atomic(&path, format!("{id}\n").as_bytes(), true, true)
        .map_err(|e| io_error(&path, e))?;
    Ok(id)
}

/// 为当前活挂载构造身份（调用方已持有 `<layer>/lock`）。
pub fn new_mount_identity(layer: &Path, lock_file: &File, layer_id: &str) -> Result<MountIdentity> {
    let (layer_dev, layer_ino) = imp::dev_ino_path(layer)?;
    let (lock_dev, lock_ino) = imp::dev_ino_file(lock_file)?;
    Ok(MountIdentity {
        layer_id: layer_id.to_string(),
        mount_id: random_hex_id(),
        layer_dev,
        layer_ino,
        lock_dev,
        lock_ino,
        pid: std::process::id(),
    })
}

/// 为客户端请求收集目标 `layer` 目录的实际磁盘身份（用于发给守护核对，识破 `cp -a` 副本）。
pub fn inspect_layer_identity(
    layer: &Path,
    expected_mount_id: Option<&str>,
) -> Result<MountIdentity> {
    let layer_id = read_layer_id(layer)?.unwrap_or_default();
    let (layer_dev, layer_ino) = imp::dev_ino_path(layer)?;
    let lock_path = layer.join("lock");
    let (lock_dev, lock_ino) = imp::dev_ino_path(&lock_path).unwrap_or((0, 0));
    Ok(MountIdentity {
        layer_id,
        mount_id: expected_mount_id.unwrap_or_default().to_string(),
        layer_dev,
        layer_ino,
        lock_dev,
        lock_ino,
        pid: std::process::id(),
    })
}

/// 检查请求里携带的身份是否与活挂载完全一致（层号、挂载号、层 inode 与锁 inode 全对上）。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn identity_matches(live: &MountIdentity, req: &MountIdentity) -> bool {
    !live.layer_id.is_empty()
        && !live.mount_id.is_empty()
        && live.layer_id == req.layer_id
        && live.mount_id == req.mount_id
        && live.layer_dev == req.layer_dev
        && live.layer_ino == req.layer_ino
        && live.lock_dev == req.lock_dev
        && live.lock_ino == req.lock_ino
}

/// 原子写 `<layer>/control`（JSON 格式，含套接字路径和挂载身份）。
pub(crate) fn write_control_record(
    layer: &Path,
    socket: &Path,
    identity: &MountIdentity,
) -> Result<()> {
    let rec = ControlRecord {
        socket: socket.to_path_buf(),
        identity: Some(identity.clone()),
    };
    let mut bytes = serde_json::to_vec(&rec).map_err(|e| Error::new("io", e.to_string()))?;
    bytes.push(b'\n');
    let path = layer.join(CONTROL_FILE);
    fsutil::write_private_atomic(&path, &bytes, true, true).map_err(|e| io_error(&path, e))
}

/// 读取 `<layer>/control`；兼容旧版单行套接字路径格式（过渡兼容：旧活挂载全部卸完后可删）。
pub(crate) fn read_control_record(layer: &Path) -> Result<Option<ControlRecord>> {
    let path = layer.join(CONTROL_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error(&path, e)),
    };
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.first() == Some(&b'{') {
        let rec: ControlRecord = serde_json::from_slice(trimmed)
            .map_err(|e| Error::new("io", format!("{} 不是合法 JSON：{e}", path.display())))?;
        return Ok(Some(rec));
    }
    // 兼容旧版纯路径单行格式。
    Ok(Some(ControlRecord {
        socket: imp::path_from_bytes(trimmed),
        identity: None,
    }))
}

pub(crate) fn remove_control_record(layer: &Path) {
    let _ = std::fs::remove_file(layer.join(CONTROL_FILE));
}

/// 写守护进程 PID 到 `<layer>/pid`（L4）。
pub(crate) fn write_pid(layer: &Path, pid: u32) -> Result<()> {
    let path = layer.join(PID_FILE);
    fsutil::write_private_atomic(&path, format!("{pid}\n").as_bytes(), true, true)
        .map_err(|e| io_error(&path, e))
}

/// 读 `<layer>/pid`；不存在或格式不对返回 `None`。
pub fn read_pid(layer: &Path) -> Option<u32> {
    std::fs::read_to_string(layer.join(PID_FILE))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
}

pub(crate) fn remove_pid(layer: &Path) {
    let _ = std::fs::remove_file(layer.join(PID_FILE));
}

/// 写时复制挂载写进 `/proc/self/mountinfo` 源名字段的格式：`aigit-readfs.<layer_id>.<mount_id>`。
pub(crate) fn fsname_for_cow(layer_id: &str, mount_id: &str) -> String {
    format!("{FSNAME_PREFIX}{layer_id}.{mount_id}")
}

/// 照穿挂载写进 `/proc/self/mountinfo` 源名字段的格式：`aigit-readfs.run.<mount_id>`。
pub(crate) fn fsname_for_run(mount_id: &str) -> String {
    format!("{FSNAME_RUN_PREFIX}{mount_id}")
}

/// 从 `/proc/self/mountinfo` 的源名解析出写时复制的 `(layer_id, mount_id)`；非 CoW 或旧版返回 `None`。
pub(crate) fn parse_cow_fsname(fsname: &str) -> Option<(&str, &str)> {
    let rest = fsname.strip_prefix(FSNAME_PREFIX)?;
    if rest.starts_with("run.") {
        return None;
    }
    let (layer_id, mount_id) = rest.split_once('.')?;
    (is_valid_id(layer_id) && is_valid_id(mount_id)).then_some((layer_id, mount_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_id_and_fsname_roundtrip() {
        let a = random_hex_id();
        let b = random_hex_id();
        assert!(is_valid_id(&a));
        assert!(is_valid_id(&b));
        assert_ne!(a, b);

        let fsname = fsname_for_cow(&a, &b);
        assert_eq!(parse_cow_fsname(&fsname), Some((a.as_str(), b.as_str())));
        assert_eq!(parse_cow_fsname(&fsname_for_run(&a)), None);
        assert_eq!(parse_cow_fsname("aigit-readfs"), None);
    }

    #[test]
    fn identity_matching_rejects_any_field_mismatch() {
        let base = MountIdentity {
            layer_id: random_hex_id(),
            mount_id: random_hex_id(),
            layer_dev: 1,
            layer_ino: 100,
            lock_dev: 1,
            lock_ino: 200,
            pid: 42,
        };
        assert!(identity_matches(&base, &base));

        let mut diff_ino = base.clone();
        diff_ino.layer_ino = 101;
        assert!(!identity_matches(&base, &diff_ino));

        let mut diff_lock = base.clone();
        diff_lock.lock_ino = 201;
        assert!(!identity_matches(&base, &diff_lock));

        let mut diff_mount = base.clone();
        diff_mount.mount_id = random_hex_id();
        assert!(!identity_matches(&base, &diff_mount));
    }
}
