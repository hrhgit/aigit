//! aigit-readfs：透明的读文件记录层。
//!
//! 把一个目录原样挂到一个临时挂载点，读写都照穿到原目录，只记下经过挂载点碰过哪些文件
//! （见 [`Record`]）。它是 aigit-test 运行时读集的来源，也是写时复制工作目录的底层
//! （见 `docs/plus/readfs.md`、`docs/plus/cow/`）。
//!
//! 只有 Linux（FUSE）能用。系统相关的代码都在 `linux/` 里；别的系统编译得过，
//! 用的时候明确报 `unsupported`（不静默）。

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
#[doc(hidden)]
pub mod slots;
#[doc(hidden)]
pub mod teardown;
#[doc(hidden)]
pub mod testhook;
#[doc(hidden)]
pub mod timeouts;
mod whiteouts;

#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod imp;
#[cfg(not(target_os = "linux"))]
#[path = "unsupported.rs"]
mod imp;

pub use cow::{Changes, changes, read_mountpoint, stop_mount, swap, swap_online};
#[doc(hidden)]
pub use cow::{is_layer_locked, is_mounted_path, swap_online_with_rebase, swap_with_rebase};
pub use layers::Swapped;
pub use record::{Kind, Record};
pub use teardown::wait_unmounted;
#[doc(hidden)]
pub use teardown::{How, StopError, Target, TeardownOutcome, clean_layer, known_error_code};

use aigit_plugin_kit::fsutil::{FileLock, normalize_path};
use identity::{LiveRecord, verify_mount_identity};
use layers::Layers;
use record::Recorder;
use slots::DeadMountPolicy;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 出错时给人和程序看的东西：沿用 `aigit_plugin_kit::Error`（错误码与一句话）。
///
/// 常见错误码：`unsupported`、`mount`、`busy`、`unmount`、`conflict`、`unmounted`、`io`。
pub use aigit_plugin_kit::{Error, Result, err};

/// `cow mount` 守护退出的原因：区分控制端 `cow unmount` 与外部信号（C2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// 经控制套接字收到 `{"op":"stop"}`。
    Unmount,
    /// 收到外部终止信号（`SIGINT`/`SIGTERM`/`SIGHUP`）。
    Signal(i32),
}

/// 是不是“挂不上”或“正忙”：退出码 125。
pub fn is_mount_failure(err: &Error) -> bool {
    matches!(err.code.as_ref(), "unsupported" | "mount" | "busy")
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

/// 命令的退出码，和被哪个信号杀掉（这个系统有信号时）。被信号杀掉时退出码是 128 加信号号。
pub fn exit_code(status: &std::process::ExitStatus) -> (i32, Option<i32>) {
    imp::exit_code(status)
}

/// 层目录 `layer` 记着的下层（挂上、换下层时记）；没挂过是 `None`。
pub fn read_lower(layer: &Path) -> Result<Option<PathBuf>> {
    imp::check_platform()?;
    layers::read_record(layer).map_err(|e| slots::io_error(layer, e))
}

/// 写时复制层 `layer` 的挂载点：若正在挂着则取活挂载点，否则取登记它的工作树路径，
/// 独立层未挂着时回退到 `$TMPDIR/aigit-readfs-<uid>/` 的默认槽位（C1）。
pub fn cow_mountpoint(layer: &Path) -> Result<PathBuf> {
    imp::check_platform()?;
    if let Some(mp) = cow::read_mountpoint(layer)? {
        return Ok(mp);
    }
    imp::check()?;
    let normalized = normalize_path(layer);
    Ok(slots::first_mountpoint(&imp::base_dir()?, &normalized))
}

/// 卸掉指定挂载点上的断连残留挂载，返回是否确实卸掉了。
pub fn clean_mountpoint(mountpoint: &Path) -> Result<bool> {
    teardown::clean_mountpoint(mountpoint)
}

/// 卸掉当前用户全部被杀掉的进程留下的挂载点（跨 `$TMPDIR` 与指定路径统一清理，M1），返回卸了哪些。
pub fn clean_stale() -> Result<Vec<PathBuf>> {
    teardown::clean_all()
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
    mountpoint: PathBuf,
    layers: Arc<Layers>,
    layer_id: Option<String>,
    recorder: Arc<Recorder>,
    session: Option<imp::Session>,
    // 写时复制时层目录的锁，最后放开（先卸载并删活记录，再放层锁）。
    _layer_lock: Option<FileLock>,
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
        teardown::clean_under_base(&base)?;
        let claimed =
            slots::claim_default_slot(&base, &source, &[&source], DeadMountPolicy::RunSlot)?;
        let recorder = Arc::new(Recorder::default());
        let layers = Arc::new(Layers::single(&source));
        let session = imp::mount(layers.clone(), &claimed.mountpoint, recorder.clone(), None)?;
        drop(claimed.guard);
        Ok(Self {
            origin: source,
            mountpoint: claimed.mountpoint,
            layers,
            layer_id: None,
            recorder,
            session: Some(session),
            _layer_lock: None,
        })
    }

    /// 写时复制：把层目录 `layer`（没有就建）叠在只读的下层 `lower` 上挂出来。
    pub fn cow(lower: impl AsRef<Path>, layer: impl AsRef<Path>) -> Result<Self> {
        Self::cow_inner(lower.as_ref(), layer.as_ref(), None, None, false)
    }

    /// 写时复制，挂到指定的空目录 `mountpoint`（没有就建），不覆写持久挂载点配置（C1）。
    pub fn cow_at(
        lower: impl AsRef<Path>,
        layer: impl AsRef<Path>,
        mountpoint: impl AsRef<Path>,
    ) -> Result<Self> {
        Self::cow_inner(
            lower.as_ref(),
            layer.as_ref(),
            Some(mountpoint.as_ref()),
            None,
            false,
        )
    }

    /// 命令行 `cow mount` 内部用：允许经控制套接字 `{"op":"stop"}` 卸载。
    #[doc(hidden)]
    pub fn cow_daemon(
        lower: impl AsRef<Path>,
        layer: impl AsRef<Path>,
        mountpoint: Option<&Path>,
        repo: Option<&Path>,
    ) -> Result<Self> {
        Self::cow_inner(lower.as_ref(), layer.as_ref(), mountpoint, repo, true)
    }

    fn cow_inner(
        lower: &Path,
        layer: &Path,
        explicit_mp: Option<&Path>,
        repo: Option<&Path>,
        allow_stop: bool,
    ) -> Result<Self> {
        imp::check()?;
        let target_mp = match explicit_mp {
            Some(mp) => Some(mp.to_path_buf()),
            None => identity::home_mountpoint(layer),
        };
        // 所有挂载入口统一核对身份（`cow mount`、`cow run --mountpoint`、`Mount::cow_at` 等，C11）。
        let cwd = std::env::current_dir().ok();
        verify_mount_identity(
            repo,
            cwd.as_deref(),
            Some(lower),
            layer,
            target_mp.as_deref(),
        )?;

        let (lower, layer, lock, layer_id) = cow::claim(lower, layer)?;
        // 持层锁后清掉上次强杀遗留的旧 `<layer>/control` 和死套接字，消除启动竞态窗（M17）。
        teardown::clean_layer_session_files(&layer);

        let claimed = match target_mp {
            Some(mp) => slots::claim_mountpoint(
                &mp,
                &[&lower, &layer],
                DeadMountPolicy::OwnLayer(&layer_id),
            )?,
            None => {
                let base = imp::base_dir()?;
                teardown::clean_under_base(&base)?;
                slots::claim_default_slot(
                    &base,
                    &layer,
                    &[&lower, &layer],
                    DeadMountPolicy::OwnLayer(&layer_id),
                )?
            }
        };

        let layers = Arc::new(Layers::cow(&lower, &layer)?);
        let recorder = Arc::new(Recorder::default());
        let candidates = cow::control_candidates(&layer, &layer_id)?;
        let mount_identity = identity::new_mount_identity(&layer, lock.file(), &layer_id)?;
        let session = imp::mount(
            layers.clone(),
            &claimed.mountpoint,
            recorder.clone(),
            Some(imp::ControlConfig {
                candidates: &candidates,
                layer_path: &layer,
                identity: mount_identity.clone(),
                allow_stop,
            }),
        )?;
        // 挂载成功后释放统一清理锁与目录锁（S15）。
        drop(claimed.guard);
        let actual_control = session
            .control_path()
            .expect("cow mount binds control socket")
            .to_path_buf();
        // M21 / C1：挂上成功后再写持久 `<layer>/lower`（若变）与唯一活记录 `<layer>/control` JSON。
        cow::write_lower(&layer, &lower)?;
        let live = LiveRecord::new(
            std::process::id(),
            claimed.mountpoint.clone(),
            actual_control,
            lower,
            &mount_identity,
        );
        identity::write_live_record(&layer, &live)?;
        Ok(Self {
            origin: layer,
            mountpoint: claimed.mountpoint,
            layers,
            layer_id: Some(layer_id),
            recorder,
            session: Some(session),
            _layer_lock: Some(lock),
        })
    }

    /// 等控制端 `stop`（eventfd）或外部停止信号（signalfd），区分退出原因（C2）。
    #[doc(hidden)]
    pub fn wait_stop(&self) -> Result<StopReason> {
        let Some(session) = &self.session else {
            return Ok(StopReason::Unmount);
        };
        session.wait_stop()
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
        &self.mountpoint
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
                // C1：先卸载成功，再删活记录 `<layer>/control`，不再提前删。
                let lazy = session.unmount(&self.mountpoint)?;
                if self.layers.is_cow() {
                    identity::remove_live_record(&self.origin);
                }
                Ok(lazy)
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

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// 单元测试共用临时目录：带单调序号、自动清理 `Drop`，消除各单测内联目录清理差异（C14）。
    pub(crate) struct TempDir(pub(crate) PathBuf);

    impl TempDir {
        pub(crate) fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "aigit-readfs-ut-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }

        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        pub(crate) fn write(&self, rel: &str, body: &str) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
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
