//! 配置：全部在 git 的配置里（`aigit-bigfile.*`），每一项都有默认值。

use crate::Result;
use crate::git::Repo;

pub const DEFAULT_DOCS: [&str; 3] = ["*.md", "*.rst", "*.adoc"];

/// 一类文件的两条线。0 表示关掉那一条。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub warn: u64,
    pub max: u64,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub code: Limits,
    pub doc: Limits,
    pub docs: Vec<String>,
    pub exclude: Vec<String>,
    pub days: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            code: Limits {
                warn: 600,
                max: 1000,
            },
            doc: Limits {
                warn: 200,
                max: 300,
            },
            docs: DEFAULT_DOCS.iter().map(|s| s.to_string()).collect(),
            exclude: vec![],
            days: 14,
        }
    }
}

impl Config {
    pub fn load(repo: &Repo) -> Result<Self> {
        let d = Self::default();
        let number = |key: &str, default: u64| -> Result<u64> {
            Ok(repo
                .config_all(&format!("aigit-bigfile.{key}"))?
                .last()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(default))
        };
        let list = |key: &str| -> Result<Vec<String>> {
            Ok(repo
                .config_all(&format!("aigit-bigfile.{key}"))?
                .into_iter()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .collect())
        };
        let docs = list("docs")?;
        Ok(Self {
            code: Limits {
                warn: number("warnLines", d.code.warn)?,
                max: number("maxLines", d.code.max)?,
            },
            doc: Limits {
                warn: number("docWarnLines", d.doc.warn)?,
                max: number("docMaxLines", d.doc.max)?,
            },
            docs: if docs.is_empty() { d.docs } else { docs },
            exclude: list("exclude")?,
            days: number("days", d.days)?.max(1),
        })
    }

    /// 这个文件算文档吗。
    pub fn is_doc(&self, path: &str) -> bool {
        crate::glob::matches_any(&self.docs, path)
    }

    pub fn limits(&self, path: &str) -> Limits {
        if self.is_doc(path) {
            self.doc
        } else {
            self.code
        }
    }

    /// 最低的一条开着的线；比它短的文件不用数。没有开着的线就是 `None`。
    pub fn lowest(&self) -> Option<u64> {
        [self.code.warn, self.code.max, self.doc.warn, self.doc.max]
            .into_iter()
            .filter(|&n| n > 0)
            .min()
    }
}
