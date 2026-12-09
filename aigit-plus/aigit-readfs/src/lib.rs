//! aigit-readfs：透明的读文件记录层。
//!
//! 把一个目录原样挂到一个临时挂载点，读写都照穿到原目录，只记下经过挂载点碰过哪些文件
//! （见 [`Record`]）。它是 aigit-test 运行时读集的来源，也是写时复制工作目录的底层
//! （见 `docs/plus/readfs.md`、`docs/plus/cow/`）。
//!
//! 只有 Linux（FUSE）能用。系统相关的代码都在 `linux/` 里；别的系统编译得过，
//! 用的时候明确报 `unsupported`（不静默）。

#[allow(dead_code)]
pub(crate) mod compat;
#[doc(hidden)]
pub mod config;
mod cow;
#[doc(hidden)]
pub mod identity;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod layers;
mod linefile;
pub mod lower;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod nodes;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod record;
mod slots;
#[doc(hidden)]
pub mod testhook;
#[allow(dead_code)]
pub(crate) mod timeouts;
mod whiteouts;

#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod imp;
#[cfg(not(target_os = "linux"))]
#[path = "unsupported.rs"]
mod imp;

pub use cow::{Changes, changes, read_mountpoint, stop_mount, swap, swap_online, wait_unmounted};
#[doc(hidden)]
pub use cow::{
    StopError, StopOutcome, is_layer_locked, is_mounted_path, stop_mount_with,
    swap_online_with_rebase,
};
pub use layers::Swapped;
pub use record::{Kind, Record};

use layers::Layers;
use record::Recorder;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 出错时给人和程序看的东西：沿用 `aigit_plugin_kit::Error`（错误码与一句话）。
///
/// 常见错误码：`unsupported`、`mount`、`busy`、`unmount`、`conflict`、`unmounted`、`io`。
pub use aigit_plugin_kit::{Error, Result, err};

/// 是不是“挂不上”或“正忙”：退出码 125。
pub fn is_mount_failure(err: &Error) -> bool {
    matches!(err.code, "unsupported" | "mount" | "busy")
}

/// 这台机器能不能挂：不能时说明为什么。不真的挂。
pub fn check() -> Result<()> {
    imp::check()
}

/// 路径的原始字节（供命令行内部给 git `--stdin -z` 传非 UTF-8 路径用）。
#[doc(hidden)]
pub fn path_bytes(path: &Path) -> Vec<u8> {
    imp::path_bytes(path)
}

/// 清理单个层目录残留的 `control`、`pid` 与断连控制套接字（供 `cow unmount` 清理死挂载用）。
#[doc(hidden)]
pub fn clear_layer_session(layer: &Path) {
    cow::clear_session_records(layer);
}

/// 读当前挂载点在 `/proc/self/mountinfo` 里的 `fuse.aigit-readfs` 源名（用于身份核对）。
#[doc(hidden)]
pub fn mount_layer_id_at(mountpoint: &Path) -> Result<Option<String>> {
    imp::check_platform()?;
    let mp = aigit_plugin_kit::fsutil::normalize_path(mountpoint);
    Ok(imp::find_readfs_mount(&mp)?
        .and_then(|m| identity::parse_cow_fsname(&m.fsname).map(|(id, _)| id.to_string())))
}

/// 挂载点是不是已断连的 `fuse.aigit-readfs` 残留挂载。
#[doc(hidden)]
pub fn is_dead_readfs_mount(mountpoint: &Path) -> Result<bool> {
    imp::check_platform()?;
    let mp = aigit_plugin_kit::fsutil::normalize_path(mountpoint);
    imp::is_dead_readfs_mount(&mp)
}

/// 命令的退出码，和被哪个信号杀掉（这个系统有信号时）。被信号杀掉时退出码是 128 加信号号。
pub fn exit_code(status: &std::process::ExitStatus) -> (i32, Option<i32>) {
    imp::exit_code(status)
}

/// 层目录 `layer` 记着的下层（挂上、换下层时记）；没挂过是 `None`。
pub fn read_lower(layer: &Path) -> Result<Option<PathBuf>> {
    imp::check_platform()?;
    layers::read_record(layer).map_err(|e| slots::io_error(layer, e))
}

/// 写时复制层 `layer` 挂上时的挂载点：优先用层目录里记着的（不依赖 `$TMPDIR`），
/// 没记过时先规范化层路径（L4），再回退到默认的 `$TMPDIR/aigit-readfs-<uid>/` 槽位。
pub fn cow_mountpoint(layer: &Path) -> Result<PathBuf> {
    imp::check_platform()?;
    if let Some(mp) = cow::read_mountpoint(layer)? {
        return Ok(mp);
    }
    imp::check()?;
    let normalized = aigit_plugin_kit::fsutil::normalize_path(layer);
    Ok(slots::first_mountpoint(&imp::base_dir()?, &normalized))
}

/// 卸掉指定挂载点上的断连残留挂载，返回是否确实卸掉了。
pub fn clean_mountpoint(mountpoint: &Path) -> Result<bool> {
    imp::check()?;
    slots::clean_stale_at(mountpoint)
}

/// 卸掉当前用户全部被杀掉的进程留下的挂载点（跨 `$TMPDIR` 与指定路径统一清理，M1），返回卸了哪些。
pub fn clean_stale() -> Result<Vec<PathBuf>> {
    imp::check()?;
    slots::clean_stale_all()
}

/// 命令行内部用的信号原语，不作为库对外 API 承诺。
#[doc(hidden)]
pub mod signal {
    use crate::{Result, imp};

    pub const SIGKILL: i32 = imp::SIGKILL;

    pub fn block_stop() -> Result<()> {
        imp::block_stop_signals()
    }

    pub fn wait_stop() -> Result<i32> {
        imp::wait_stop_signal()
    }

    pub fn try_take_stop() -> Option<i32> {
        imp::try_take_stop_signal()
    }

    pub fn stdin_is_tty() -> bool {
        imp::stdin_is_tty()
    }

    pub fn prepare_child(cmd: &mut std::process::Command, unblock_stop: bool, own_pgrp: bool) {
        imp::prepare_child(cmd, unblock_stop, own_pgrp);
    }

    pub fn send(pid: u32, sig: i32, pgrp: bool) {
        imp::send_signal(pid, sig, pgrp);
    }

    pub fn pgrp_alive(pid: u32) -> bool {
        imp::pgrp_alive(pid)
    }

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
    /// 照穿时是原目录，写时复制时是层目录。
    origin: PathBuf,
    layers: Arc<Layers>,
    layer_id: Option<String>,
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
        let layers = Arc::new(Layers::single(&source));
        let session = imp::mount(layers.clone(), &slot.mountpoint, recorder.clone(), None)?;
        Ok(Self {
            origin: source,
            layers,
            layer_id: None,
            recorder,
            session: Some(session),
            slot,
            _layer_lock: None,
        })
    }

    /// 写时复制：把层目录 `layer`（没有就建）叠在只读的下层 `lower` 上挂出来。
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

    /// 命令行 `cow mount` 内部用：允许经控制套接字 `{"op":"stop"}` 卸载并写下 `<layer>/pid`。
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
        let (lower, layer, lock, layer_id) = cow::claim(lower, layer)?;
        // M17：持层锁后立刻清掉上次强杀可能残留的旧 control/pid，消除挂载启动瞬间的竞态窗。
        cow::clear_session_records(&layer);
        let recorded = match explicit_mp {
            Some(mp) => Some(mp.to_path_buf()),
            None => cow::read_mountpoint(&layer)?,
        };
        let (slot, explicit_guard) = match recorded {
            Some(mp) => slots::claim_explicit(&mp, &lower, &layer, &layer_id, cow::PATIENCE)?,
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
        let layers = Arc::new(Layers::cow(&lower, &layer)?);
        let recorder = Arc::new(Recorder::default());
        let candidates = cow::control_candidates(&layer, &layer_id)?;
        let mount_id = identity::new_mount_identity(&layer, lock.file(), &layer_id)?;
        let session = imp::mount(
            layers.clone(),
            &slot.mountpoint,
            recorder.clone(),
            Some(imp::ControlConfig {
                candidates: &candidates,
                layer_path: &layer,
                identity: mount_id.clone(),
                allow_stop,
            }),
        )?;
        // 挂载成功后才放开显式挂载点的清理锁与目录锁（S15）。
        drop(explicit_guard);
        let actual_control = session
            .control_path()
            .expect("cow mount binds control socket")
            .to_path_buf();
        // M21：等 `imp::mount` 成功后再写 `<layer>/lower`、挂载点、控制记录与 PID。
        cow::write_lower(&layer, &lower)?;
        cow::write_mountpoint(&layer, &slot.mountpoint)?;
        cow::write_session_records(&layer, &actual_control, &mount_id)?;
        Ok(Self {
            origin: layer,
            layers,
            layer_id: Some(layer_id),
            recorder,
            session: Some(session),
            slot,
            _layer_lock: Some(lock),
        })
    }

    /// 写时复制时的当前下层（实时读取 `Cow.lower`，换下层后立即反映新值，C1）；照穿时是 `None`。
    pub fn lower(&self) -> Option<PathBuf> {
        self.layers.current_lower()
    }

    /// 写时复制时的层目录（绝对路径）；照穿时是 `None`。
    pub fn layer(&self) -> Option<&Path> {
        self.layers.is_cow().then_some(self.origin.as_path())
    }

    /// 写时复制层的持久随机身份号；照穿时是 `None`。
    #[doc(hidden)]
    pub fn layer_id(&self) -> Option<&str> {
        self.layer_id.as_deref()
    }

    /// 原目录（照穿时是原目录；写时复制时是实时下层目录，使 `m.translate(&m.source())` 恒指向挂载点，C1/C13）。
    pub fn source(&self) -> PathBuf {
        self.lower().unwrap_or_else(|| self.origin.clone())
    }

    /// 挂载点：在这里面读写就是在原目录里读写。
    pub fn mountpoint(&self) -> &Path {
        &self.slot.mountpoint
    }

    /// 原目录（写时复制时是当前实时下层）里的一个路径在挂载点里的样子；不在里面时是 `None`。
    pub fn translate(&self, path: &Path) -> Option<PathBuf> {
        let base = self.source();
        let rel = path.strip_prefix(&base).ok()?;
        Some(self.mountpoint().join(rel))
    }

    /// 到现在为止的记录，不卸载。
    pub fn record(&self) -> Record {
        self.recorder.snapshot()
    }

    /// 卸载，交出记录。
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
                if self.layers.is_cow() {
                    identity::remove_control_record(&self.origin);
                    identity::remove_pid(&self.origin);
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

/// 在 Linux 上同步编译并验证 `unsupported.rs`（M22），防止非 Linux 分支契约退化或编不过。
#[cfg(all(test, target_os = "linux"))]
#[path = "unsupported.rs"]
#[allow(dead_code)]
mod unsupported_check;

#[cfg(all(test, target_os = "linux"))]
mod unsupported_contract_tests {
    use super::unsupported_check;
    use std::path::Path;

    #[test]
    fn non_linux_stub_always_returns_unsupported_never_silent_none() {
        assert_eq!(unsupported_check::check().unwrap_err().code, "unsupported");
        assert_eq!(
            unsupported_check::check_platform().unwrap_err().code,
            "unsupported"
        );
        assert_eq!(
            unsupported_check::control_request(Path::new("/tmp/x.ctl"), &serde_json::json!({}))
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert_eq!(
            unsupported_check::is_mounted(Path::new("/tmp/m"))
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert_eq!(
            unsupported_check::force_unmount(Path::new("/tmp/m"))
                .unwrap_err()
                .code,
            "unsupported"
        );
    }
}
