//! 配置：全部在 git 的配置里（`aigit-bigfile.*`），每一项都有默认值。

use crate::Result;
use crate::git::Repo;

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
    /// 什么都没配时的样子。
    fn default() -> Self {
        Self::read(|_| Ok(vec![])).expect("不读配置就不会出错")
    }
}

impl Config {
    pub fn load(repo: &Repo) -> Result<Self> {
        Self::read(|key| repo.config_all(&format!("aigit-bigfile.{key}")))
    }

    /// 按 `get` 给的配置值（一项可以写几次）算出配置，没配的用默认值。
    fn read(get: impl Fn(&str) -> Result<Vec<String>>) -> Result<Self> {
        let number = |key: &str, default: u64| -> Result<u64> {
            let last = get(key)?.last().and_then(|v| v.trim().parse().ok());
            Ok(last.unwrap_or(default))
        };
        let list = |key: &str| -> Result<Vec<String>> {
            let all = get(key)?.into_iter().map(|v| v.trim().to_string());
            Ok(all.filter(|v| !v.is_empty()).collect())
        };
        let docs = list("docs")?;
        Ok(Self {
            code: Limits {
                warn: number("warnLines", 600)?,
                max: number("maxLines", 1000)?,
            },
            doc: Limits {
                warn: number("docWarnLines", 200)?,
                max: number("docMaxLines", 300)?,
            },
            docs: if docs.is_empty() {
                ["*.md", "*.rst", "*.adoc"].map(String::from).into()
            } else {
                docs
            },
            exclude: list("exclude")?,
            days: number("days", 14)?.max(1),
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

    /// 热点看的最近几天里最早的一天（Unix 时间除以 86400）。
    pub fn since_day(&self) -> i64 {
        crate::now() / 86_400 - self.days as i64 + 1
    }

    /// 最低的一条开着的线；比它短的文件不用数。没有开着的线就是 `None`。
    pub fn lowest(&self) -> Option<u64> {
        [self.code.warn, self.code.max, self.doc.warn, self.doc.max]
            .into_iter()
            .filter(|&n| n > 0)
            .min()
    }
}
