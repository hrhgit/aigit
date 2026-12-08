//! 哪些文件跳过，数行，过没过线。

use crate::config::{Config, Limits};
use crate::git::Repo;
use crate::{Result, glob};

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
        let l = Limits { warn: 2, max: 4 };
        assert_eq!(Over::of(2, l), Over::None);
        assert_eq!(Over::of(3, l), Over::Warn);
        assert_eq!(Over::of(5, l), Over::Max);
        assert_eq!(Over::of(9, Limits { warn: 0, max: 0 }), Over::None);
    }
}
