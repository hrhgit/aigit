//! 还不支持的系统：编译得过，用的时候明确报 `unsupported`，不静默（M22）。

use crate::identity::MountIdentity;
use crate::layers::Layers;
use crate::record::Recorder;
use crate::{Error, Result};
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn unsupported() -> Error {
    Error::new(
        "unsupported",
        format!(
            "aigit-readfs 现在只支持 Linux（FUSE），这个系统（{}）还不支持",
            std::env::consts::OS
        ),
    )
}

/// 平台级支持检查：非 Linux 统一返回 `unsupported`（M22）。
pub fn check_platform() -> Result<()> {
    Err(unsupported())
}

pub fn check() -> Result<()> {
    Err(unsupported())
}

pub fn is_hardlink_degraded(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::Unsupported | ErrorKind::PermissionDenied
    )
}

pub fn is_hardlink_benign_fallback(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::NotFound
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadfsMount {
    pub kernel_mount_id: u64,
    pub dev: u64,
    pub mountpoint: PathBuf,
    pub fsname: String,
}

#[derive(Debug, Clone)]
pub struct MountTable;

impl MountTable {
    pub fn read() -> Result<Self> {
        Err(unsupported())
    }

    pub fn is_mounted(&self, _mountpoint: &Path) -> bool {
        false
    }

    pub fn dev_at(&self, _mountpoint: &Path) -> Option<u64> {
        None
    }

    pub fn find_readfs(&self, _mountpoint: &Path) -> Option<ReadfsMount> {
        None
    }

    pub fn readfs_mounts(&self) -> Vec<ReadfsMount> {
        Vec::new()
    }

    pub fn has_live_mount(&self, _mountpoint: &Path, _fsname: &str) -> bool {
        false
    }

    pub fn find_by_fsname(&self, _fsname: &str) -> Option<ReadfsMount> {
        None
    }
}

pub fn create_private_dir(_path: &Path) -> Result<PathBuf> {
    Err(unsupported())
}

pub fn base_dir() -> Result<PathBuf> {
    Err(unsupported())
}

pub fn short_control_dir() -> Result<PathBuf> {
    Err(unsupported())
}

pub fn runtime_lock_dir() -> Result<PathBuf> {
    Err(unsupported())
}

pub fn dev_ino_path(_path: &Path) -> Result<(u64, u64)> {
    Err(unsupported())
}

pub fn dev_ino_file(_file: &File) -> Result<(u64, u64)> {
    Err(unsupported())
}

pub fn read_readfs_mounts() -> Result<Vec<ReadfsMount>> {
    Err(unsupported())
}

pub fn find_readfs_mount(_mountpoint: &Path) -> Result<Option<ReadfsMount>> {
    Err(unsupported())
}

pub fn is_mounted(_mountpoint: &Path) -> Result<bool> {
    Err(unsupported())
}

pub fn is_enotconn_timeout(_mountpoint: &Path) -> bool {
    false
}

pub fn is_dead_readfs_mount(_mountpoint: &Path) -> Result<bool> {
    Err(unsupported())
}

pub fn force_unmount(_mountpoint: &Path) -> Result<()> {
    Err(unsupported())
}

pub fn cleanup_dead_sockets(_dir: &Path) {}

pub fn cleanup_dead_socket_file(_path: &Path) {}

pub fn exit_code(status: &std::process::ExitStatus) -> (i32, Option<i32>) {
    (status.code().unwrap_or(1), None)
}

pub fn path_bytes(p: &Path) -> Vec<u8> {
    p.to_string_lossy().into_owned().into_bytes()
}

pub fn path_from_bytes(b: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(b).into_owned())
}

pub fn symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

pub fn set_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

pub fn file_mode(_meta: &std::fs::Metadata) -> u32 {
    0
}

pub fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

pub fn file_stamp(meta: &std::fs::Metadata) -> [i64; 8] {
    [meta.len() as i64, 0, 0, 0, 0, 0, 0, 0]
}

pub fn block_stop_signals() -> Result<()> {
    Err(unsupported())
}

pub fn wait_stop_signal() -> Result<i32> {
    Err(unsupported())
}

pub fn try_take_stop_signal() -> Option<i32> {
    None
}

pub fn stdin_is_tty() -> bool {
    false
}

pub fn prepare_child(_cmd: &mut std::process::Command, _unblock_stop: bool, _own_pgrp: bool) {}

pub fn send_signal(_pid: u32, _sig: i32, _pgrp: bool) {}

pub fn pgrp_alive(_pid: u32) -> bool {
    false
}

pub fn prepare_detached(_cmd: &mut std::process::Command) {}

pub const SIGKILL: i32 = 9;

pub(crate) struct ControlConfig<'a> {
    pub candidates: &'a [PathBuf],
    pub layer_path: &'a Path,
    pub identity: MountIdentity,
    pub allow_stop: bool,
}

pub struct Session;

/// 非 Linux 明确报 `unsupported`，绝不返回 `Ok(None)` 静默通过（M22）。
pub fn control_request(
    _path: &Path,
    _req: &serde_json::Value,
) -> Result<Option<serde_json::Value>> {
    Err(unsupported())
}

pub(crate) fn mount(
    _layers: Arc<Layers>,
    _mountpoint: &Path,
    _recorder: Arc<Recorder>,
    _control: Option<ControlConfig<'_>>,
) -> Result<Session> {
    Err(unsupported())
}

impl Session {
    pub fn control_path(&self) -> Option<&Path> {
        None
    }

    pub fn unmount(self, _mountpoint: &Path) -> Result<bool> {
        Err(unsupported())
    }
}
