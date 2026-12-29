//! 当前可执行文件路径（保留 `current` 软链/目录联接）与文件变更探测。
//!
//! 身份采用跨平台两级比较：先用 `file_stamp`（OS 文件身份 `dev+ino`/`卷号+文件索引`、
//! 字节长度与修改时间）零读取快判；元数据变化时再流式计算 64 位 FNV-1a 内容摘要，
//! 既避免 `touch` 误报，也能在升级覆盖或切换软链/联接后准确检出。读不到文件时返回
//! [`ExeStatus::Unreadable`]，调用方不退出。

use super::{FileStamp, file_identity, file_stamp, find_in_dir, on_path};
use crate::util::Fnv1a64;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// 流式计算可执行文件摘要时的读缓冲大小（64 KiB）。
const HASH_BUF_SIZE: usize = 64 * 1024;

/// 重新检查程序文件与启动时是否一致的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExeStatus {
    /// 与启动时是同一份程序文件（未变）。
    Same,
    /// 同一路径上的程序文件已换成内容不同的一份。
    Changed,
    /// 当前读不到或无法访问该路径（例如正处在联接切换瞬间或已被删除）。
    Unreadable,
}

/// 进程启动时通过的路径（保留软链/目录联接，如 `~/.local/aigit/current/bin/aigit-multi`）。
///
/// Linux 上 `std::env::current_exe()` 读 `/proc/self/exe` 会解开软链，升级切换 `current` 后
/// 旧版本目录里的文件没变就察觉不到。因此优先按 `argv[0]`（绝对路径、相对启动目录或 `PATH`）
/// 还原未解软链的路径，并与 `current_exe()` 核对 OS 文件身份一致后才采用；核对不上时退回
/// `current_exe()`（Windows 上 `GetModuleFileNameW` 本身就保留目录联接）。
pub fn invoked_exe() -> io::Result<PathBuf> {
    let real = std::env::current_exe()?;
    let Some(real_id) = file_identity(&real) else {
        return Ok(real);
    };
    if let Some(arg0) = std::env::args_os().next().filter(|a| !a.is_empty())
        && let Some(cand) = resolve_arg0(Path::new(&arg0))
        && file_identity(&cand) == Some(real_id)
    {
        return Ok(cand);
    }
    Ok(real)
}

pub const PLUGIN_LAUNCHER_ENV: &str = "AIGIT_PLUGIN_LAUNCHER";

/// Stable alias supplied by the independent package launcher for this package's executable.
pub fn plugin_launcher() -> Option<PathBuf> {
    let launcher = PathBuf::from(std::env::var_os(PLUGIN_LAUNCHER_ENV)?);
    let real = std::env::current_exe().ok()?;
    let launcher_bin = launcher.parent()?;
    let current = launcher_bin.parent()?;
    let real_bin = real.parent()?;
    let package = real_bin.parent()?.parent()?;
    (launcher.is_absolute()
        && launcher.file_name() == real.file_name()
        && launcher_bin.ends_with("bin")
        && real_bin.ends_with("bin")
        && current.ends_with("current")
        && launcher.is_file()
        && crate::fsutil::same_dir(current.parent()?, package))
    .then_some(launcher)
}

fn resolve_arg0(arg0: &Path) -> Option<PathBuf> {
    if arg0.components().count() > 1 {
        let abs = if arg0.is_absolute() {
            arg0.to_path_buf()
        } else {
            std::env::current_dir().ok()?.join(arg0)
        };
        if abs.is_file() {
            return Some(abs);
        }
        let parent = abs.parent()?;
        let name = abs.file_name()?.to_str()?;
        find_in_dir(parent, name)
    } else {
        arg0.to_str().and_then(on_path)
    }
}

/// 记住启动时的程序文件路径与身份，供常驻进程每轮醒来检测程序是否已升级替换。
#[derive(Debug, Clone)]
pub struct ExeWatch {
    path: PathBuf,
    fingerprint: ExeFingerprint,
}

/// 常驻进程启动时记录的程序身份。status 用自己的程序路径比对，避免跟着旧目录查旧程序。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExeFingerprint {
    stamp: FileStamp,
    digest: u64,
}

impl ExeFingerprint {
    pub fn check_current(&self) -> ExeStatus {
        match invoked_exe() {
            Ok(path) => self.check_path(&path),
            Err(_) => ExeStatus::Unreadable,
        }
    }

    fn check_path(&self, path: &Path) -> ExeStatus {
        let Some(cur_stamp) = file_stamp(path) else {
            return ExeStatus::Unreadable;
        };
        if cur_stamp == self.stamp {
            return ExeStatus::Same;
        }
        if cur_stamp.len != self.stamp.len {
            return ExeStatus::Changed;
        }
        let Ok(cur_digest) = file_fnv1a64(path) else {
            return ExeStatus::Unreadable;
        };
        if cur_digest != self.digest {
            ExeStatus::Changed
        } else {
            ExeStatus::Same
        }
    }
}

impl ExeWatch {
    /// 捕获当前进程启动路径的文件身份与内容摘要；取不到或读不到返回 `None`。
    pub fn for_current_exe() -> Option<Self> {
        let path = invoked_exe().ok()?;
        Self::from_path(path)
    }

    /// 捕获给定路径的文件身份与内容摘要；不存在或读不到返回 `None`。
    pub fn from_path(path: PathBuf) -> Option<Self> {
        let stamp = file_stamp(&path)?;
        let digest = file_fnv1a64(&path).ok()?;
        Some(Self {
            path,
            fingerprint: ExeFingerprint { stamp, digest },
        })
    }

    /// 监视的程序文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 重新检查同一路径上的程序文件是否已换成另一份。
    ///
    /// - 读不到文件时返回 [`ExeStatus::Unreadable`]；
    /// - OS 文件身份 + 长度 + 修改时间全相同时直接走零读取快路径返回 [`ExeStatus::Same`]；
    /// - 元数据有变时读取文件计算 FNV-1a-64 摘要：长度或摘要不同返回 [`ExeStatus::Changed`]，
    ///   内容仍完全一致（如仅改了 mtime）返回 [`ExeStatus::Same`]。
    pub fn check(&self) -> ExeStatus {
        self.fingerprint.check_path(&self.path)
    }

    pub fn fingerprint(&self) -> ExeFingerprint {
        self.fingerprint
    }

    /// 程序文件是否明确已换成另一份（`Unreadable` 与 `Same` 均返回 `false`）。
    pub fn has_changed(&self) -> bool {
        self.check() == ExeStatus::Changed
    }
}

fn file_fnv1a64(path: &Path) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let mut hasher = Fnv1a64::new();
    let mut buf = [0u8; HASH_BUF_SIZE];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finish())
}
