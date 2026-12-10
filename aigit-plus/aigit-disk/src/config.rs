//! 配置：全部在 git 的配置里（`aigit-disk.*`），每一项都有默认值；写错的值显式报错。

use crate::{Error, NAME, REGISTER_POINTS, Repo, Result, err};
use aigit_plugin_kit::git::parse_bool;

/// 默认多久没被写过算没人用（3 小时）。
pub const DEFAULT_IDLE: u64 = 10_800;
/// 默认两圈之间至少隔多久（10 分钟）。
pub const DEFAULT_INTERVAL: u64 = 600;
/// 默认剩余空间的线：10%（1000 万分比）。
pub const DEFAULT_MIN_FREE_BPS: u64 = 1_000;

/// 剩余空间的线：百分数（万分比，0..=10000）或固定字节数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinFree {
    PercentBps(u64),
    Bytes(u64),
}

impl MinFree {
    /// 给定文件系统总大小，算出阈值字节数。
    pub fn threshold(self, total: u64) -> u64 {
        match self {
            Self::PercentBps(bps) => ((u128::from(total) * u128::from(bps)) / 10_000) as u64,
            Self::Bytes(bytes) => bytes,
        }
    }

    /// 剩余空间是否低于这条线。
    pub fn is_tight(self, total: u64, free: u64) -> bool {
        free < self.threshold(total)
    }

    /// 给人看的阈值说明（例如 `10%（20.0 GB）` 或 `20.0 GB`）。
    pub fn describe(self, total: u64) -> String {
        match self {
            Self::PercentBps(bps) => {
                let pct = if bps % 100 == 0 {
                    format!("{}%", bps / 100)
                } else {
                    format!("{:.2}%", bps as f64 / 100.0)
                };
                format!("{pct}（{}）", crate::format_bytes(self.threshold(total)))
            }
            Self::Bytes(b) => crate::format_bytes(b),
        }
    }
}

/// `aigit-disk` 的全部配置（第一版）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub auto: bool,
    pub cache: Vec<String>,
    pub idle: u64,
    pub interval: u64,
    pub min_free: MinFree,
    pub max_size: Option<u64>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto: true,
            cache: Vec::new(),
            idle: DEFAULT_IDLE,
            interval: DEFAULT_INTERVAL,
            min_free: MinFree::PercentBps(DEFAULT_MIN_FREE_BPS),
            max_size: None,
        }
    }
}

impl Config {
    /// 一次 `git config --get-regexp` 读完 `aigit-disk.*`。
    pub fn load(repo: &Repo) -> Result<Self> {
        let pairs = repo.config_regexp_opt(r"^aigit-disk\.")?;
        Self::from_pairs(&pairs)
    }

    /// 一次 `git config --get-regexp` 同时读出 `aigit-disk.*` 与是否已登记到全部钩子点（给 `status` 用）。
    pub fn load_with_installed(repo: &Repo) -> Result<(Self, bool)> {
        let pairs = repo.config_regexp_opt(r"^(aigit\.(onevent|status)|aigit-disk\.)")?;
        let mut disk_pairs = Vec::new();
        let mut on_event = false;
        let mut on_status = false;
        for (k, v) in pairs {
            if k == "aigit.onevent" {
                if v.as_deref().is_some_and(|s| s.trim() == NAME) {
                    on_event = true;
                }
            } else if k == "aigit.status" {
                if v.as_deref().is_some_and(|s| s.trim() == NAME) {
                    on_status = true;
                }
            } else if k.starts_with("aigit-disk.") {
                disk_pairs.push((k, v));
            }
        }
        let cfg = Self::from_pairs(&disk_pairs)?;
        let installed = REGISTER_POINTS.iter().all(|p| match p {
            crate::Point::OnEvent => on_event,
            crate::Point::Status => on_status,
            crate::Point::PreLand => false,
        });
        Ok((cfg, installed))
    }

    /// 从配置键值对解析 `Config`（多值项保留顺序，单值项取最后一个）。
    pub fn from_pairs(pairs: &[(String, Option<String>)]) -> Result<Self> {
        let mut auto_val: Option<Option<&str>> = None;
        let mut idle_val: Option<Option<&str>> = None;
        let mut interval_val: Option<Option<&str>> = None;
        let mut min_free_val: Option<Option<&str>> = None;
        let mut max_size_val: Option<Option<&str>> = None;
        let mut cache = Vec::new();

        for (key, val) in pairs {
            let lower = key.to_ascii_lowercase();
            match lower.as_str() {
                "aigit-disk.auto" => auto_val = Some(val.as_deref()),
                "aigit-disk.idle" => idle_val = Some(val.as_deref()),
                "aigit-disk.interval" => interval_val = Some(val.as_deref()),
                "aigit-disk.minfree" => min_free_val = Some(val.as_deref()),
                "aigit-disk.maxsize" => max_size_val = Some(val.as_deref()),
                "aigit-disk.cache" => match val.as_deref() {
                    Some(raw) => {
                        let trimmed = raw.trim();
                        if !trimmed.is_empty() {
                            cache.push(trimmed.to_string());
                        }
                    }
                    None => {
                        return err("config", "aigit-disk.cache 不能没有值");
                    }
                },
                _ => {}
            }
        }

        let auto = match auto_val {
            Some(v) => parse_bool("aigit-disk.auto", v)?,
            None => true,
        };
        let idle = match idle_val {
            Some(v) => parse_secs("aigit-disk.idle", v)?,
            None => DEFAULT_IDLE,
        };
        let interval = match interval_val {
            Some(v) => parse_secs("aigit-disk.interval", v)?,
            None => DEFAULT_INTERVAL,
        };
        let min_free = match min_free_val {
            Some(v) => parse_min_free("aigit-disk.minFree", v)?,
            None => MinFree::PercentBps(DEFAULT_MIN_FREE_BPS),
        };
        let max_size = match max_size_val {
            Some(v) => Some(parse_size("aigit-disk.maxSize", v)?),
            None => None,
        };

        Ok(Self {
            auto,
            cache,
            idle,
            interval,
            min_free,
            max_size,
        })
    }
}

fn bad_config(key: &str, raw: Option<&str>, expect: &str) -> Error {
    let shown = raw.unwrap_or("<未给值>");
    Error::new("config", format!("{key} 的值 `{shown}` 不合法：{expect}"))
}

fn parse_secs(key: &str, raw: Option<&str>) -> Result<u64> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(bad_config(key, raw, "需要非负整数秒"));
    };
    s.parse::<u64>()
        .map_err(|_| bad_config(key, raw, "需要非负整数秒"))
}

/// 解析 git 风格的大小：非负整数加可选 `k`/`m`/`g`（1024 进制，不分大小写）。
pub fn parse_size(key: &str, raw: Option<&str>) -> Result<u64> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(bad_config(
            key,
            raw,
            "需要大小（非负整数，可选 k/m/g 后缀）",
        ));
    };
    let last = s.as_bytes()[s.len() - 1];
    let (digits, mult): (&str, u64) = match last {
        b'k' | b'K' => (&s[..s.len() - 1], 1024),
        b'm' | b'M' => (&s[..s.len() - 1], 1024 * 1024),
        b'g' | b'G' => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad_config(
            key,
            raw,
            "需要大小（非负整数，可选 k/m/g 后缀）",
        ));
    }
    let n = digits
        .parse::<u64>()
        .map_err(|_| bad_config(key, raw, "大小超出范围"))?;
    n.checked_mul(mult)
        .ok_or_else(|| bad_config(key, raw, "大小超出范围"))
}

/// 解析 `minFree`：百分数（如 `10%`、`100%`、`5.5%`）或大小（如 `20g`）。
pub fn parse_min_free(key: &str, raw: Option<&str>) -> Result<MinFree> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(bad_config(key, raw, "需要百分数（如 10%）或大小（如 20g）"));
    };
    if let Some(num) = s.strip_suffix('%') {
        let bps = parse_percent_bps(num)
            .ok_or_else(|| bad_config(key, raw, "百分数必须在 0% 到 100% 之间"))?;
        return Ok(MinFree::PercentBps(bps));
    }
    Ok(MinFree::Bytes(parse_size(key, Some(s))?))
}

fn parse_percent_bps(num: &str) -> Option<u64> {
    if num.is_empty() {
        return None;
    }
    let (whole_s, frac_s) = match num.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (num, None),
    };
    if whole_s.is_empty() || !whole_s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole: u64 = whole_s.parse().ok()?;
    let frac_bps: u64 = match frac_s {
        None => 0,
        Some(f) if f.is_empty() || f.len() > 2 || !f.bytes().all(|b| b.is_ascii_digit()) => {
            return None;
        }
        Some(f) if f.len() == 1 => f.parse::<u64>().ok()? * 10,
        Some(f) => f.parse::<u64>().ok()?,
    };
    let total = whole.checked_mul(100)?.checked_add(frac_bps)?;
    (total <= 10_000).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        items
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.map(str::to_string)))
            .collect()
    }

    #[test]
    fn defaults_and_valid_overrides() {
        let def = Config::from_pairs(&[]).unwrap();
        assert_eq!(def, Config::default());

        let cfg = Config::from_pairs(&pairs(&[
            ("aigit-disk.auto", Some("false")),
            ("aigit-disk.idle", Some("60")),
            ("aigit-disk.interval", Some("30")),
            ("aigit-disk.minfree", Some("20g")),
            ("aigit-disk.maxsize", Some("512M")),
            ("aigit-disk.cache", Some("node_modules")),
            ("aigit-disk.cache", Some(".venv")),
            ("aigit-disk.pruneexpire", Some("7d")),
        ]))
        .unwrap();
        assert!(!cfg.auto);
        assert_eq!(cfg.idle, 60);
        assert_eq!(cfg.interval, 30);
        assert_eq!(cfg.min_free, MinFree::Bytes(20 * 1024 * 1024 * 1024));
        assert_eq!(cfg.max_size, Some(512 * 1024 * 1024));
        assert_eq!(cfg.cache, vec!["node_modules", ".venv"]);
    }

    #[test]
    fn rejects_invalid_values_with_config_code() {
        for (k, v) in [
            ("aigit-disk.auto", Some("maybe")),
            ("aigit-disk.idle", Some("-1")),
            ("aigit-disk.idle", Some("3h")),
            ("aigit-disk.interval", Some("abc")),
            ("aigit-disk.minfree", Some("101%")),
            ("aigit-disk.minfree", Some("-5%")),
            ("aigit-disk.minfree", Some("10tb")),
            ("aigit-disk.maxsize", Some("")),
            ("aigit-disk.maxsize", None),
            ("aigit-disk.cache", None),
        ] {
            let err = Config::from_pairs(&pairs(&[(k, v)])).unwrap_err();
            assert_eq!(err.code, "config", "{k}={v:?}: {err}");
            assert!(
                err.message
                    .to_ascii_lowercase()
                    .contains(&k.to_ascii_lowercase()),
                "error should mention key {k}: {}",
                err.message
            );
        }
    }

    #[test]
    fn min_free_percent_boundaries() {
        let zero = parse_min_free("k", Some("0%")).unwrap();
        assert!(!zero.is_tight(1000, 0));
        let full = parse_min_free("k", Some("100%")).unwrap();
        assert_eq!(full.threshold(1000), 1000);
        assert!(full.is_tight(1000, 999));
        assert!(!full.is_tight(1000, 1000));
        let ten = parse_min_free("k", Some("10%")).unwrap();
        assert_eq!(ten.threshold(1000), 100);
        assert!(ten.is_tight(1000, 99));
        assert!(!ten.is_tight(1000, 100));
    }
}
