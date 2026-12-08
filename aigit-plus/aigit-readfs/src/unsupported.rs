//! 还不支持的系统：编译得过，用的时候明确说不支持，不静默。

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

pub fn base_dir() -> Result<PathBuf> {
    Err(unsupported())
}

pub fn is_mounted(_mountpoint: &Path) -> Result<bool> {
    Err(unsupported())
}

pub fn force_unmount(_mountpoint: &Path) -> Result<()> {
    Err(unsupported())
}

pub fn exit_code(status: &std::process::ExitStatus) -> (i32, Option<i32>) {
    (status.code().unwrap_or(1), None)
}

pub struct Session;

pub fn mount(_source: &Path, _mountpoint: &Path, _recorder: Arc<Recorder>) -> Result<Session> {
    Err(unsupported())
}

impl Session {
    pub fn unmount(self, _mountpoint: &Path) -> Result<bool> {
        Err(unsupported())
    }
}
