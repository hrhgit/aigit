//! 统一超时与退避常量：集中管理各等待窗口，并明示客户端/服务端之间的包含关系（C5/C9）。

use std::time::Duration;

/// 轮询退避的初始间隔与上限（传给 `aigit_plugin_kit::fsutil::wait_backoff`）。
pub const BACKOFF_INITIAL: Duration = Duration::from_millis(5);
pub const BACKOFF_MAX: Duration = Duration::from_millis(50);

/// 控制套接字服务端读一条请求行的超时。
pub const CONTROL_SERVER_READ: Duration = Duration::from_secs(10);

/// 控制套接字客户端等服务端回复的超时（必须长于服务端读超时及一次换下层/卸载耗时）。
pub const CONTROL_CLIENT_READ: Duration = Duration::from_secs(60);

/// 守护进程已持 `<layer>/lock` 但仍在绑定套接字、写 `<layer>/control` 交接期时的客户端短等待上限。
/// 仅用于交接窗口；普通认领与换下层不再做 2s 重试。
pub const CONTROL_HANDOFF: Duration = Duration::from_secs(2);

/// 后台启动 `cow mount` 守护后，客户端等它打出首行 JSON 的默认超时（长于 `CONTROL_HANDOFF`）。
pub const DEFAULT_MOUNT_HANDSHAKE: Duration = Duration::from_secs(30);

/// 挂载期间定时刷新下层 `last_used` 的默认间隔（30 分钟）。
pub const DEFAULT_TOUCH_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// `cow unmount` 等守护退出与挂载点消失的上限。
pub const UNMOUNT_WAIT: Duration = Duration::from_secs(10);

/// `cow init`/`cow connect` 失败回滚时，先等礼貌停下、再等强杀退出的上限。
pub const ROLLBACK_STOP_WAIT: Duration = Duration::from_secs(5);
pub const ROLLBACK_KILL_WAIT: Duration = Duration::from_secs(3);

/// 后台守护启动失败或超时后，发 `SIGTERM` 等它退出的上限。
pub const DAEMON_EXIT_WAIT: Duration = Duration::from_secs(1);

/// `run`/`cow run` 收到停机信号后，给子进程组从 `SIGTERM` 到 `SIGKILL` 的宽限，及随后等进程组退出的余量。
pub const RUN_STOP_GRACE: Duration = Duration::from_secs(2);
pub const RUN_PGRP_EXIT_EXTRA: Duration = Duration::from_millis(500);

/// 探测断连（`ENOTCONN`）时单次 `statfs` 超时：防止被 `SIGSTOP` 冻结的挂载卡死清理。
pub const STATFS_PROBE: Duration = Duration::from_millis(500);

/// 测试暂停点（`AIGIT_READFS_TEST_PAUSE`）的强制上限：避免遗留环境变量或死锁测试永久卡住。
pub const TEST_PAUSE: Duration = Duration::from_secs(30);

/// 回收 `.locks/` 悬空锁文件时的宽限，避免删掉并发刚建的锁文件。
pub const PRUNE_LOCK_FRESH_GRACE: Duration = Duration::from_secs(2);

/// 后台自动清理 runner 启动占位租约：防止子进程在接管 `.prune.lock` 前意外退出导致永久占位。
pub const AUTO_PRUNE_LAUNCH_LEASE: Duration = Duration::from_secs(30);

/// 判“还有人在用”之前的异步释放收尾等待上限（FUSE 异步 `RELEASE` 与内核挂载引用释放）。
pub const RELEASE_SETTLE: Duration = Duration::from_secs(2);
/// 收尾等待的初始退避间隔与单步上限（从 20ms 起翻倍至 320ms，避免忙等）。
pub const RELEASE_SETTLE_INITIAL: Duration = Duration::from_millis(20);
pub const RELEASE_SETTLE_MAX: Duration = Duration::from_millis(320);

/// 收尾等待单次尝试的结果：已释放并产出 `T`，或仍被占用携带现场信息 `B`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Settle<T, B> {
    Ready(T),
    Busy(B),
}

/// 判“还有人在用”之前的共用收尾等待：先立刻试一次，仍被占用时在 [`RELEASE_SETTLE`] 内
/// 按翻倍间隔（[`RELEASE_SETTLE_INITIAL`] 起至 [`RELEASE_SETTLE_MAX`]）重试，不忙等。
/// - `Ready(v)`：立刻返回；
/// - `Busy(b)`：在上限内重试，到时仍忙返回最后一次的 `Busy(b)`；
/// - `Err(e)`：真实错误，不重试、立刻向上传播。
pub(crate) fn wait_release<T, B, E>(
    try_once: impl FnMut() -> std::result::Result<Settle<T, B>, E>,
) -> std::result::Result<Settle<T, B>, E> {
    wait_release_within(
        RELEASE_SETTLE,
        RELEASE_SETTLE_INITIAL,
        RELEASE_SETTLE_MAX,
        try_once,
    )
}

pub(crate) fn wait_release_within<T, B, E>(
    limit: Duration,
    initial: Duration,
    max_step: Duration,
    mut try_once: impl FnMut() -> std::result::Result<Settle<T, B>, E>,
) -> std::result::Result<Settle<T, B>, E> {
    let mut last_busy: Option<B> = None;
    let done =
        aigit_plugin_kit::fsutil::wait_backoff(limit, initial, max_step, || match try_once()? {
            Settle::Ready(v) => Ok(Some(v)),
            Settle::Busy(b) => {
                last_busy = Some(b);
                Ok(None)
            }
        })?;
    match done {
        Some(v) => Ok(Settle::Ready(v)),
        None => Ok(Settle::Busy(
            last_busy.expect("wait_backoff polls try_once at least once"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn wait_release_returns_immediately_and_propagates_errors() {
        let mut calls = 0usize;
        let got: std::result::Result<Settle<u32, &str>, &str> = wait_release_within(
            Duration::from_secs(2),
            Duration::from_millis(20),
            Duration::from_millis(320),
            || {
                calls += 1;
                Ok(Settle::Ready(42))
            },
        );
        assert_eq!(got, Ok(Settle::Ready(42)));
        assert_eq!(calls, 1);

        let mut err_calls = 0usize;
        let err: std::result::Result<Settle<u32, &str>, &str> = wait_release_within(
            Duration::from_secs(2),
            Duration::from_millis(20),
            Duration::from_millis(320),
            || {
                err_calls += 1;
                Err("io-boom")
            },
        );
        assert_eq!(err, Err("io-boom"));
        assert_eq!(err_calls, 1);
    }

    #[test]
    fn wait_release_retries_until_clear_and_backs_off_when_still_busy() {
        let mut attempts = 0usize;
        let cleared: std::result::Result<Settle<&str, usize>, ()> = wait_release_within(
            Duration::from_secs(2),
            Duration::from_millis(10),
            Duration::from_millis(80),
            || {
                attempts += 1;
                if attempts < 3 {
                    Ok(Settle::Busy(attempts))
                } else {
                    Ok(Settle::Ready("ok"))
                }
            },
        );
        assert_eq!(cleared, Ok(Settle::Ready("ok")));
        assert_eq!(attempts, 3);

        let start = Instant::now();
        let mut busy_calls = 0usize;
        let still_busy: std::result::Result<Settle<(), usize>, ()> = wait_release_within(
            Duration::from_millis(120),
            Duration::from_millis(15),
            Duration::from_millis(60),
            || {
                busy_calls += 1;
                Ok(Settle::Busy(busy_calls))
            },
        );
        let elapsed = start.elapsed();
        assert_eq!(still_busy, Ok(Settle::Busy(busy_calls)));
        assert!(
            elapsed >= Duration::from_millis(100),
            "到时才报忙：{elapsed:?}"
        );
        assert!(
            (3..=8).contains(&busy_calls),
            "翻倍退避不应忙等：busy_calls={busy_calls}"
        );
    }
}
