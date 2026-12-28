//! 读 git 配置：多值与清空、布尔与整数的写法，都和 git 一致。

use super::{Git, Out, command, output};
use crate::{Result, err};
use std::path::Path;

fn config_records_from(
    out: Out,
    what: &str,
    config_error: Option<&'static str>,
) -> Result<Vec<String>> {
    match (out.code, config_error) {
        (0, _) => Ok(out.records()),
        (_, Some(code)) if out.code != 1 => {
            let text = format!("读配置 {what} 失败：{}", out.stderr.trim());
            err(code, text)
        }
        _ => Ok(vec![]),
    }
}

fn parse_config_pairs_opt(records: Vec<String>) -> Vec<(String, Option<String>)> {
    records
        .into_iter()
        .map(|rec| match rec.split_once('\n') {
            Some((key, val)) => (key.to_string(), Some(val.to_string())),
            None => (rec, None),
        })
        .collect()
}

fn parse_config_pairs(records: Vec<String>) -> Vec<(String, String)> {
    parse_config_pairs_opt(records)
        .into_iter()
        .map(|(k, v)| (k, v.unwrap_or_default()))
        .collect()
}

fn cleared_pairs(records: Vec<String>) -> Vec<(String, String)> {
    let pairs = drop_cleared(parse_config_pairs_opt(records)).into_iter();
    pairs.map(|(k, v)| (k, v.unwrap_or_default())).collect()
}

/// 照 git 的 `credential.helper`：空值（`键 =`）表示同一个键前面写的都不算，它自己也不算。
/// 只写键不写值的（`None`）是开关的“开”，不算空值。
pub fn drop_cleared(pairs: Vec<(String, Option<String>)>) -> Vec<(String, Option<String>)> {
    let mut cleared = std::collections::HashMap::new();
    for (at, (key, val)) in pairs.iter().enumerate() {
        if val.as_deref().is_some_and(|v| v.trim().is_empty()) {
            cleared.insert(key.clone(), at);
        }
    }
    if cleared.is_empty() {
        return pairs;
    }
    let keep = |at: usize, key: &str| cleared.get(key).is_none_or(|&last| at > last);
    let pairs = pairs.into_iter().enumerate();
    pairs
        .filter(|(at, (key, _))| keep(*at, key))
        .map(|(_, pair)| pair)
        .collect()
}

/// 按 `git config --type=bool` 同一套规则解析原始配置值（`None` 表示只写键不写值）：
/// - `None` -> `true`；`Some("")` -> `false`；
/// - 大小写不敏感 `true`/`yes`/`on` -> `true`，`false`/`no`/`off` -> `false`；
/// - 合法的 git 32 位有符号整数（十进制、`0x` 十六进制、`0` 八进制、可选 `k`/`m`/`g` 单位）-> 非 0 为 `true`、0 为 `false`；
/// - 其它值按 git 一致格式报 `config` 错。
pub fn parse_bool(key: &str, value: Option<&str>) -> Result<bool> {
    let Some(raw) = value else {
        return Ok(true);
    };
    if raw.is_empty() {
        return Ok(false);
    }
    if raw.eq_ignore_ascii_case("true")
        || raw.eq_ignore_ascii_case("yes")
        || raw.eq_ignore_ascii_case("on")
    {
        return Ok(true);
    }
    if raw.eq_ignore_ascii_case("false")
        || raw.eq_ignore_ascii_case("no")
        || raw.eq_ignore_ascii_case("off")
    {
        return Ok(false);
    }
    if let Some(n) = parse_git_int(raw) {
        return Ok(n != 0);
    }
    err(
        "config",
        format!(
            "读配置 {key} 失败：fatal: bad boolean config value '{raw}' for '{}'",
            key.to_ascii_lowercase()
        ),
    )
}

/// 照 git `config.c::git_parse_signed` 解析 32 位有符号整数（允许前导空白与 `k`/`m`/`g` 单位）。
fn parse_git_int(raw: &str) -> Option<i32> {
    let s = raw.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    if rest.is_empty() {
        return None;
    }
    let (radix, digits_and_unit) =
        if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            (16u32, hex)
        } else if rest.starts_with('0') && rest.len() > 1 {
            let second = rest.as_bytes()[1];
            if second.is_ascii_digit() {
                (8u32, rest)
            } else {
                (10u32, rest)
            }
        } else {
            (10u32, rest)
        };
    let digit_end = digits_and_unit
        .bytes()
        .position(|b| !(b as char).is_digit(radix))
        .unwrap_or(digits_and_unit.len());
    if digit_end == 0 {
        return None;
    }
    let digits = &digits_and_unit[..digit_end];
    let unit = &digits_and_unit[digit_end..];
    let mult: i128 = match unit {
        "" => 1,
        "k" | "K" => 1024,
        "m" | "M" => 1024 * 1024,
        "g" | "G" => 1024 * 1024 * 1024,
        _ => return None,
    };
    let mut mag: i128 = 0;
    for b in digits.bytes() {
        let d = i128::from((b as char).to_digit(radix)?);
        mag = mag.checked_mul(i128::from(radix))?.checked_add(d)?;
        if mag > i128::from(i32::MAX) + 1 {
            return None;
        }
    }
    let scaled = mag.checked_mul(mult)?;
    let signed = if neg { -scaled } else { scaled };
    i32::try_from(signed).ok()
}

/// 在 `cwd` 里直接跑一次 `git config --null --get-regexp <regex>`（无需先 `Git::discover`）。
/// 返回 `(键, 值)`（按配置顺序，支持多行值）；无匹配（退出码 1）返回空表；配置错误返回 `Err`。
pub fn config_regexp_in(cwd: &Path, regex: &str) -> Result<Vec<(String, String)>> {
    let mut cmd = command(cwd);
    cmd.args(["config", "--null", "--get-regexp", regex]);
    let out = output(&mut cmd, None)?;
    let records = config_records_from(out, regex, Some("config"))?;
    Ok(cleared_pairs(records))
}

impl Git {
    /// git 配置里的一些值（`--null` 分隔），没有就是空的。
    fn config_records(&self, what: &str, args: &[&str]) -> Result<Vec<String>> {
        let out = self.run(&[&["config", "--null"], args].concat())?;
        config_records_from(out, what, self.config_error)
    }

    /// 一个配置项的所有值，没有就是空的。空值清掉它前面的（见 [`drop_cleared`]）。
    pub fn config_all(&self, key: &str) -> Result<Vec<String>> {
        let out = self.run(&["config", "--null", "--get-all", key])?;
        let last_empty = |raw: &[u8]| {
            let raw = raw.strip_suffix(b"\0").unwrap_or(raw);
            let all: Vec<_> = raw.split(|&b| b == 0).collect();
            let after = all.iter().rposition(|v| v.trim_ascii().is_empty());
            all[after.map_or(0, |at| at + 1)..].join(&0)
        };
        let out = Out {
            stdout: last_empty(&out.stdout),
            ..out
        };
        config_records_from(out, key, self.config_error)
    }

    /// 一个配置项的值（有几个取最后一个），没有就是 `None`。
    pub fn config(&self, key: &str) -> Result<Option<String>> {
        Ok(self.config_all(key)?.pop())
    }

    /// 键合得上式子的配置项：键（小写）和值，按配置里的顺序。空值清掉同一个键前面的。
    pub fn config_regexp(&self, regex: &str) -> Result<Vec<(String, String)>> {
        let records = self.config_records(regex, &["--get-regexp", regex])?;
        Ok(cleared_pairs(records))
    }

    /// 同 [`Self::config_regexp`]，保留无值键（`None`）与空值（`Some("")`）的区别，
    /// 便于配合 [`parse_bool`] 在一次正则查询内解析布尔配置项。
    pub fn config_regexp_opt(&self, regex: &str) -> Result<Vec<(String, Option<String>)>> {
        let records = self.config_records(regex, &["--get-regexp", regex])?;
        Ok(parse_config_pairs_opt(records))
    }

    /// 仅本仓库（`--local`）一个配置项的所有值（NUL 分隔），不读全局/系统配置。
    pub fn config_local_all(&self, key: &str) -> Result<Vec<String>> {
        self.config_records(key, &["--local", "--get-all", key])
    }

    /// 仅本仓库（`--local`）一个配置项的值（有几个取最后一个），没有就是 `None`。
    pub fn config_local(&self, key: &str) -> Result<Option<String>> {
        Ok(self.config_local_all(key)?.pop())
    }

    /// 仅本仓库（`--local`）键合得上式子的配置项（NUL 分隔），不读全局/系统配置。
    pub fn config_local_regexp(&self, regex: &str) -> Result<Vec<(String, String)>> {
        let records = self.config_records(regex, &["--local", "--get-regexp", regex])?;
        Ok(parse_config_pairs(records))
    }

    /// 一个是非的配置项，没有时是 `default`；值非法或配置文件损坏（退出码 2 以上）按 `config_error` 报错。
    pub fn config_bool(&self, key: &str, default: bool) -> Result<bool> {
        let out = self.run(&["config", "--type=bool", "--get", key])?;
        match (out.code, self.config_error) {
            (0, _) => Ok(out.text() == "true"),
            (_, Some(code)) if out.code != 1 => {
                err(code, format!("读配置 {key} 失败：{}", out.stderr.trim()))
            }
            _ => Ok(default),
        }
    }
}
