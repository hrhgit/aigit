//! 还不支持的系统：编译得过，用的时候明确说不支持，不静默。

use crate::layers::Layers;
use crate::record::Recorder;
use crate::{Error, Result};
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

pub fn check() -> Result<()> {
    Err(unsupported())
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

pub fn is_mounted(_mountpoint: &Path) -> Result<bool> {
    Err(unsupported())
}

pub fn is_dead_readfs_mount(_mountpoint: &Path) -> Result<bool> {
    Err(unsupported())
}

pub fn dead_explicit_mounts() -> Result<Vec<PathBuf>> {
    Err(unsupported())
}

pub fn mounted_under(_base: &Path) -> Result<Vec<PathBuf>> {
    Err(unsupported())
}

pub fn force_unmount(_mountpoint: &Path) -> Result<()> {
    Err(unsupported())
}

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

pub struct Session;

/// 问挂着层的进程：这里挂不上，所以没有人在收。
pub fn control_request(
    _path: &Path,
    _req: &serde_json::Value,
) -> Result<Option<serde_json::Value>> {
    Ok(None)
}

pub fn mount(
    _layers: Layers,
    _mountpoint: &Path,
    _recorder: Arc<Recorder>,
    _control: Option<&Path>,
    _allow_stop: bool,
) -> Result<Session> {
    Err(unsupported())
}

impl Session {
    pub fn unmount(self, _mountpoint: &Path) -> Result<bool> {
        Err(unsupported())
    }
}
