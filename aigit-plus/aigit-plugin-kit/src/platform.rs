//! 共用代码里唯一能写操作系统专有做法的文件。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 要跑的 git 程序。
pub fn git_program() -> &'static Path {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    GIT.get_or_init(imp::git_program)
}

/// PATH 上叫 `name` 的文件。
pub fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    pub fn git_program() -> PathBuf {
        "git".into()
    }
}

#[cfg(windows)]
mod imp {
    use super::on_path;
    use std::path::PathBuf;

    /// Git for Windows 放在 PATH 上的 `cmd\git.exe` 只是个转手的启动器，
    /// 每次多起一个进程：找得到真的那个就直接用它。
    pub fn git_program() -> PathBuf {
        if let Some(launcher) = on_path("git.exe")
            && let Some(dir) = launcher.parent()
            && dir
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("cmd"))
            && let Some(root) = dir.parent()
        {
            for arch in ["mingw64", "clangarm64", "mingw32"] {
                let real = root.join(arch).join("bin").join("git.exe");
                if real.is_file() {
                    return real;
                }
            }
        }
        "git".into()
    }
}
