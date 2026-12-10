//! 测试专用的环境变量与暂停点，全部集中在此模块（C12）。
//!
//! 除文档明示的调优项外，下列环境变量**仅供集成测试复现竞态与回退路径使用**，
//! 未设置时零开销；所有暂停点均带上限超时（[`crate::timeouts::TEST_PAUSE`]），不会永久卡住进程。

use crate::timeouts;
use aigit_plugin_kit::fsutil;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

/// 确定性暂停点：`AIGIT_READFS_TEST_PAUSE=<点名>:<目录>[,…]`（仅测试用）。
pub(crate) const ENV_PAUSE: &str = "AIGIT_READFS_TEST_PAUSE";

/// 注入套接字不支持回退：命中路径前缀时视同 `EOPNOTSUPP`（仅测试用）。
#[cfg(target_os = "linux")]
pub(crate) const ENV_SOCKET_UNSUPPORTED_PREFIX: &str =
    "AIGIT_READFS_TEST_SOCKET_UNSUPPORTED_PREFIX";

/// 限定无参 `aigit-readfs clean` 只扫描该目录前缀下的挂载与套接字（仅测试隔离用）。
pub(crate) const ENV_CLEAN_PREFIX: &str = "AIGIT_READFS_TEST_CLEAN_PREFIX";

/// 覆盖后台 `cow mount` 握手超时（毫秒，正整数）。
pub(crate) const ENV_MOUNT_TIMEOUT_MS: &str = "AIGIT_READFS_MOUNT_TIMEOUT_MS";

/// 覆盖挂载期间定时刷新下层 `last_used` 的间隔（毫秒，正整数；仅测试/调优用）。
#[cfg(target_os = "linux")]
pub(crate) const ENV_TOUCH_INTERVAL_MS: &str = "AIGIT_READFS_TOUCH_INTERVAL_MS";

/// 命中 `ENV_PAUSE` 时在 `<目录>` 原子写入 `reached` 并等 `go` 出现，超过上限后继续执行。
/// 绝不在持有 `cow.op` 写锁期间调用。
pub(crate) fn pause(point: &str) {
    let Ok(spec) = std::env::var(ENV_PAUSE) else {
        return;
    };
    pause_with_spec(point, &spec, timeouts::TEST_PAUSE);
}

fn pause_with_spec(point: &str, spec: &str, timeout: Duration) -> bool {
    let Some(dir) = spec.split(',').find_map(|item| {
        let (name, path) = item.split_once(':')?;
        (name.trim() == point && !path.is_empty()).then(|| PathBuf::from(path))
    }) else {
        return false;
    };
    let _ = std::fs::create_dir_all(&dir);
    let _ = fsutil::write_atomic(&dir.join("reached"), b"1\n", false, false);
    let go = dir.join("go");
    let resumed = fsutil::wait_backoff(
        timeout,
        timeouts::BACKOFF_INITIAL,
        timeouts::BACKOFF_MAX,
        || Ok::<Option<()>, ()>(go.exists().then_some(())),
    )
    .ok()
    .flatten()
    .is_some();
    if !resumed {
        eprintln!(
            "aigit-readfs：测试暂停点 {point} 等待 {} 超时（{}s），继续执行",
            go.display(),
            timeout.as_secs()
        );
    }
    resumed
}

/// 测试是否要求对 `path` 模拟文件系统不支持 Unix 套接字（`EOPNOTSUPP`）。
#[cfg(target_os = "linux")]
pub(crate) fn forces_socket_unsupported(path: &Path) -> bool {
    let Ok(prefix) = std::env::var(ENV_SOCKET_UNSUPPORTED_PREFIX) else {
        return false;
    };
    !prefix.is_empty() && path.starts_with(Path::new(&prefix))
}

/// 仅测试用：若设置了 `AIGIT_READFS_TEST_CLEAN_PREFIX`，无参 `clean` 只处理该规范前缀下的挂载与套接字。
pub(crate) fn clean_prefix() -> Option<PathBuf> {
    let raw = std::env::var_os(ENV_CLEAN_PREFIX)?;
    if raw.is_empty() {
        return None;
    }
    Some(fsutil::normalize_path(std::path::Path::new(&raw)))
}

/// 后台启动 `cow mount` 的握手超时。
#[doc(hidden)]
pub fn mount_timeout() -> Duration {
    parse_positive_ms(ENV_MOUNT_TIMEOUT_MS).unwrap_or(timeouts::DEFAULT_MOUNT_HANDSHAKE)
}

/// 挂载期间定时刷新下层 `last_used` 的间隔。
#[cfg(target_os = "linux")]
pub(crate) fn touch_interval() -> Duration {
    parse_positive_ms(ENV_TOUCH_INTERVAL_MS).unwrap_or(timeouts::DEFAULT_TOUCH_INTERVAL)
}

fn parse_positive_ms(env_name: &str) -> Option<Duration> {
    std::env::var(env_name)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_times_out_instead_of_hanging_and_resumes_on_go() {
        let dir = std::env::temp_dir().join(format!("aigit-readfs-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spec = format!("pt:{}", dir.display());

        // 未放行时按超时退出，不永久阻塞。
        assert!(!pause_with_spec("pt", &spec, Duration::from_millis(30)));
        assert!(dir.join("reached").exists());

        // 放行文件存在时立刻继续。
        std::fs::write(dir.join("go"), b"1\n").unwrap();
        assert!(pause_with_spec("pt", &spec, Duration::from_secs(1)));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
