//! 配置：全部在 git 的配置里（`aigit-disk.*`），每一项都有默认值；写错的值显式报错。

use crate::{Error, NAME, REGISTER_POINTS, Repo, Result, err};
use aigit_plugin_kit::aigit::{RegistrationReport, check_points_from_pairs};
use aigit_plugin_kit::git::parse_bool;

/// 默认一小时内写过的不清，空间紧也不动。
pub const DEFAULT_IDLE: u64 = 3600;
/// 默认两圈之间至少隔多久（10 分钟）。
pub const DEFAULT_INTERVAL: u64 = 600;
/// 默认剩余空间的线：20 GB，小盘最多取总量的四分之一。
pub const DEFAULT_MIN_FREE: u64 = 20 * 1024 * 1024 * 1024;
/// 默认工作目录多久没人碰才能整个删（7 天）。
pub const DEFAULT_PRUNE_EXPIRE_SECS: u64 = 7 * 86_400;

/// `prune` 的到期时长（支持 `now` 或 `7d`/`24h`/`30m`/`60s`/`2w`/整数秒）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneExpire {
    /// 给人看的写法（如 `"now"`、`"7d"`）。
    pub raw: String,
    /// 到期秒数；`0` 表示 `now`（不按最近写入时间拦下）。
    pub secs: u64,
}

impl Default for PruneExpire {
    fn default() -> Self {
        Self {
            raw: "7d".to_string(),
            secs: DEFAULT_PRUNE_EXPIRE_SECS,
        }
    }
}

impl PruneExpire {
    pub fn is_now(&self) -> bool {
        self.secs == 0
    }
}

/// 剩余空间的线：没配置时的默认线、百分数（万分比，0..=10000）或固定字节数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinFree {
    Default,
    PercentBps(u64),
    Bytes(u64),
}

impl MinFree {
    /// 给定文件系统总大小，算出阈值字节数。
    pub fn threshold(self, total: u64) -> u64 {
        match self {
            Self::Default => DEFAULT_MIN_FREE.min(total / 4),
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
            Self::Default | Self::Bytes(_) => crate::format_bytes(self.threshold(total)),
        }
    }
}

/// `aigit-disk` 的全部配置（含公共约定 `aigit.generated`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub auto: bool,
    pub cache: Vec<String>,
    pub generated: Vec<String>,
    pub idle: u64,
    pub interval: u64,
    pub min_free: MinFree,
    pub max_size: Option<u64>,
    pub max_project_size: Option<u64>,
    pub prune_expire: PruneExpire,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto: true,
            cache: Vec::new(),
            generated: Vec::new(),
            idle: DEFAULT_IDLE,
            interval: DEFAULT_INTERVAL,
            min_free: MinFree::Default,
            max_size: None,
            max_project_size: None,
            prune_expire: PruneExpire::default(),
        }
    }
}

impl Config {
    /// 一次 `git config --get-regexp` 读完 `aigit-disk.*` 与 `aigit.generated`。
    pub fn load(repo: &Repo) -> Result<Self> {
        let pairs = repo.config_regexp_opt(r"^(aigit\.generated$|aigit-disk\.)")?;
        Self::from_pairs(&pairs)
    }

    /// 一次 `git config --get-regexp` 同时读出 `aigit-disk.*`、`aigit.generated` 与全部钩子点核对结果（给 `status` 用）。
    pub fn load_with_registration(repo: &Repo) -> Result<(Self, RegistrationReport)> {
        let pairs =
            repo.config_regexp_opt(r"^(aigit\.(onevent|status|generated)$|aigit-disk\.)")?;
        let registration =
            check_points_from_pairs(NAME, REGISTER_POINTS, "aigit disk install", &pairs);
        let disk_pairs: Vec<(String, Option<String>)> = pairs
            .into_iter()
            .filter(|(k, _)| k == "aigit.generated" || k.starts_with("aigit-disk."))
            .collect();
        let cfg = Self::from_pairs(&disk_pairs)?;
        Ok((cfg, registration))
    }

    /// 从配置键值对解析 `Config`（多值项保留顺序，单值项取最后一个）。
    pub fn from_pairs(pairs: &[(String, Option<String>)]) -> Result<Self> {
        let mut auto_val: Option<Option<&str>> = None;
        let mut idle_val: Option<Option<&str>> = None;
        let mut interval_val: Option<Option<&str>> = None;
        let mut min_free_val: Option<Option<&str>> = None;
        let mut max_size_val: Option<Option<&str>> = None;
        let mut project_limit = None;
        let mut prune_expire_val: Option<Option<&str>> = None;
        let mut cache = Vec::new();
        let mut generated = Vec::new();

        for (key, val) in pairs {
            let lower = key.to_ascii_lowercase();
            match lower.as_str() {
                "aigit-disk.auto" => auto_val = Some(val.as_deref()),
                "aigit-disk.idle" => idle_val = Some(val.as_deref()),
                "aigit-disk.interval" => interval_val = Some(val.as_deref()),
                "aigit-disk.minfree" => min_free_val = Some(val.as_deref()),
                "aigit-disk.maxsize" => max_size_val = Some(val.as_deref()),
                "aigit-disk.maxprojectsize" => project_limit = Some(val.as_deref()),
                "aigit-disk.pruneexpire" => prune_expire_val = Some(val.as_deref()),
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
                "aigit.generated" => match val.as_deref() {
                    Some(raw) => {
                        let trimmed = raw.trim();
                        if !trimmed.is_empty() {
                            generated.push(trimmed.to_string());
                        }
                    }
                    None => {
                        return err("config", "aigit.generated 不能没有值");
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
            None => MinFree::Default,
        };
        let max_size = match max_size_val {
            Some(v) => Some(parse_size("aigit-disk.maxSize", v)?),
            None => None,
        };
        let prune_expire = match prune_expire_val {
            Some(v) => parse_prune_expire("aigit-disk.pruneExpire", v, "config")?,
            None => PruneExpire::default(),
        };

        Ok(Self {
            auto,
            cache,
            generated,
            idle,
            interval,
            min_free,
            max_size,
            max_project_size: project_limit
                .map(|v| parse_size("aigit-disk.maxProjectSize", v))
                .transpose()?,
            prune_expire,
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

/// 解析 `pruneExpire` / `--expire`：`now` 或非负整数加单位 `s`/`m`/`h`/`d`/`w`（不写单位按秒）。
pub fn parse_prune_expire(
    key: &str,
    raw: Option<&str>,
    err_code: &'static str,
) -> Result<PruneExpire> {
    let fail = |expect: &str| {
        let shown = raw.unwrap_or("<未给值>");
        Error::new(err_code, format!("{key} 的值 `{shown}` 不合法：{expect}"))
    };
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(fail("需要 now 或非负时长（如 7d、24h、30m、60s、2w）"));
    };
    if s.eq_ignore_ascii_case("now") {
        return Ok(PruneExpire {
            raw: "now".to_string(),
            secs: 0,
        });
    }
    let last = s.as_bytes()[s.len() - 1];
    let (digits, mult): (&str, u64) = match last {
        b's' | b'S' => (&s[..s.len() - 1], 1),
        b'm' | b'M' => (&s[..s.len() - 1], 60),
        b'h' | b'H' => (&s[..s.len() - 1], 3_600),
        b'd' | b'D' => (&s[..s.len() - 1], 86_400),
        b'w' | b'W' => (&s[..s.len() - 1], 7 * 86_400),
        _ => (s, 1),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(fail("需要 now 或非负时长（如 7d、24h、30m、60s、2w）"));
    }
    let n = digits.parse::<u64>().map_err(|_| fail("时长超出范围"))?;
    let secs = n.checked_mul(mult).ok_or_else(|| fail("时长超出范围"))?;
    Ok(PruneExpire {
        raw: s.to_string(),
        secs,
    })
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
        assert_eq!(def.idle, 3600);
        const GB: u64 = 1024 * 1024 * 1024;
        assert_eq!(def.min_free.threshold(1000 * GB), 20 * GB);
        assert_eq!(def.min_free.threshold(40 * GB), 10 * GB);

        let cfg = Config::from_pairs(&pairs(&[
            ("aigit-disk.auto", Some("false")),
            ("aigit-disk.idle", Some("60")),
            ("aigit-disk.interval", Some("30")),
            ("aigit-disk.minfree", Some("20g")),
            ("aigit-disk.maxsize", Some("512M")),
            ("aigit-disk.cache", Some("node_modules")),
            ("aigit-disk.cache", Some(".venv")),
            ("aigit-disk.pruneexpire", Some("14d")),
            ("aigit.generated", Some(".claude/settings.json")),
            ("aigit.generated", Some(".agents/plugins/aigit-agent/")),
        ]))
        .unwrap();
        assert!(!cfg.auto);
        assert_eq!(cfg.idle, 60);
        assert_eq!(cfg.interval, 30);
        assert_eq!(cfg.min_free, MinFree::Bytes(20 * 1024 * 1024 * 1024));
        assert_eq!(cfg.max_size, Some(512 * 1024 * 1024));
        assert_eq!(cfg.cache, vec!["node_modules", ".venv"]);
        assert_eq!(
            cfg.generated,
            vec![".claude/settings.json", ".agents/plugins/aigit-agent/"]
        );
        assert_eq!(cfg.prune_expire.secs, 14 * 86_400);
        assert_eq!(cfg.prune_expire.raw, "14d");
    }

    #[test]
    fn prune_expire_formats() {
        let now_e = parse_prune_expire("--expire", Some("NOW"), "usage").unwrap();
        assert!(now_e.is_now());
        assert_eq!(now_e.raw, "now");
        assert_eq!(
            parse_prune_expire("k", Some("7d"), "config").unwrap().secs,
            7 * 86_400
        );
        assert_eq!(
            parse_prune_expire("k", Some("24h"), "config").unwrap().secs,
            86_400
        );
        assert_eq!(
            parse_prune_expire("k", Some("30m"), "config").unwrap().secs,
            1_800
        );
        assert_eq!(
            parse_prune_expire("k", Some("45s"), "config").unwrap().secs,
            45
        );
        assert_eq!(
            parse_prune_expire("k", Some("2w"), "config").unwrap().secs,
            14 * 86_400
        );
        assert_eq!(
            parse_prune_expire("k", Some("120"), "config").unwrap().secs,
            120
        );
        for bad in [None, Some(""), Some("-7d"), Some("1y"), Some("abc")] {
            let e = parse_prune_expire("--expire", bad, "usage").unwrap_err();
            assert_eq!(e.code, "usage");
        }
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
            ("aigit-disk.pruneexpire", Some("bogus")),
            ("aigit-disk.pruneexpire", None),
            ("aigit.generated", None),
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
