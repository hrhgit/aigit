//! `aigit-setup` 唯一允许使用操作系统专有接口的文件：在 PATH 上找可执行程序、查用户家目录、
//! 清理 Windows `canonicalize` 带出的 `\\?\` 逐字路径前缀。

use std::path::{Path, PathBuf};

/// 在 `PATH` 上找名为 `name` 的可执行程序（如果 `name` 自带路径分隔符则直接检查该路径）。
pub fn find_program(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let raw = Path::new(name);
    if raw.components().count() > 1 {
        return imp::resolve_file(raw);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if let Some(found) = imp::resolve_file(&dir.join(name)) {
            return Some(found);
        }
    }
    None
}

/// 当前用户的家目录（Unix 读 `HOME`，Windows 读 `USERPROFILE` / `HOMEDRIVE`+`HOMEPATH` / `HOME`）。
pub fn home_dir() -> Option<PathBuf> {
    imp::home_dir()
}

/// 文件是否具有可执行权限位（Unix 检查 `0o111`，Windows 视为可执行）。
pub fn is_executable(meta: &std::fs::Metadata) -> bool {
    imp::is_executable(meta)
}

/// 给 git 的 POSIX `sh` 脚本用的路径写法（Windows 剥离逐字前缀并转为 `/`；含换行或空字节拒绝）。
pub fn shell_path(path: &Path) -> Option<String> {
    let clean = strip_verbatim(path.to_path_buf());
    let text = clean.to_str()?;
    let text = if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.to_string()
    };
    (!text.contains(['\n', '\r', '\0'])).then_some(text)
}

/// 两个路径是否指向同一个位置（优先 `canonicalize`，失败退回字面比较）。
pub fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

/// 去掉 Windows `std::fs::canonicalize` 带出的 `\\?\` / `\\?\UNC\` 逐字路径前缀，
/// 避免打印给人看、写进配置或传给外部宿主 / `cmd` 的路径带着逐字前缀：
/// - `\\?\C:\…` -> `C:\…`
/// - `\\?\UNC\server\share\…` -> `\\server\share\…`
/// - 其余路径（包括 POSIX 路径和非盘符设备路径）原样返回。
pub fn strip_verbatim(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    let stripped = strip_verbatim_str(text);
    if stripped.len() == text.len() {
        path
    } else {
        PathBuf::from(stripped)
    }
}

/// 纯字符串版本的逐字路径前缀剥离（保留原有分隔符，Linux 上同样可单测）。
pub fn strip_verbatim_str(text: &str) -> String {
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
        {
            return rest.to_string();
        }
    }
    text.to_string()
}

#[cfg(unix)]
mod imp {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    pub fn resolve_file(path: &Path) -> Option<PathBuf> {
        let meta = std::fs::metadata(path).ok()?;
        if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
            Some(path.to_path_buf())
        } else {
            None
        }
    }

    pub fn is_executable(meta: &std::fs::Metadata) -> bool {
        meta.permissions().mode() & 0o111 != 0
    }

    pub fn home_dir() -> Option<PathBuf> {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

#[cfg(windows)]
mod imp {
    use std::path::{Path, PathBuf};

    pub fn resolve_file(path: &Path) -> Option<PathBuf> {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
        let has_ext = path.extension().is_some();
        if !has_ext {
            for ext in ["exe", "cmd", "bat"] {
                let candidate = path.with_extension(ext);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    pub fn is_executable(_meta: &std::fs::Metadata) -> bool {
        true
    }

    pub fn home_dir() -> Option<PathBuf> {
        if let Some(v) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(v));
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut full = drive;
            full.push(path);
            return Some(PathBuf::from(full));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::{find_program, strip_verbatim, strip_verbatim_str};
    use std::path::PathBuf;

    #[test]
    fn finds_git_on_path_and_rejects_missing() {
        assert!(find_program("git").is_some());
        assert!(find_program("aigit-definitely-nonexistent-binary-xyz").is_none());
        assert!(find_program("").is_none());
    }

    #[test]
    fn strip_verbatim_handles_drive_unc_and_other_paths() {
        assert_eq!(
            strip_verbatim_str(r"\\?\C:\Users\alice\root\0.2.0\hosts\agy"),
            r"C:\Users\alice\root\0.2.0\hosts\agy"
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\D:\")),
            PathBuf::from(r"D:\")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\UNC\server\share\aigit\hosts\agy")),
            PathBuf::from(r"\\server\share\aigit\hosts\agy")
        );
        for unchanged in [
            "/home/alice/root/0.2.0/hosts/agy",
            r"C:\Users\alice\root\0.2.0\hosts\agy",
            r"\\server\share\aigit\hosts\agy",
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\hosts\agy",
        ] {
            assert_eq!(strip_verbatim_str(unchanged), unchanged);
            assert_eq!(
                strip_verbatim(PathBuf::from(unchanged)),
                PathBuf::from(unchanged)
            );
        }
    }
}
