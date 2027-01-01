//! 测试专用的确定性暂停点与故障注入点（未设置环境变量时零开销）。
//!
//! - `AIGIT_DISK_TEST_PAUSE=<点名>:<目录>[,…]`：原子写入 `<目录>/reached` 并退避等待
//!   `<目录>/go` 出现（最多 30 秒，绝不永久卡住）。
//! - `AIGIT_DISK_FAILPOINT=<点名>[,…]`：命中时立即以退出码 99 终止进程，模拟中途被杀
//!   （不运行析构与恢复逻辑）。

use aigit_plugin_kit::fsutil;
use std::path::PathBuf;
use std::time::Duration;

const ENV_PAUSE: &str = "AIGIT_DISK_TEST_PAUSE";
const ENV_FAILPOINT: &str = "AIGIT_DISK_FAILPOINT";
const MAX_WAIT: Duration = Duration::from_secs(30);

pub(crate) fn pause(point: &str) {
    let Ok(spec) = std::env::var(ENV_PAUSE) else {
        return;
    };
    let _ = pause_with_spec(point, &spec, MAX_WAIT);
}

pub(crate) fn failpoint(point: &str) {
    let Ok(spec) = std::env::var(ENV_FAILPOINT) else {
        return;
    };
    if spec.split(',').any(|item| item.trim() == point) {
        std::process::exit(99);
    }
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
    fsutil::wait_backoff(
        timeout,
        Duration::from_millis(2),
        Duration::from_millis(20),
        || Ok::<Option<()>, ()>(go.exists().then_some(())),
    )
    .ok()
    .flatten()
    .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_times_out_and_resumes_on_go() {
        let dir = std::env::temp_dir().join(format!("aigit-disk-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spec = format!("pt:{}", dir.display());
        assert!(!pause_with_spec("pt", &spec, Duration::from_millis(25)));
        assert!(dir.join("reached").exists());
        std::fs::write(dir.join("go"), b"1\n").unwrap();
        assert!(pause_with_spec("pt", &spec, Duration::from_secs(1)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
