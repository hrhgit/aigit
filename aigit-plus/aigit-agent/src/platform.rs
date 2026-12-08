//! 本插件里唯一允许写操作系统专有调用的文件。

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// 创建一个只有当前用户能读写的文件（Unix 上权限 0600），已存在时清空重写。
pub fn create_private_file(path: &Path) -> io::Result<File> {
    imp::create_private_file(path)
}

/// 当前用户的家目录（优先读 `HOME`，方便测试指向临时目录）。
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(imp::fallback_home)
        .map(PathBuf::from)
}

#[cfg(unix)]
mod imp {
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions, Permissions};
    use std::io;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    pub fn create_private_file(path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        Ok(file)
    }

    pub fn fallback_home() -> Option<OsString> {
        None
    }
}

#[cfg(not(unix))]
mod imp {
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::path::Path;

    pub fn create_private_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
    }

    pub fn fallback_home() -> Option<OsString> {
        std::env::var_os("USERPROFILE").filter(|v| !v.is_empty())
    }
}
