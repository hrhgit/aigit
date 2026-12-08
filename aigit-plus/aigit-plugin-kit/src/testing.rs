//! 插件集成测试共用的构建辅助：定位并按源码变化重编工作区里的 `aigit`（或其它插件程序）。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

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
