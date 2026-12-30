//! Cargo 和 Nextest 在启动测试时给出当前包和程序的绝对路径。复制过来的测试
//! 仍然在原目录编过，不能用编译时的路径，也不能依赖测试中途可能改变的当前目录。

use std::path::Path;
use std::sync::LazyLock;

#[doc(hidden)]
pub fn cargo_path(key: &str) -> String {
    let path = std::env::var(key).unwrap_or_else(|e| {
        panic!("无法读取测试路径 {key}：{e}。请用 cargo test 或 nextest 启动，直接运行时请传入当前目录对应的绝对路径")
    });
    assert!(
        Path::new(&path).is_absolute(),
        "{key} 应为绝对路径，实际为 {path:?}"
    );
    path
}

/// 测试所属包的目录，包括在共用库内调用时。
pub fn manifest_dir() -> &'static Path {
    static DIR: LazyLock<String> = LazyLock::new(|| cargo_path("CARGO_MANIFEST_DIR"));
    Path::new(DIR.as_str())
}

/// 从调用方的包向上找工作区。宿主适配器、整合包和普通插件的深度不同。
pub fn workspace_root() -> &'static Path {
    static ROOT: LazyLock<&Path> = LazyLock::new(|| {
        manifest_dir()
            .ancestors()
            .find(|dir| {
                std::fs::read_to_string(dir.join("Cargo.toml"))
                    .is_ok_and(|s| s.lines().any(|line| line.trim() == "[workspace]"))
            })
            .unwrap_or_else(|| {
                panic!(
                    "从 CARGO_MANIFEST_DIR={} 找不到工作区",
                    manifest_dir().display()
                )
            })
    });
    *ROOT
}

/// 非 Rust 入口没有 Cargo 生成的变量，按发行清单在测试进程里构建。
pub fn program_path(name: &str, key: &str) -> String {
    if let Some(path) = crate::build::external_bin(name) {
        return path.into_os_string().into_string().unwrap();
    }
    cargo_path(key)
}

#[macro_export]
macro_rules! cargo_bin {
    ($name:literal) => {{
        static BIN: ::std::sync::LazyLock<String> = ::std::sync::LazyLock::new(|| {
            $crate::program_path($name, concat!("CARGO_BIN_EXE_", $name))
        });
        BIN.as_str()
    }};
}
