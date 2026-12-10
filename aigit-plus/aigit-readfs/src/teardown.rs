//! 统一收场与控制端调用模块（C2 / C5 / C10）。
//!
//! 规则：
//! - 遇忙只有一套规则：[`imp::strict_unmount`] 在收尾时间（`RELEASE_SETTLE`）内给异步释放留出重试窗口，
//!   到时仍忙才判 `Busy`；[`How::Polite`] 报 `busy` 并列出占用者（不偷偷降级懒卸载），
//!   [`How::Lazy`] 才回退懒卸载并如实回传 `lazy = true`；
//! - 6 条收场路径（控制端 `stop`、`Session::unmount`、`cow unmount`、`Rollback`、
//!   `terminate_failed_daemon`、`clean`）全部走这里；
//! - 连控制端只有一个函数 [`control_call`]，`swap` 与 `stop` 共享同一套启动交接重试逻辑；
//! - 读 `/proc/self/mountinfo` 出错一律向上报错，不静默猜成已挂或未挂；
//! - `clean` 清残留不看卸没卸成：层不活就清 `<layer>/control`、套接字与 `<layer>/run/ctl`，并回收锁文件。

use crate::compat;
use crate::identity::{
    ControlEntry, MountIdentity, active_live_record, current_or_home_mountpoint, identity_matches,
    inspect_layer_identity, parse_cow_fsname, read_control_entry, read_layer_id,
    remove_live_record, verified_live_pid, verify_expected_layer_id,
};
use crate::slots::{
    self, DeadMountPolicy, clean_dead_mount_at, clean_dead_mount_locked, io_error,
    sweep_stale_locks,
};
use crate::{Error, Result, imp, timeouts};
use aigit_plugin_kit::fsutil::{self, normalize_path};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 遇忙卸载策略：全仓唯一一套规则（C2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// 严格卸载：收尾等待后仍遇 `EBUSY` 报 `busy` 并列出占用者，不降级懒卸载。
    Polite,
    /// 遇 `EBUSY` 回退懒卸载（`fusermount3 -u -z`），如实回报 `lazy = true`。
    Lazy,
}

/// 跨进程收场的结果。
#[derive(Debug, Clone, Default)]
pub struct TeardownOutcome {
    /// 是否执行并完成了卸载（`false` 表示原本就没挂着，仅清理了陈旧残留或无事可做）。
    pub unmounted: bool,
    /// 卸载时是否回退到了懒卸载。
    pub lazy: bool,
    /// 若经控制端停下了守护进程，返回其 PID。
    pub pid: Option<u32>,
    /// 是否顺手清理了断连死挂载（`cow unmount <死挂载>` 返回 `cleaned: true`）。
    pub cleaned_dead: bool,
}

/// 收场失败时的结构化错误（遇 `busy` 时携带 `holders`）。
#[derive(Debug, Clone)]
pub struct StopError {
    pub error: Error,
    pub holders: Option<Value>,
}

impl From<Error> for StopError {
    fn from(error: Error) -> Self {
        Self {
            error,
            holders: None,
        }
    }
}

/// 跨进程收场的目标。
pub enum Target<'a> {
    /// 进程内卸载一个本地 FUSE 挂载点（供 `handle_stop` 与 `Session::unmount` 共用）。
    Mountpoint(&'a Path),
    /// 跨进程收场一个写时复制层（供 `cow unmount`、`Rollback` 等共用）。
    Layer {
        layer: &'a Path,
        mountpoint: Option<&'a Path>,
        expected_layer_id: Option<&'a str>,
        wait_timeout: Duration,
    },
    /// 跨进程收场一个未在仓库登记的挂载点（`cow unmount <路径>`、`terminate_failed_daemon`）。
    UnregisteredMount { mountpoint: &'a Path },
}

/// 把跨 IPC / 子进程传上来的 JSON 错误码原样还原为已知 `&'static str`，避免各处白名单改写退出码（C10）。
pub fn known_error_code(code: Option<&str>, fallback: &'static str) -> &'static str {
    match code {
        Some("busy") => "busy",
        Some("conflict") => "conflict",
        Some("unsupported") => "unsupported",
        Some("usage") => "usage",
        Some("unmount") => "unmount",
        Some("unmounted") => "unmounted",
        Some("mount") => "mount",
        Some("io") => "io",
        Some("git") => "git",
        Some("aigit") => "aigit",
        Some("config") => "config",
        Some("name") => "name",
        Some("not_a_repo") => "not_a_repo",
        Some("not_initialized") => "not_initialized",
        Some("no_main") => "no_main",
        Some("center") => "center",
        _ => fallback,
    }
}

/// 统一卸载 FUSE 挂载点（进程内原语，由 `handle_stop` 与 `Session::unmount` 直接调用，C2）。
#[cfg(target_os = "linux")]
pub(crate) fn unmount_fuse(mountpoint: &Path, how: How) -> std::result::Result<bool, StopError> {
    match imp::strict_unmount(mountpoint)? {
        imp::StrictUnmount::Clean => Ok(false),
        imp::StrictUnmount::Busy(why) => match how {
            How::Polite => {
                let scan = imp::holders::scan_mount_holders(mountpoint);
                let msg = imp::holders::format_busy_message(mountpoint, &scan, &why);
                Err(StopError {
                    error: Error::new("busy", msg),
                    holders: Some(json!(scan.holders)),
                })
            }
            How::Lazy => {
                imp::force_unmount(mountpoint)?;
                Ok(true)
            }
        },
    }
}

/// 统一收场入口（C2）：按 `Target` 与 `How` 卸载 FUSE、停守护、删活记录和套接字。
pub fn teardown(target: Target<'_>, how: How) -> std::result::Result<TeardownOutcome, StopError> {
    imp::check_platform()?;
    match target {
        Target::Mountpoint(mp) => {
            #[cfg(target_os = "linux")]
            {
                let lazy = unmount_fuse(mp, how)?;
                Ok(TeardownOutcome {
                    unmounted: true,
                    lazy,
                    pid: None,
                    cleaned_dead: false,
                })
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (mp, how);
                unreachable!("check_platform returns Err on non-Linux")
            }
        }
        Target::Layer {
            layer,
            mountpoint,
            expected_layer_id,
            wait_timeout,
        } => teardown_layer(layer, mountpoint, expected_layer_id, wait_timeout, how),
        Target::UnregisteredMount { mountpoint } => teardown_unregistered_mount(mountpoint),
    }
}

/// 唯一的客户端→控制端调用（`swap` 与 `stop` 共用，交接期重试口径完全一致，C2 / C5）。
pub(crate) fn control_call(
    layer: &Path,
    build_req: impl Fn(&MountIdentity) -> Value,
) -> Result<Option<Value>> {
    imp::check_platform()?;
    let layer = std::fs::canonicalize(layer).map_err(|e| io_error(layer, e))?;
    if let Some(reply) = try_control_once(&layer, &build_req)? {
        return Ok(Some(reply));
    }
    let lock_path = layer.join("lock");
    if !fsutil::probe_lock_busy(&lock_path).map_err(|e| io_error(&lock_path, e))? {
        return Ok(None);
    }
    // 守护已持层锁但正处于绑定套接字与写 `<layer>/control` 交接窗：统一按退避短等 `CONTROL_HANDOFF`。
    let mut lock_released = false;
    let res = fsutil::wait_backoff(
        timeouts::CONTROL_HANDOFF,
        timeouts::BACKOFF_INITIAL,
        timeouts::BACKOFF_MAX,
        || -> Result<Option<Value>> {
            if let Some(reply) = try_control_once(&layer, &build_req)? {
                return Ok(Some(reply));
            }
            if !fsutil::probe_lock_busy(&lock_path).map_err(|e| io_error(&lock_path, e))? {
                lock_released = true;
                return Ok(Some(Value::Null));
            }
            Ok(None)
        },
    )?;
    if lock_released {
        return Ok(None);
    }
    Ok(res)
}

fn try_control_once(
    layer: &Path,
    build_req: &impl Fn(&MountIdentity) -> Value,
) -> Result<Option<Value>> {
    let Some((paths, identity)) = prepare_control_target(layer)? else {
        return Ok(None);
    };
    let req = build_req(&identity);
    for path in &paths {
        if let Some(reply) = imp::control_request(path, &req)? {
            return Ok(Some(reply));
        }
    }
    Ok(None)
}

fn prepare_control_target(layer: &Path) -> Result<Option<(Vec<PathBuf>, MountIdentity)>> {
    let entry = read_control_entry(layer)?;
    let expected_mount_id = match &entry {
        Some(ControlEntry::Live(rec)) => Some(rec.mount_id.as_str()),
        _ => None,
    };
    let actual = inspect_layer_identity(layer, expected_mount_id)?;

    match entry {
        Some(ControlEntry::Live(rec)) => {
            if !identity_matches(&rec.identity(), &actual) {
                return Err(Error::new(
                    "conflict",
                    format!(
                        "层目录 {} 与记录的活挂载身份不符（可能是复制出来的层副本），拒绝操作原挂载",
                        layer.display()
                    ),
                ));
            }
            let mut paths = vec![rec.socket];
            // 层目录活挂期间被 mv 走时，当前层内 `run/ctl` 仍对应同一套监听套接字，供 `stop` 触达。
            let local = layer.join("run").join("ctl");
            if !paths.contains(&local) && local.exists() {
                paths.push(local);
            }
            Ok(Some((paths, actual)))
        }
        Some(ControlEntry::LegacySocket(sock)) => Ok(Some((vec![sock], actual))),
        None => {
            // 过渡兼容（compat.rs）：`<layer>/control` 缺失时探测旧版 `$TMPDIR` 套接字路径。
            let mut fallback = Vec::new();
            if let Ok(base) = imp::base_dir() {
                if let Ok(Some(id)) = read_layer_id(layer) {
                    fallback.push(slots::control_path_for_id(&base, &id));
                }
                fallback.push(compat::legacy_control_socket(&base, layer));
            }
            Ok((!fallback.is_empty()).then_some((fallback, actual)))
        }
    }
}

fn teardown_layer(
    layer: &Path,
    explicit_mp: Option<&Path>,
    expected_layer_id: Option<&str>,
    wait_timeout: Duration,
    how: How,
) -> std::result::Result<TeardownOutcome, StopError> {
    verify_expected_layer_id(layer, expected_layer_id)?;
    let layer_canon = std::fs::canonicalize(layer).map_err(|e| io_error(layer, e))?;
    let table = imp::MountTable::read()?;
    let mp = match explicit_mp {
        Some(p) => Some(normalize_path(p)),
        None => current_or_home_mountpoint(&layer_canon, &table)?,
    };
    let lazy_req = matches!(how, How::Lazy);

    if let Some(reply) = control_call(
        &layer_canon,
        |id| json!({ "op": "stop", "lazy": lazy_req, "identity": id }),
    )? {
        if reply["ok"] == true {
            let pid = reply["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
            let lazy = reply["lazy_unmount"].as_bool().unwrap_or(false);
            if !wait_timeout.is_zero()
                && !wait_unmounted(&layer_canon, mp.as_deref(), wait_timeout)?
            {
                return Err(Error::new(
                    "unmount",
                    format!(
                        "发了停止命令（PID {}），但 {} 超时还没卸完",
                        pid.map_or_else(|| "?".into(), |p| p.to_string()),
                        mp.as_deref().unwrap_or(&layer_canon).display()
                    ),
                )
                .into());
            }
            return Ok(TeardownOutcome {
                unmounted: true,
                lazy,
                pid,
                cleaned_dead: false,
            });
        }
        let code = known_error_code(reply["error"].as_str(), "io");
        let msg = reply["message"].as_str().unwrap_or("没能停下挂载进程");
        let holders = reply.get("holders").cloned().filter(|v| !v.is_null());
        return Err(StopError {
            error: Error::new(code, msg),
            holders,
        });
    }

    teardown_unreachable_layer(&layer_canon, mp.as_deref())
}

fn teardown_unreachable_layer(
    layer: &Path,
    mp: Option<&Path>,
) -> std::result::Result<TeardownOutcome, StopError> {
    let table = imp::MountTable::read()?;
    let own_id = read_layer_id(layer)?;

    if let Some(mp) = mp {
        if let Some(mounted) = table.find_readfs(mp) {
            if let (Some(own), Some((mounted_id, _))) =
                (own_id.as_deref(), parse_cow_fsname(&mounted.fsname))
                && mounted_id != own
            {
                return Err(Error::new(
                    "conflict",
                    format!(
                        "挂载点 {} 当前挂着另一个层（id={}），不是目标层 {}，拒绝卸载",
                        mp.display(),
                        &mounted_id[..8.min(mounted_id.len())],
                        layer.display()
                    ),
                )
                .into());
            }
            let policy = match own_id.as_deref() {
                Some(id) => DeadMountPolicy::OwnLayer(id),
                None => DeadMountPolicy::OwnLayer(""),
            };
            match clean_dead_mount_at(mp, &table, policy) {
                Ok(true) => {
                    clean_layer_session_files(layer);
                    return Ok(TeardownOutcome {
                        unmounted: true,
                        lazy: true,
                        pid: None,
                        cleaned_dead: true,
                    });
                }
                Ok(false) => {}
                Err(e) if e.code == "busy" => {
                    // 挂载点仍是活挂载但控制套接字连不上（如 S16 控制文件被删）：严禁谎称已卸载！
                    return Err(live_unreachable_error(layer, Some(mp), &table).into());
                }
                Err(e) => return Err(e.into()),
            }
        } else if table.is_mounted(mp) {
            return Err(Error::new(
                "unmount",
                format!("挂载点 {} 上挂着其他文件系统，拒绝卸载", mp.display()),
            )
            .into());
        }
    }

    let lock_path = layer.join("lock");
    if fsutil::probe_lock_busy(&lock_path).map_err(|e| io_error(&lock_path, e))? {
        return Err(live_unreachable_error(layer, mp, &table).into());
    }

    // 层确实不活：清理可能遗留的活记录、套接字与 `run/ctl`（C2）。
    clean_layer_session_files(layer);
    Ok(TeardownOutcome {
        unmounted: false,
        lazy: false,
        pid: None,
        cleaned_dead: false,
    })
}

fn live_unreachable_error(layer: &Path, mp: Option<&Path>, table: &imp::MountTable) -> Error {
    let pid_hint = verified_live_pid(layer, table)
        .map(|p| format!("（守护进程 PID {p}）"))
        .unwrap_or_default();
    let target = mp.unwrap_or(layer);
    Error::new(
        "unmount",
        format!(
            "{} 仍在挂载中{pid_hint}，但连不上控制套接字（可能控制文件被删或不是由 cow mount 守护）；请给守护进程发 SIGTERM 或用 fusermount3 -u 卸载",
            target.display()
        ),
    )
}

fn teardown_unregistered_mount(
    mountpoint: &Path,
) -> std::result::Result<TeardownOutcome, StopError> {
    let mp = normalize_path(mountpoint);
    let table = imp::MountTable::read()?;
    if let Some(m) = table.find_readfs(&mp) {
        if imp::is_enotconn_timeout(&mp) {
            let cleaned = clean_dead_mount_at(
                &mp,
                &table,
                DeadMountPolicy::ExplicitClean {
                    expected_kernel_id: Some(m.kernel_mount_id),
                },
            )?;
            if cleaned {
                return Ok(TeardownOutcome {
                    unmounted: true,
                    lazy: true,
                    pid: None,
                    cleaned_dead: true,
                });
            }
        }
        return Err(Error::new(
            "unmount",
            format!(
                "{} 仍被活着的进程挂着，但找不到它登记的层目录；请传 --layer 或 --repo",
                mp.display()
            ),
        )
        .into());
    }
    if table.is_mounted(&mp) {
        return Err(Error::new(
            "unmount",
            format!("{} 上挂着非 aigit-readfs 文件系统，拒绝卸载", mp.display()),
        )
        .into());
    }
    Err(Error::new(
        "usage",
        format!(
            "找不到 {} 对应的写时复制层目录（请传 --layer，传 --repo 指定仓库，或在已挂载的写时复制工作目录里运行）",
            mountpoint.display()
        ),
    )
    .into())
}

/// 等 `layer` 释放层锁并从 `mountpoint` 卸掉（只读 `probe_lock_busy` 不建文件 + 退避等待 + `mountinfo` 错传播，C2/C5/C9）。
pub fn wait_unmounted(layer: &Path, mountpoint: Option<&Path>, timeout: Duration) -> Result<bool> {
    imp::check_platform()?;
    let lock_path = layer.join("lock");
    let mp_norm = mountpoint.map(normalize_path);
    let done = fsutil::wait_backoff(
        timeout,
        timeouts::BACKOFF_INITIAL,
        timeouts::BACKOFF_MAX,
        || -> Result<Option<()>> {
            if fsutil::probe_lock_busy(&lock_path).map_err(|e| io_error(&lock_path, e))? {
                return Ok(None);
            }
            if let Some(mp) = mp_norm.as_deref()
                && imp::MountTable::read()?.is_mounted(mp)
            {
                return Ok(None);
            }
            Ok(Some(()))
        },
    )?;
    Ok(done.is_some())
}

/// 清理单个不活层残留的 `<layer>/control`、记录套接字与 `<layer>/run/ctl`（C2）。
pub fn clean_layer_session_files(layer: &Path) {
    if let Ok(Some(entry)) = read_control_entry(layer) {
        let sock = match entry {
            ControlEntry::Live(rec) => rec.socket,
            ControlEntry::LegacySocket(s) => s,
        };
        imp::cleanup_dead_socket_file(&sock);
    }
    imp::cleanup_dead_socket_file(&layer.join("run").join("ctl"));
    remove_live_record(layer);
}

/// `aigit-readfs clean --layer <L>`：核对层身份清死挂载，且**只要层不活就清残留活记录和套接字（不管卸没卸成）**（C2 / C3）。
pub fn clean_layer(layer: &Path) -> Result<Vec<PathBuf>> {
    imp::check()?;
    let layer_norm = normalize_path(layer);
    let table = imp::MountTable::read()?;
    let own_id = if layer_norm.is_dir() {
        read_layer_id(&layer_norm)?
    } else {
        None
    };

    let mut cleaned = Vec::new();
    let mp = current_or_home_mountpoint(&layer_norm, &table)?.or_else(|| {
        imp::base_dir()
            .ok()
            .map(|base| slots::first_mountpoint(&base, &layer_norm))
    });
    if let Some(mp) = mp
        && table.find_readfs(&mp).is_some()
        && imp::is_enotconn_timeout(&mp)
    {
        let policy = DeadMountPolicy::OwnLayer(own_id.as_deref().unwrap_or(""));
        if clean_dead_mount_at(&mp, &table, policy)? {
            cleaned.push(mp);
        }
    }

    let fresh = imp::MountTable::read()?;
    let is_live = if layer_norm.is_dir() {
        active_live_record(&layer_norm, &fresh)?.is_some()
            || fsutil::probe_lock_busy(&layer_norm.join("lock"))
                .map_err(|e| io_error(&layer_norm.join("lock"), e))?
    } else {
        false
    };
    if !is_live && layer_norm.is_dir() {
        clean_layer_session_files(&layer_norm);
    }
    sweep_stale_locks();
    Ok(cleaned)
}

/// `aigit-readfs clean --mountpoint <MP>`：清单个指定挂载点上的死挂载并顺手回收空闲锁文件。
pub fn clean_mountpoint(mountpoint: &Path) -> Result<bool> {
    imp::check()?;
    let table = imp::MountTable::read()?;
    let removed = clean_dead_mount_at(
        mountpoint,
        &table,
        DeadMountPolicy::ExplicitClean {
            expected_kernel_id: None,
        },
    )?;
    sweep_stale_locks();
    Ok(removed)
}

/// `aigit-readfs clean`（无参）：单次读 `mountinfo` 清理本用户全部断连 `fuse.aigit-readfs` 挂载、
/// 清理私有目录死 `*.ctl` 套接字并回收空闲锁文件（C2 / C9）。
pub fn clean_all() -> Result<Vec<PathBuf>> {
    imp::check()?;
    let table = imp::MountTable::read()?;
    let mut cleaned = Vec::new();
    for m in table.readfs_mounts() {
        let lock_path = slots::clean_lock_path(&m.mountpoint)?;
        let _clean =
            fsutil::lock_exclusive_checked(&lock_path).map_err(|e| io_error(&lock_path, e))?;
        let removed = clean_dead_mount_locked(
            &m.mountpoint,
            &table,
            DeadMountPolicy::ExplicitClean {
                expected_kernel_id: Some(m.kernel_mount_id),
            },
        )?;
        if removed {
            cleaned.push(m.mountpoint);
        }
    }
    if let Ok(base) = imp::base_dir() {
        imp::cleanup_dead_sockets(&base);
    }
    if let Ok(short) = imp::short_control_dir() {
        imp::cleanup_dead_sockets(&short);
    }
    sweep_stale_locks();
    cleaned.sort();
    cleaned.dedup();
    Ok(cleaned)
}

/// 供 `Mount::new` / `Mount::cow` 建默认槽位前顺手清理 `base` 下的残留挂载与死套接字。
pub(crate) fn clean_under_base(base: &Path) -> Result<Vec<PathBuf>> {
    let table = imp::MountTable::read()?;
    let mut cleaned = Vec::new();
    for m in table.readfs_mounts() {
        if m.mountpoint.parent() != Some(base) {
            continue;
        }
        let lock_path = slots::clean_lock_path(&m.mountpoint)?;
        let _clean =
            fsutil::lock_exclusive_checked(&lock_path).map_err(|e| io_error(&lock_path, e))?;
        if clean_dead_mount_locked(
            &m.mountpoint,
            &table,
            DeadMountPolicy::ExplicitClean {
                expected_kernel_id: Some(m.kernel_mount_id),
            },
        )? {
            cleaned.push(m.mountpoint);
        }
    }
    imp::cleanup_dead_sockets(base);
    Ok(cleaned)
}
