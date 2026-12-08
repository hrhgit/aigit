//! aigit-readfs：透明的读文件记录层。
//!
//! 把一个目录原样挂到一个临时挂载点，读写都照穿到原目录，只记下经过挂载点碰过哪些文件
//! （见 [`Record`]）。它是 aigit-test 运行时读集的来源，也是以后写时复制工作目录的底层
//! （见 `docs/plus/readfs.md`）。
//!
//! 只有 Linux（FUSE）能用。系统相关的代码都在 `linux/` 里；别的系统编译得过，
//! 挂的时候报 `unsupported`。
//!
//! ```no_run
//! let mount = aigit_readfs::Mount::new("/path/to/dir")?;
//! std::process::Command::new("cargo").arg("build").current_dir(mount.mountpoint()).status().ok();
//! let done = mount.unmount()?;
//! println!("{:?}", done.record.read);
//! # Ok::<(), aigit_readfs::Error>(())
//! ```

// 编号表和记一笔只有真能挂的系统用得上。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod nodes;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod record;
mod slots;

#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod imp;
#[cfg(not(target_os = "linux"))]
#[path = "unsupported.rs"]
mod imp;

pub use record::{Kind, Record};

use record::Recorder;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 出错时给人和程序看的东西：一个错误码和一句话。
///
/// 错误码：`unsupported`（这个系统不支持，或者这台机器没有 FUSE）、`mount`（挂不上）、
/// `unmount`（卸不掉）、`busy`（同一个目录挂了太多次）、`io`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// 是不是“挂不上”：这个系统、这台机器用不了，或者挂的那一步失败了。
    pub fn is_mount_failure(&self) -> bool {
        matches!(self.code, "unsupported" | "mount" | "busy")
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// 这台机器能不能挂：不能时说明为什么。不真的挂。
pub fn check() -> Result<()> {
    imp::check()
}

/// 命令的退出码，和被哪个信号杀掉（这个系统有信号时）。被信号杀掉时退出码是 128 加信号号。
pub fn exit_code(status: &std::process::ExitStatus) -> (i32, Option<i32>) {
    imp::exit_code(status)
}

/// 卸掉被杀掉的进程留下的挂载点，返回卸了哪些。[`Mount::new`] 每次都会先做一遍。
pub fn clean_stale() -> Result<Vec<PathBuf>> {
    imp::check()?;
    slots::clean_stale(&imp::base_dir()?)
}

/// 卸载以后交出来的东西。
#[derive(Debug, Clone)]
pub struct Unmounted {
    pub record: Record,
    /// 有进程还在用挂载点，只能懒卸载。
    pub lazy: bool,
}

/// 一个挂着的目录。丢掉时自动卸载；要拿记录、要知道卸没卸掉，用 [`Mount::unmount`]。
pub struct Mount {
    source: PathBuf,
    recorder: Arc<Recorder>,
    session: Option<imp::Session>,
    // 放在 `session` 后面：先卸载，再放开挂载点的锁。
    slot: slots::Slot,
}

impl Mount {
    /// 把 `dir` 挂到一个临时挂载点。同一个目录每次挂到同一个地方（同时挂几次时各占一个）。
    pub fn new(dir: impl AsRef<Path>) -> Result<Self> {
        imp::check()?;
        let dir = dir.as_ref();
        let source = std::fs::canonicalize(dir).map_err(|e| slots::io_error(dir, e))?;
        if !source.is_dir() {
            return Err(Error::new("io", format!("{} 不是目录", source.display())));
        }
        let base = imp::base_dir()?;
        slots::clean_stale(&base)?;
        let slot = slots::claim(&base, &source)?;
        let recorder = Arc::new(Recorder::default());
        let session = imp::mount(&source, &slot.mountpoint, recorder.clone())?;
        Ok(Self {
            source,
            recorder,
            session: Some(session),
            slot,
        })
    }

    /// 原目录（绝对路径）。
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// 挂载点：在这里面读写就是在原目录里读写。
    pub fn mountpoint(&self) -> &Path {
        &self.slot.mountpoint
    }

    /// 原目录里的一个路径在挂载点里的样子；不在原目录里时是 `None`。
    pub fn translate(&self, path: &Path) -> Option<PathBuf> {
        let rel = path.strip_prefix(&self.source).ok()?;
        Some(self.mountpoint().join(rel))
    }

    /// 到现在为止的记录，不卸载。
    pub fn record(&self) -> Record {
        self.recorder.snapshot()
    }

    /// 卸载，交出记录。
    ///
    /// 还有进程在用挂载点（比如命令留在后台的进程）时卸不干净，改成懒卸载：挂载点马上
    /// 从路径上拿掉，那些进程用完了再真正断开。这时 [`Unmounted::lazy`] 为真，记录截到
    /// 卸载这一刻。
    pub fn unmount(mut self) -> Result<Unmounted> {
        let lazy = self.unmount_inner()?;
        Ok(Unmounted {
            record: self.recorder.snapshot(),
            lazy,
        })
    }

    fn unmount_inner(&mut self) -> Result<bool> {
        match self.session.take() {
            Some(session) => session.unmount(&self.slot.mountpoint),
            None => Ok(false),
        }
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        let _ = self.unmount_inner();
    }
}
