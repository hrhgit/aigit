//! aigit-readfs：透明的读文件记录层。
//!
//! 把一个目录原样挂到一个临时挂载点，读写都照穿到原目录，只记下经过挂载点碰过哪些文件
//! （见 [`Record`]）。它是 aigit-test 运行时读集的来源，也是写时复制工作目录的底层
//! （见 `docs/plus/readfs.md`、`docs/plus/cow/`）。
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
mod cow;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod layers;
pub mod lower;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod nodes;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod record;
mod slots;
mod whiteouts;

#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod imp;
#[cfg(not(target_os = "linux"))]
#[path = "unsupported.rs"]
mod imp;

pub use cow::{Changes, changes, read_mountpoint, stop_mount, swap, swap_online, wait_unmounted};
pub use layers::Swapped;
pub use record::{Kind, Record};

use layers::Layers;
use record::Recorder;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 出错时给人和程序看的东西：一个错误码和一句话。
///
/// 错误码：`unsupported`（这个系统不支持，或者这台机器没有 FUSE）、`mount`（挂不上）、
/// `unmount`（卸不掉）、`busy`（同一个目录挂了太多次，或者写时复制的同一层已经挂着了）、`io`。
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

    /// 按插件统一格式序列化错误 JSON。
    pub fn to_json(&self) -> serde_json::Value {
        aigit_plugin_kit::Error::new(self.code, self.message.clone()).to_json()
    }
}

impl From<aigit_plugin_kit::Error> for Error {
    fn from(e: aigit_plugin_kit::Error) -> Self {
        Self::new(e.code, e.message)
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

/// 层目录 `layer` 记着的下层（挂上、换下层时记）；没挂过是 `None`。
pub fn read_lower(layer: &Path) -> Result<Option<PathBuf>> {
    layers::read_record(layer).map_err(|e| slots::io_error(layer, e))
}

/// 写时复制层 `layer`（绝对路径）挂上时的挂载点：优先用层目录里记着的（不依赖 `$TMPDIR`），
/// 没记过时回退到默认的 `$TMPDIR/aigit-readfs-<uid>/` 槽位。
pub fn cow_mountpoint(layer: &Path) -> Result<PathBuf> {
    if let Some(mp) = cow::read_mountpoint(layer)? {
        return Ok(mp);
    }
    imp::check()?;
    Ok(slots::first_mountpoint(&imp::base_dir()?, layer))
}

/// 卸掉指定挂载点上的断连残留挂载，返回是否确实卸掉了。
pub fn clean_mountpoint(mountpoint: &Path) -> Result<bool> {
    imp::check()?;
    slots::clean_stale_at(mountpoint)
}

/// 卸掉被杀掉的进程留下的挂载点（默认槽位目录和挂在指定路径上的断连残留），返回卸了哪些。
pub fn clean_stale() -> Result<Vec<PathBuf>> {
    imp::check()?;
    slots::clean_stale_all(&imp::base_dir()?)
}

/// 命令行内部用的信号原语，不作为库对外 API 承诺。
#[doc(hidden)]
pub mod signal {
    use crate::{Result, imp};

    /// 强杀信号号。
    pub const SIGKILL: i32 = imp::SIGKILL;

    /// 挡住叫停的信号（`SIGINT`、`SIGTERM`、`SIGHUP`），留给 [`wait_stop`] 收。
    pub fn block_stop() -> Result<()> {
        imp::block_stop_signals()
    }

    /// 等到收到叫停的信号，返回信号号。
    pub fn wait_stop() -> Result<i32> {
        imp::wait_stop_signal()
    }

    /// 非阻塞取走一个待处理的叫停信号。
    pub fn try_take_stop() -> Option<i32> {
        imp::try_take_stop_signal()
    }

    /// 标准输入是否是交互终端。
    pub fn stdin_is_tty() -> bool {
        imp::stdin_is_tty()
    }

    /// 配置子进程的信号屏蔽字与进程组。
    pub fn prepare_child(cmd: &mut std::process::Command, unblock_stop: bool, own_pgrp: bool) {
        imp::prepare_child(cmd, unblock_stop, own_pgrp);
    }

    /// 给子进程或子进程组转发信号。
    pub fn send(pid: u32, sig: i32, pgrp: bool) {
        imp::send_signal(pid, sig, pgrp);
    }

    /// 进程组是否仍有存活成员。
    pub fn pgrp_alive(pid: u32) -> bool {
        imp::pgrp_alive(pid)
    }

    /// 让后台守护子进程建独立会话（`setsid`）。
    pub fn prepare_detached(cmd: &mut std::process::Command) {
        imp::prepare_detached(cmd);
    }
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
    lower: Option<PathBuf>,
    recorder: Arc<Recorder>,
    session: Option<imp::Session>,
    // 放在 `session` 后面：先卸载，再放开挂载点的锁。
    slot: slots::Slot,
    // 写时复制时层目录的锁，最后放开。
    _layer_lock: Option<slots::Lock>,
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
        let layers = Layers::single(&source);
        let session = imp::mount(layers, &slot.mountpoint, recorder.clone(), None, false)?;
        Ok(Self {
            source,
            lower: None,
            recorder,
            session: Some(session),
            slot,
            _layer_lock: None,
        })
    }

    /// 写时复制：把层目录 `layer`（没有就建）叠在只读的下层 `lower` 上挂出来。
    ///
    /// 读先找层里的，再找下层；写先把文件复制到层里再写；删除在层里记白名单。下层一个字节
    /// 都不改，几个层可以共用一个下层。层目录里已记着挂载点时仍挂到那里（不受 `$TMPDIR`
    /// 变化影响），没记过时挂到默认槽位并记下；同时只能挂一次（`busy`）。
    /// 记录里的 `written` 是这次挂着时改过的；层里一共改了什么见 [`changes`]。
    pub fn cow(lower: impl AsRef<Path>, layer: impl AsRef<Path>) -> Result<Self> {
        Self::cow_inner(lower.as_ref(), layer.as_ref(), None, false)
    }

    /// 写时复制，挂到指定的空目录 `mountpoint`（没有就建）并记进层目录，不依赖 `$TMPDIR`。
    pub fn cow_at(
        lower: impl AsRef<Path>,
        layer: impl AsRef<Path>,
        mountpoint: impl AsRef<Path>,
    ) -> Result<Self> {
        Self::cow_inner(
            lower.as_ref(),
            layer.as_ref(),
            Some(mountpoint.as_ref()),
            false,
        )
    }

    /// 命令行 `cow mount` 内部用：允许经控制套接字 `{"op":"stop"}` 给自己发 `SIGTERM` 干净卸载。
    #[doc(hidden)]
    pub fn cow_daemon(
        lower: impl AsRef<Path>,
        layer: impl AsRef<Path>,
        mountpoint: Option<&Path>,
    ) -> Result<Self> {
        Self::cow_inner(lower.as_ref(), layer.as_ref(), mountpoint, true)
    }

    fn cow_inner(
        lower: &Path,
        layer: &Path,
        explicit_mp: Option<&Path>,
        allow_stop: bool,
    ) -> Result<Self> {
        imp::check()?;
        let (lower, layer, lock) = cow::claim(lower, layer)?;
        let recorded = match explicit_mp {
            Some(mp) => Some(mp.to_path_buf()),
            None => cow::read_mountpoint(&layer)?,
        };
        let (slot, dir_lock) = match recorded {
            Some(mp) => slots::claim_explicit(&mp, &lower, &layer, cow::PATIENCE)?,
            None => {
                let base = imp::base_dir()?;
                if base.starts_with(&lower) {
                    return Err(Error::new(
                        "mount",
                        format!("挂载点所在的目录 {} 在下层里面", base.display()),
                    ));
                }
                slots::clean_stale(&base)?;
                (slots::claim_within(&base, &layer, cow::PATIENCE)?, None)
            }
        };
        let layers = Layers::cow(&lower, &layer).map_err(|e| slots::io_error(&layer, e))?;
        let recorder = Arc::new(Recorder::default());
        let control = cow::pick_control_path(&layer)?;
        let session = imp::mount(
            layers,
            &slot.mountpoint,
            recorder.clone(),
            Some(&control),
            allow_stop,
        )?;
        drop(dir_lock);
        cow::write_mountpoint(&layer, &slot.mountpoint)?;
        cow::write_control(&layer, &control)?;
        Ok(Self {
            source: layer,
            lower: Some(lower),
            recorder,
            session: Some(session),
            slot,
            _layer_lock: Some(lock),
        })
    }

    /// 写时复制时的下层（绝对路径）；照穿时是 `None`。
    pub fn lower(&self) -> Option<&Path> {
        self.lower.as_deref()
    }

    /// 写时复制时的层目录（绝对路径）；照穿时是 `None`。
    pub fn layer(&self) -> Option<&Path> {
        self.lower.as_ref().map(|_| self.source.as_path())
    }

    /// 原目录（绝对路径）；写时复制时是层目录。
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// 挂载点：在这里面读写就是在原目录里读写。
    pub fn mountpoint(&self) -> &Path {
        &self.slot.mountpoint
    }

    /// 原目录（写时复制时是下层）里的一个路径在挂载点里的样子；不在里面时是 `None`。
    pub fn translate(&self, path: &Path) -> Option<PathBuf> {
        let rel = match &self.lower {
            Some(lower) => path.strip_prefix(lower).ok()?,
            None => path.strip_prefix(&self.source).ok()?,
        };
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
            Some(session) => {
                if self.lower.is_some() {
                    cow::remove_control(&self.source);
                }
                session.unmount(&self.slot.mountpoint)
            }
            None => Ok(false),
        }
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        let _ = self.unmount_inner();
    }
}
