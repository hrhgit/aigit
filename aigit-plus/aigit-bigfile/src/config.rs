//! 配置：全部在 git 的配置里（`aigit-bigfile.*`），每一项都有默认值。

use crate::Result;
use crate::git::Repo;
use aigit_plugin_kit::aigit::{RegistrationReport, check_points_from_pairs};
use aigit_plugin_kit::settings::{Kind, Scope, Setting};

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

/// 可以设置的项，默认值和 [`Config::read`] 一致。
pub fn settings() -> Vec<Setting> {
    let of = |kind, key: &str, title: &str| {
        Setting::new(
            Scope::Repo,
            kind,
            &format!("aigit-bigfile.{key}"),
            "文件大小",
            title,
        )
    };
    let lines = |key, default, title| of(Kind::Number, key, title).default(default);
    vec![
        Setting::enabled("bigfile", true, "文件太大时提醒拆开"),
        lines("warnLines", "600", "代码过多少行列进状态"),
        lines("maxLines", "1000", "代码过多少行必须拆"),
        lines("docWarnLines", "200", "文档过多少行列进状态"),
        lines("docMaxLines", "300", "文档过多少行必须拆"),
        lines("days", "14", "热点榜看最近几天").min(1),
        of(Kind::List, "docs", "哪些文件算文档").default("*.md *.rst *.adoc"),
        of(Kind::List, "exclude", "哪些文件不管"),
    ]
}

impl Config {
    pub fn load(repo: &Repo) -> Result<Self> {
        Self::from_pairs(&repo.config_regexp_opt(r"^aigit-bigfile\.")?)
    }

    /// 查状态时连登记也一起读，拿到的是同一份配置。
    pub(crate) fn load_with_registration(repo: &Repo) -> Result<(Self, RegistrationReport)> {
        let pairs = repo.config_regexp_opt(r"^(aigit\.(onevent|status)$|aigit-bigfile\.)")?;
        let registration = check_points_from_pairs(
            crate::NAME,
            crate::REGISTER_POINTS,
            "aigit bigfile install",
            &pairs,
        );
        Ok((Self::from_pairs(&pairs)?, registration))
    }

    fn from_pairs(pairs: &[(String, Option<String>)]) -> Result<Self> {
        Self::read(|key| {
            let full = format!("aigit-bigfile.{key}");
            let mut values = Vec::new();
            for (_, value) in pairs.iter().filter(|(k, _)| k.eq_ignore_ascii_case(&full)) {
                // 和单键 config_all 一样，没写值或值为空会清掉前面的同名项。
                match value {
                    Some(value) if !value.trim_ascii().is_empty() => values.push(value.clone()),
                    _ => values.clear(),
                }
            }
            Ok(values)
        })
    }

    /// 按 `get` 给的配置值（一项可以写几次）算出配置，没配的用默认值。
    fn read(get: impl Fn(&str) -> Result<Vec<String>>) -> Result<Self> {
        let number = |key: &str, default: u64| -> Result<u64> {
            let vals = get(key)?;
            let Some(raw) = vals.last() else {
                return Ok(default);
            };
            let trimmed = raw.trim();
            trimmed.parse::<u64>().map_err(|_| {
                crate::Error::new(
                    "config",
                    format!("aigit-bigfile.{key} 需要非负整数，不能是 `{trimmed}`"),
                )
            })
        };
        let list = |key: &str| -> Result<Vec<String>> {
            let all = get(key)?.into_iter().map(|v| v.trim().to_string());
            Ok(all.filter(|v| !v.is_empty()).collect())
        };
        let docs = list("docs")?;
        let days = number("days", 14)?;
        if days == 0 {
            return crate::err("config", "aigit-bigfile.days 必须大于 0");
        }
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
            days,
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

    /// 一类文件里最低的一条开着的线；比它短（字节数 <= 它）的文件不可能过线。
    pub fn min_limit(limits: Limits) -> Option<u64> {
        [limits.warn, limits.max]
            .into_iter()
            .filter(|&n| n > 0)
            .min()
    }

    /// 影响主干大文件扫描结果的配置指纹，用于 `scan-cache.json` 失效判定。
    pub fn scan_fingerprint(&self) -> String {
        serde_json::json!({
            "cw": self.code.warn,
            "cm": self.code.max,
            "dw": self.doc.warn,
            "dm": self.doc.max,
            "docs": self.docs,
            "exclude": self.exclude,
        })
        .to_string()
    }

    /// 最低的一条开着的线；比它短的文件不用数。没有开着的线就是 `None`。
    pub fn lowest(&self) -> Option<u64> {
        [self.code.warn, self.code.max, self.doc.warn, self.doc.max]
            .into_iter()
            .filter(|&n| n > 0)
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn rejects_invalid_numbers_and_zero_days() {
        let bad = Config::read(|k| {
            Ok(if k == "maxLines" {
                vec!["abc".into()]
            } else {
                vec![]
            })
        })
        .unwrap_err();
        assert_eq!(bad.code, "config");

        let zero_days = Config::read(|k| {
            Ok(if k == "days" {
                vec!["0".into()]
            } else {
                vec![]
            })
        })
        .unwrap_err();
        assert_eq!(zero_days.code, "config");

        // 0 对 warn/max 仍表示关掉该上限。
        let ok = Config::read(|k| {
            Ok(if k == "maxLines" {
                vec!["0".into()]
            } else {
                vec![]
            })
        })
        .unwrap();
        assert_eq!(ok.code.max, 0);
    }
}
