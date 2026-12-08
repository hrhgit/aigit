//! 插件集成测试共用的构建与等待辅助：定位并按源码变化重编工作区里的
//! `aigit`（或其它插件程序），轮询等待条件成立，以及向子进程标准输入写入。

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// 和 `plugin_bin`（通常是 `env!("CARGO_BIN_EXE_<插件>")`）在同一个构建目录里的 `aigit`。
/// 每个测试进程第一次用到时跑一次 `cargo build -q -p aigit --bin aigit`，
/// 由 cargo 自己按源码变化决定要不要重编；同一进程内只跑一次。
pub fn aigit_bin(plugin_bin: impl AsRef<Path>) -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| build_bin(plugin_bin.as_ref(), "aigit", "aigit"))
}

/// 按源码变化构建工作区里的某个可执行程序，返回与 `plugin_bin` 同目录下的路径。
pub fn build_bin(plugin_bin: &Path, package: &str, bin: &str) -> PathBuf {
    let dir = plugin_bin.parent().expect("bin dir");
    let exe = dir.join(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args(["build", "-q", "-p", package, "--bin", bin]);
    if dir.file_name().is_some_and(|n| n == "release") {
        cmd.arg("--release");
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if manifest_dir.is_dir() {
        cmd.current_dir(manifest_dir);
    }
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("没能启动 cargo build -p {package} --bin {bin}：{e}"));
    assert!(
        status.success(),
        "cargo build -p {package} --bin {bin} 失败"
    );
    assert!(exe.is_file(), "编完之后找不到 {bin}：{}", exe.display());
    exe
}

/// 轮询等待 `done()` 成立，超过 `limit` 则 panic；返回实际耗时。
pub fn wait_until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "等了 {limit:?} 还没有：{what}");
        std::thread::sleep(Duration::from_millis(25));
    }
    start.elapsed()
}

/// 把 `data` 写进子进程标准输入并关闭管道；子进程提前退出导致的 `BrokenPipe` 忽略，
/// 让调用方继续用退出码和输出做断言。
pub fn write_stdin(mut stdin: ChildStdin, data: &[u8]) {
    if let Err(e) = stdin.write_all(data)
        && e.kind() != ErrorKind::BrokenPipe
    {
        panic!("写入子进程标准输入失败：{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::wait_until;
    use std::time::Duration;

    #[test]
    fn wait_until_returns_once_condition_holds() {
        let mut tries = 0;
        let elapsed = wait_until("counter", Duration::from_secs(5), || {
            tries += 1;
            tries >= 3
        });
        assert_eq!(tries, 3);
        assert!(elapsed < Duration::from_secs(5));
    }
}
