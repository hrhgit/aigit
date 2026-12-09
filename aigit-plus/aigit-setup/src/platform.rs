//! `aigit-setup` 唯一允许使用操作系统专有接口的文件：在 PATH 上找可执行程序、查用户家目录。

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

/// 两个路径是否指向同一个位置（优先 `canonicalize`，失败退回字面比较）。
pub fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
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
    use super::find_program;

    #[test]
    fn finds_git_on_path_and_rejects_missing() {
        assert!(find_program("git").is_some());
        assert!(find_program("aigit-definitely-nonexistent-binary-xyz").is_none());
        assert!(find_program("").is_none());
    }
}
