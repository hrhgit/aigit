//! 统一超时与退避常量：集中管理各等待窗口，并明示客户端/服务端之间的包含关系（C5/C9）。

use std::time::Duration;

/// 轮询退避的初始间隔与上限（传给 `aigit_plugin_kit::fsutil::wait_backoff`）。
pub(crate) const BACKOFF_INITIAL: Duration = Duration::from_millis(5);
pub(crate) const BACKOFF_MAX: Duration = Duration::from_millis(50);

/// 控制套接字服务端读一条请求行的超时。
pub(crate) const CONTROL_SERVER_READ: Duration = Duration::from_secs(10);

/// 控制套接字客户端等服务端回复的超时（必须长于服务端读超时及一次换下层/卸载耗时）。
pub(crate) const CONTROL_CLIENT_READ: Duration = Duration::from_secs(60);

/// 守护进程已持 `<layer>/lock` 但仍在绑定套接字、写 `<layer>/control` 交接期时的客户端短等待上限。
/// 仅用于交接窗口；普通认领与换下层不再做 2s 重试。
pub(crate) const CONTROL_HANDOFF: Duration = Duration::from_secs(2);

/// 后台启动 `cow mount` 守护后，客户端等它打出首行 JSON 的默认超时（长于 `CONTROL_HANDOFF`）。
pub(crate) const DEFAULT_MOUNT_HANDSHAKE: Duration = Duration::from_secs(30);

/// 挂载期间定时刷新下层 `last_used` 的默认间隔（30 分钟）。
pub(crate) const DEFAULT_TOUCH_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// `cow unmount` 等守护退出与挂载点消失的上限。
pub(crate) const UNMOUNT_WAIT: Duration = Duration::from_secs(10);

/// `cow init`/`cow connect` 失败回滚时，先等礼貌停下、再等强杀退出的上限。
pub(crate) const ROLLBACK_STOP_WAIT: Duration = Duration::from_secs(5);
pub(crate) const ROLLBACK_KILL_WAIT: Duration = Duration::from_secs(3);

/// 后台守护启动失败或超时后，发 `SIGTERM` 等它退出的上限。
pub(crate) const DAEMON_EXIT_WAIT: Duration = Duration::from_secs(1);

/// `run`/`cow run` 收到停机信号后，给子进程组从 `SIGTERM` 到 `SIGKILL` 的宽限，及随后等进程组退出的余量。
pub(crate) const RUN_STOP_GRACE: Duration = Duration::from_secs(2);
pub(crate) const RUN_PGRP_EXIT_EXTRA: Duration = Duration::from_millis(500);

/// 探测断连（`ENOTCONN`）时单次 `statfs` 超时：防止被 `SIGSTOP` 冻结的挂载卡死清理。
pub(crate) const STATFS_PROBE: Duration = Duration::from_millis(500);

/// 测试暂停点（`AIGIT_READFS_TEST_PAUSE`）的强制上限：避免遗留环境变量或死锁测试永久卡住。
pub(crate) const TEST_PAUSE: Duration = Duration::from_secs(30);

/// 回收 `.locks/` 悬空锁文件时的宽限，避免删掉并发刚建的锁文件。
pub(crate) const PRUNE_LOCK_FRESH_GRACE: Duration = Duration::from_secs(2);
