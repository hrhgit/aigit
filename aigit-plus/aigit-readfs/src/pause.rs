//! 测试用的确定性暂停点：设了 `AIGIT_READFS_TEST_PAUSE=<名>:<目录>[,…]` 时，走到对应位置
//! 在 `<目录>` 里建 `reached` 文件并等到出现 `go` 文件再继续；未设环境变量时零开销。

use std::path::PathBuf;
use std::time::Duration;

const ENV: &str = "AIGIT_READFS_TEST_PAUSE";

pub(crate) fn test_pause(point: &str) {
    let Ok(spec) = std::env::var(ENV) else {
        return;
    };
    let Some(dir) = spec.split(',').find_map(|item| {
        let (name, path) = item.split_once(':')?;
        (name.trim() == point && !path.is_empty()).then(|| PathBuf::from(path))
    }) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let _ = aigit_plugin_kit::fsutil::write_atomic(&dir.join("reached"), b"1\n", false, false);
    let go = dir.join("go");
    while !go.exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
}
