//! 哪些文件跳过，数行，过没过线。

use crate::config::{Config, Limits};
use crate::git::Repo;
use crate::{Result, glob};
use std::path::Path;

/// 锁文件：工具生成、不该手改的那种。
const LOCK_NAMES: [&str; 5] = [
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "go.sum",
    "*.lock",
];

/// 只看普通文件：链接（120000）和子模块（160000）跳过。
pub fn is_regular(mode: &str) -> bool {
    mode.starts_with("100")
}

/// 按路径就跳过的：锁文件和 `aigit-bigfile.exclude` 管到的。
pub fn skipped_path(cfg: &Config, path: &str) -> bool {
    LOCK_NAMES.iter().any(|p| glob::matches(p, path)) || glob::matches_any(&cfg.exclude, path)
}

/// 版本中的普通文件还要通过路径筛选，大小门槛由各入口决定。
pub(crate) fn should_count(cfg: &Config, mode: &str, path: &str) -> bool {
    is_regular(mode) && !skipped_path(cfg, path)
}

/// 行数：每个换行算一行，最后一行没有换行也算。含 NUL 的是二进制，给 `None`。
pub fn count_lines(data: &[u8]) -> Option<u64> {
    if data.contains(&0) {
        return None;
    }
    let newlines = data.iter().filter(|&&b| b == b'\n').count() as u64;
    let partial = u64::from(data.last().is_some_and(|&b| b != b'\n'));
    Some(newlines + partial)
}

/// 成批读对象、数行，按顺序给回；读不到或二进制的是 `None`。
pub fn line_counts(repo: &Repo, oids: &[String]) -> Result<Vec<Option<u64>>> {
    let blobs = repo.blobs(oids)?;
    Ok(blobs
        .iter()
        .map(|b| b.as_deref().and_then(count_lines))
        .collect())
}

/// 某个提交上一个文件的行数：不存在、跳过、二进制是 `Ok(None)`；
/// 提交无效、树项指向的对象缺失或 git 读取失败返回 `Err`（不误当“文件没超限”）。
pub fn lines_on(repo: &Repo, cfg: &Config, commit: &str, path: &str) -> Result<Option<u64>> {
    let Some(e) = repo.entry(commit, path)? else {
        return Ok(None);
    };
    if !should_count(cfg, &e.mode, path) {
        return Ok(None);
    }
    let Some(bytes) = repo.blobs(std::slice::from_ref(&e.oid))?.pop().flatten() else {
        return crate::err(
            "git",
            format!("提交 {commit} 中 {path} 的对象 {} 缺失", e.oid),
        );
    };
    Ok(count_lines(&bytes))
}

/// 工作目录里一个文件此刻的行数：不存在、跳过、非普通文件（链接、目录等）或二进制是 `Ok(None)`；
/// 其他读取错误返回 `Err`（调用方保守处理，不误撤）。
pub fn lines_in_workdir(cfg: &Config, dir: &Path, path: &str) -> Result<Option<u64>> {
    if skipped_path(cfg, path) {
        return Ok(None);
    }
    let full = dir.join(path);
    let meta = match std::fs::symlink_metadata(&full) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    let bytes = match std::fs::read(&full) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    Ok(count_lines(&bytes))
}

/// 过了哪条线。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    None,
    Warn,
    Max,
}

impl Over {
    pub fn of(lines: u64, limits: Limits) -> Self {
        if limits.max > 0 && lines > limits.max {
            Over::Max
        } else if limits.warn > 0 && lines > limits.warn {
            Over::Warn
        } else {
            Over::None
        }
    }

    pub fn name(self) -> Option<&'static str> {
        match self {
            Over::None => None,
            Over::Warn => Some("warn"),
            Over::Max => Some("max"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_skips() {
        assert_eq!(count_lines(b""), Some(0));
        assert_eq!(count_lines(b"a\nb\n"), Some(2));
        assert_eq!(count_lines(b"a\nb"), Some(2));
        assert_eq!(count_lines(b"a\0b"), None);
        let cfg = Config::default();
        assert!(skipped_path(&cfg, "Cargo.lock"));
        assert!(skipped_path(&cfg, "web/package-lock.json"));
        assert!(!skipped_path(&cfg, "src/lock.rs"));
        assert!(is_regular("100644") && is_regular("100755"));
        assert!(!is_regular("120000") && !is_regular("160000"));
        assert!(should_count(&cfg, "100755", "src/lock.rs"));
        assert!(!should_count(&cfg, "100644", "Cargo.lock"));
        assert!(!should_count(&cfg, "120000", "link"));
        let l = Limits { warn: 2, max: 4 };
        assert_eq!(Over::of(2, l), Over::None);
        assert_eq!(Over::of(3, l), Over::Warn);
        assert_eq!(Over::of(5, l), Over::Max);
        assert_eq!(Over::of(9, Limits { warn: 0, max: 0 }), Over::None);
    }

    #[test]
    fn lines_in_workdir_reads_regular_and_skips_absent_binary_and_lock() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-bigfile-workdir-lines-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let cfg = Config::default();

        std::fs::write(dir.join("src/a.rs"), "1\n2\n3\n").unwrap();
        std::fs::write(dir.join("src/bin.dat"), b"a\0b\n").unwrap();
        std::fs::write(dir.join("Cargo.lock"), "1\n2\n3\n").unwrap();
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();

        assert_eq!(lines_in_workdir(&cfg, &dir, "src/a.rs").unwrap(), Some(3));
        assert_eq!(
            lines_in_workdir(&cfg, &dir, "src/missing.rs").unwrap(),
            None
        );
        assert_eq!(lines_in_workdir(&cfg, &dir, "src/bin.dat").unwrap(), None);
        assert_eq!(lines_in_workdir(&cfg, &dir, "Cargo.lock").unwrap(), None);
        assert_eq!(lines_in_workdir(&cfg, &dir, "src/sub").unwrap(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
