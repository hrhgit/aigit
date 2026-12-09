//! 层身份、唯一活状态记录（`<layer>/control`）与统一挂载身份核对（C1 / C11 / C13）。
//!
//! - 持久事实：`<layer>/id`（32 位随机层身份）、`<layer>/lower`（当前下层）、工作树 `config.worktree`
//!   （`aigit-readfs.layer`、`aigit-readfs.layerId`）；删除冗余的 `<layer>/pid` 与 `<layer>/mountpoint`；
//! - 活记录：挂载活着时只有 `<layer>/control` 一份 JSON（`LiveRecord`：pid、mountpoint、socket、lower、
//!   mount_id、layer_id 及层与锁的 dev/ino），挂上成功后原子写一次，卸载成功后删除；
//! - 活不活不轻信 `<layer>/control` 本身，必须与 `/proc/self/mountinfo` 里的
//!   `fsname = aigit-readfs.<layer_id>.<mount_id>` 对上才算挂着；
//! - 所有挂载/卸载入口共用同一套 `verify_mount_identity` 与 `verify_expected_layer_id`。

use crate::compat;
use crate::config::{
    self, WorktreeLayer, find_candidate_repos, find_repo, layer_of, read_layer_tree_gitdir,
    resolve_gitdir_pointer,
};
use crate::slots::io_error;
use crate::{Error, Result, imp};
use aigit_plugin_kit::fsutil::{self, normalize_path};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 层目录持久随机身份文件。
pub const LAYER_ID_FILE: &str = "id";
/// 活挂载的唯一 JSON 状态记录文件（pid、挂载点、套接字、下层、mount_id 与身份字段）。
pub(crate) const CONTROL_FILE: &str = "control";

const FSNAME_PREFIX: &str = "aigit-readfs.";
#[cfg(target_os = "linux")]
const FSNAME_RUN_PREFIX: &str = "aigit-readfs.run.";

/// 一次活挂载的 6 字段核心身份（不再混入 `pid`，6 个字段全部参与 `identity_matches`，C13）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountIdentity {
    pub layer_id: String,
    pub mount_id: String,
    pub layer_dev: u64,
    pub layer_ino: u64,
    pub lock_dev: u64,
    pub lock_ino: u64,
}

/// 存在 `<layer>/control` 里的唯一活挂载 JSON 记录（C1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveRecord {
    pub pid: u32,
    pub mountpoint: PathBuf,
    pub socket: PathBuf,
    pub lower: PathBuf,
    pub mount_id: String,
    pub layer_id: String,
    pub layer_dev: u64,
    pub layer_ino: u64,
    pub lock_dev: u64,
    pub lock_ino: u64,
}

impl LiveRecord {
    pub fn new(
        pid: u32,
        mountpoint: PathBuf,
        socket: PathBuf,
        lower: PathBuf,
        id: &MountIdentity,
    ) -> Self {
        Self {
            pid,
            mountpoint,
            socket,
            lower,
            mount_id: id.mount_id.clone(),
            layer_id: id.layer_id.clone(),
            layer_dev: id.layer_dev,
            layer_ino: id.layer_ino,
            lock_dev: id.lock_dev,
            lock_ino: id.lock_ino,
        }
    }

    pub fn identity(&self) -> MountIdentity {
        MountIdentity {
            layer_id: self.layer_id.clone(),
            mount_id: self.mount_id.clone(),
            layer_dev: self.layer_dev,
            layer_ino: self.layer_ino,
            lock_dev: self.lock_dev,
            lock_ino: self.lock_ino,
        }
    }

    pub fn fsname(&self) -> String {
        fsname_for_cow(&self.layer_id, &self.mount_id)
    }
}

/// `<layer>/control` 读出的记录（含 `compat.rs` 的旧版单行套接字路径兼容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ControlEntry {
    Live(LiveRecord),
    LegacySocket(PathBuf),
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
    })
}

/// 检查请求里携带的 6 字段身份是否与活挂载完全一致。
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

/// 原子写 `<layer>/control`（唯一活记录 JSON；活状态随进程生死，只要求原子改名无需双 fsync）。
pub(crate) fn write_live_record(layer: &Path, rec: &LiveRecord) -> Result<()> {
    let mut bytes = serde_json::to_vec(rec).map_err(|e| Error::new("io", e.to_string()))?;
    bytes.push(b'\n');
    let path = layer.join(CONTROL_FILE);
    fsutil::write_private_atomic(&path, &bytes, false, false).map_err(|e| io_error(&path, e))
}

/// 读取 `<layer>/control`；兼容 `compat.rs` 里登记的旧版单行套接字路径。
pub(crate) fn read_control_entry(layer: &Path) -> Result<Option<ControlEntry>> {
    let path = layer.join(CONTROL_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error(&path, e)),
    };
    if let Some(sock) = compat::parse_legacy_control_line(&bytes) {
        return Ok(Some(ControlEntry::LegacySocket(sock)));
    }
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    if trimmed.is_empty() {
        return Ok(None);
    }
    let rec: LiveRecord = serde_json::from_slice(trimmed)
        .map_err(|e| Error::new("io", format!("{} 不是合法 JSON：{e}", path.display())))?;
    Ok(Some(ControlEntry::Live(rec)))
}

pub(crate) fn remove_live_record(layer: &Path) {
    let _ = std::fs::remove_file(layer.join(CONTROL_FILE));
}

/// 读当前活记录里的 PID（先经 `MountTable` 核对挂载仍在内核挂载表里，防陈旧 PID 误报，C1）。
pub(crate) fn verified_live_pid(layer: &Path, table: &imp::MountTable) -> Option<u32> {
    let Ok(Some(ControlEntry::Live(rec))) = read_control_entry(layer) else {
        return None;
    };
    table
        .has_live_mount(&rec.mountpoint, &rec.fsname())
        .then_some(rec.pid)
}

/// 查一个层在 `MountTable` 中是否真的处于活挂载（记录与 `mountinfo` `fsname` 对上且层锁被活进程持有，C1）。
pub(crate) fn active_live_record(
    layer: &Path,
    table: &imp::MountTable,
) -> Result<Option<LiveRecord>> {
    let Some(ControlEntry::Live(rec)) = read_control_entry(layer)? else {
        return Ok(None);
    };
    if !table.has_live_mount(&rec.mountpoint, &rec.fsname()) {
        return Ok(None);
    }
    let locked = fsutil::probe_lock_busy(&layer.join("lock"))
        .map_err(|e| io_error(&layer.join("lock"), e))?;
    Ok(locked.then_some(rec))
}

/// 查该层的“家”挂载点（即登记它的那个 git 工作树 `<wt_gitdir>/gitdir` 指向的工作目录，用时现算，C1）。
pub fn home_mountpoint(layer: &Path) -> Option<PathBuf> {
    let layer_norm = normalize_path(layer);
    if let Some(wt_gitdir) = read_layer_tree_gitdir(&layer_norm, None)
        && let Ok(raw) = std::fs::read_to_string(wt_gitdir.join("gitdir"))
        && let Some(wt_dir) = resolve_gitdir_pointer(&wt_gitdir, &raw).parent()
    {
        return Some(normalize_path(wt_dir));
    }
    // 兜底：若 `tree/.git` 是相对路径且层放在自定义目录，则顺着仓库查一次工作树表。
    if let Ok(Some(common_dir)) = find_repo(
        None,
        std::env::current_dir().ok().as_deref(),
        Some(&layer_norm),
        None,
    ) && let Ok(wts) = config::list_worktrees(&common_dir)
    {
        for wt in wts {
            if let Ok(Some(wl)) = layer_of(&wt.gitdir)
                && wl.layer == layer_norm
            {
                return wt.workdir;
            }
        }
    }
    None
}

/// 层当前（已核对 `mountinfo`）的挂载点，或未挂载时的工作树“家”挂载点（C1）。
pub(crate) fn current_or_home_mountpoint(
    layer: &Path,
    table: &imp::MountTable,
) -> Result<Option<PathBuf>> {
    if let Some(ControlEntry::Live(rec)) = read_control_entry(layer)?
        && table.has_live_mount(&rec.mountpoint, &rec.fsname())
    {
        return Ok(Some(rec.mountpoint));
    }
    if let Some(id) = read_layer_id(layer)?
        && let Some(m) = table
            .readfs_mounts()
            .into_iter()
            .rfind(|m| parse_cow_fsname(&m.fsname).is_some_and(|(lid, _)| lid == id))
    {
        return Ok(Some(m.mountpoint));
    }
    Ok(home_mountpoint(layer))
}

/// 统一校验工作树登记的预期层身份号：只要工作树记了 `layerId`，层目录不存在或 `<layer>/id` 缺失一律拒收（C11）。
pub fn verify_expected_layer_id(layer: &Path, expected_id: Option<&str>) -> Result<()> {
    let Some(want) = expected_id else {
        if !layer.is_dir() {
            return Err(Error::new(
                "io",
                format!(
                    "工作树登记的层目录 {} 不存在（可能已被移动）",
                    layer.display()
                ),
            ));
        }
        return Ok(());
    };
    if !layer.is_dir() {
        return Err(Error::new(
            "conflict",
            format!(
                "工作树登记的层目录 {} 不存在（期望层身份 {}），拒绝操作",
                layer.display(),
                &want[..8.min(want.len())]
            ),
        ));
    }
    let actual = read_layer_id(layer)?;
    if actual.as_deref() != Some(want) {
        return Err(Error::new(
            "conflict",
            format!(
                "层目录 {} 的身份与工作树登记的身份（{}）不符或缺失，拒绝操作",
                layer.display(),
                &want[..8.min(want.len())]
            ),
        ));
    }
    Ok(())
}

/// 统一的挂载身份核对函数（C11）：所有挂载入口（`cow mount`、`cow run --mountpoint`、
/// `Mount::cow_at`、`Mount::cow`、`cow init`、`cow connect`）全部调用此函数。
pub fn verify_mount_identity(
    explicit_repo: Option<&Path>,
    cwd: Option<&Path>,
    lower: Option<&Path>,
    layer: &Path,
    target_mp: Option<&Path>,
) -> Result<()> {
    let layer_norm = normalize_path(layer);
    let actual_id = if layer_norm.is_dir() {
        read_layer_id(&layer_norm)?
    } else {
        None
    };
    let mp_norm = target_mp.map(normalize_path);

    // 1. 若层自身关联着工作树（`tree/.git` 或 `<wt_gitdir>/aigit-cow`），核对工作树登记的层路径与层身份（M14）。
    let mut checked_wt: Option<(PathBuf, WorktreeLayer)> = None;
    if let Some(wt_gitdir) = read_layer_tree_gitdir(&layer_norm, mp_norm.as_deref())
        && wt_gitdir.is_dir()
        && let Some(wl) = layer_of(&wt_gitdir)?
    {
        check_layer_matches_worktree(&layer_norm, actual_id.as_deref(), &wl, &wt_gitdir)?;
        checked_wt = Some((wt_gitdir, wl));
    }

    // 2. 若目标挂载点属于任意候选仓库里已登记的工作树，核对注册层路径与层身份（M18 / C11）。
    let Some(mp) = mp_norm else {
        return Ok(());
    };
    for common_dir in find_candidate_repos(explicit_repo, cwd, Some(&layer_norm), lower)? {
        for wt in config::list_worktrees(&common_dir)? {
            if wt.workdir.as_deref() != Some(mp.as_path()) {
                continue;
            }
            let wl = match &checked_wt {
                Some((gd, wl)) if *gd == wt.gitdir => Some(wl.clone()),
                _ => layer_of(&wt.gitdir)?,
            };
            if let Some(wl) = wl {
                if wl.layer != layer_norm {
                    return Err(Error::new(
                        "conflict",
                        format!(
                            "挂载点 {} 已登记给写时复制层 {}，拒绝用 {} 顶替挂载",
                            mp.display(),
                            wl.layer.display(),
                            layer_norm.display()
                        ),
                    ));
                }
                if let Some(want) = wl.layer_id.as_deref()
                    && actual_id.as_deref() != Some(want)
                {
                    return Err(Error::new(
                        "conflict",
                        format!(
                            "挂载点 {} 登记的层身份（{}）与当前层不符或缺失，拒绝挂载",
                            mp.display(),
                            &want[..8.min(want.len())]
                        ),
                    ));
                }
            }
            return Ok(());
        }
    }
    Ok(())
}

fn check_layer_matches_worktree(
    layer_norm: &Path,
    actual_id: Option<&str>,
    wl: &WorktreeLayer,
    wt_gitdir: &Path,
) -> Result<()> {
    if wl.layer != layer_norm {
        return Err(Error::new(
            "conflict",
            format!(
                "层目录 {} 与工作树（{}）登记的层路径 {} 不符（层目录可能被移动或复制），拒绝挂载",
                layer_norm.display(),
                wt_gitdir.display(),
                wl.layer.display()
            ),
        ));
    }
    if let Some(want) = wl.layer_id.as_deref()
        && actual_id != Some(want)
    {
        return Err(Error::new(
            "conflict",
            format!(
                "层目录 {} 的身份与工作树登记的身份（{}）不符或缺失，拒绝挂载",
                layer_norm.display(),
                &want[..8.min(want.len())]
            ),
        ));
    }
    Ok(())
}

/// 写时复制挂载写进 `/proc/self/mountinfo` 源名字段的格式：`aigit-readfs.<layer_id>.<mount_id>`。
pub(crate) fn fsname_for_cow(layer_id: &str, mount_id: &str) -> String {
    format!("{FSNAME_PREFIX}{layer_id}.{mount_id}")
}

/// 照穿挂载写进 `/proc/self/mountinfo` 源名字段的格式：`aigit-readfs.run.<mount_id>`。
#[cfg(target_os = "linux")]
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
        #[cfg(target_os = "linux")]
        assert_eq!(parse_cow_fsname(&fsname_for_run(&a)), None);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(parse_cow_fsname(&format!("aigit-readfs.run.{a}")), None);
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
