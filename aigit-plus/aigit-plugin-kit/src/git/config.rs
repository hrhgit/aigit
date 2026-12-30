//! 读 git 配置：多值与清空、布尔与整数的写法，都和 git 一致。

use super::{ConfigOriginEntry, Git, Out, RepoDirs, command, output};
use crate::{Result, err, platform};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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

/// 一次读取的结果。Git 用有无换行区分只写键和显式空值。
pub(super) type Entries = Vec<(ConfigOriginEntry, bool)>;
type ReadConfig = fn(&RepoDirs) -> Option<Entries>;
pub(super) static IN_PROCESS: OnceLock<ReadConfig> = OnceLock::new();

pub(super) struct Config {
    pub entries: Entries,
    local: PathBuf,
    cwd: PathBuf,
    files: Vec<(PathBuf, Option<platform::FileStamp>)>,
}

type Cache = HashMap<RepoDirs, Arc<Config>>;

fn force_external() -> bool {
    std::env::var_os("AIGIT_NO_LIB").is_some()
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// 常驻程序每轮重新取配置。写配置后也清掉，包含可能引用该文件的其他仓库。
pub fn clear_queries() {
    cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn watched(dirs: &RepoDirs) -> Vec<PathBuf> {
    let mut paths = super::watch::global_config_paths();
    paths.extend([
        dirs.common_dir.join("config"),
        dirs.git_dir.join("config.worktree"),
        dirs.git_dir.join("HEAD"),
    ]);
    if let Some(path) = std::env::var_os("GIT_CONFIG_SYSTEM")
        .map(PathBuf::from)
        .or_else(platform::system_git_config)
    {
        paths.push(path);
    }
    if let Some(path) = std::env::var_os("GIT_CONFIG") {
        paths.push(PathBuf::from(path));
    }
    paths
}

impl Config {
    fn current(&self) -> bool {
        self.files
            .iter()
            .all(|(path, stamp)| platform::file_stamp(path) == *stamp)
    }

    fn origin(&self, entry: &ConfigOriginEntry) -> Option<PathBuf> {
        entry.file_path().map(|path| self.cwd.join(path))
    }

    fn local(&self, entry: &ConfigOriginEntry) -> bool {
        entry.scope == "local"
            && self.origin(entry).is_some_and(|path| {
                path == self.local || path.canonicalize().ok().as_ref() == Some(&self.local)
            })
    }

    fn pairs(&self, local: bool) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.entries
            .iter()
            .filter(move |(entry, _)| !local || self.local(entry))
            .map(|(entry, has_value)| {
                (
                    entry.key.as_str(),
                    has_value.then_some(entry.value.as_str()),
                )
            })
    }
}

pub(super) fn read(dirs: &RepoDirs) -> Result<Arc<Config>> {
    read_for(dirs, None)
}

fn read_for(dirs: &RepoDirs, what: Option<&str>) -> Result<Arc<Config>> {
    let mut cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    let uncached = force_external() || std::env::var_os("GIT_CONFIG").is_some();
    if let Some(config) = cache.get(dirs).filter(|c| !uncached && c.current()) {
        return Ok(config.clone());
    }
    let cwd = dirs.worktree.as_ref().unwrap_or(&dirs.git_dir).clone();
    let local = cwd.join(dirs.common_dir.join("config"));
    let mut files: Vec<_> = watched(dirs)
        .into_iter()
        .map(|path| cwd.join(path))
        .map(|p| {
            let stamp = platform::file_stamp(&p);
            (p, stamp)
        })
        .collect();
    let entries = IN_PROCESS.get().and_then(|read| read(dirs));
    let entries = match entries {
        Some(entries) => entries,
        None => read_git(dirs, what)?,
    };
    for (entry, _) in &entries {
        let Some(path) = entry.file_path().map(|p| cwd.join(p)) else {
            continue;
        };
        if !files.iter().any(|(p, _)| *p == path) {
            let stamp = platform::file_stamp(&path);
            files.push((path, stamp));
        }
    }
    let config = Arc::new(Config {
        entries,
        cwd,
        local,
        files,
    });
    if !uncached
        && config.current()
        && !config
            .entries
            .iter()
            .any(|(entry, _)| entry.key == "include.path" || entry.key.starts_with("includeif."))
    {
        cache.insert(dirs.clone(), config.clone());
    }
    Ok(config)
}

fn read_git(dirs: &RepoDirs, what: Option<&str>) -> Result<Entries> {
    let mut cmd = super::discover::command_for_config(dirs);
    cmd.args([
        "config",
        "--null",
        "--list",
        "--show-scope",
        "--show-origin",
    ]);
    // --list by itself uses Git's include defaults (off for GIT_CONFIG).
    if what.is_none() {
        cmd.arg("--includes");
    }
    let out = output(&mut cmd, None)?;
    if out.code != 0 {
        let what = what.map(|name| format!(" {name} ")).unwrap_or_default();
        return err("config", format!("读配置{what}失败：{}", out.stderr.trim()));
    }
    Ok(super::diff::parse_config_entries(&out.stdout))
}

fn normalize_key(key: &str) -> String {
    let Some((section, rest)) = key.split_once('.') else {
        return key.to_ascii_lowercase();
    };
    let section = section.to_ascii_lowercase();
    match rest.rsplit_once('.') {
        Some((sub, name)) => format!("{section}.{sub}.{}", name.to_ascii_lowercase()),
        None => format!("{section}.{}", rest.to_ascii_lowercase()),
    }
}

type Pairs = Vec<(String, Option<String>)>;

fn matching(config: &Config, regex: &str, local: bool) -> Option<Pairs> {
    // Git 用 POSIX ERE。插件的键名模式只用两者共有的写法，特殊表达式仍交给 Git。
    if regex.contains("(?")
        || regex.contains("[.")
        || regex.contains("[=")
        || regex
            .as_bytes()
            .windows(2)
            .any(|p| p[0] == b'\\' && p[1].is_ascii_alphanumeric())
    {
        return None;
    }
    let pattern = regex_lite::RegexBuilder::new(regex)
        .dot_matches_new_line(true)
        .build()
        .ok()?;
    let mut pairs: Pairs = config
        .pairs(local)
        .filter(|(key, _)| pattern.is_match(key))
        .map(|(k, v)| (k.to_owned(), v.map(str::to_owned)))
        .collect();
    // command() 末尾的 -c 不属于真实的配置来源。
    if !local && std::env::var_os("GIT_CONFIG").is_none() && pattern.is_match("core.quotepath") {
        pairs.push(("core.quotepath".into(), Some("false".into())));
    }
    Some(pairs)
}

fn values(pairs: Pairs) -> Vec<(String, String)> {
    pairs
        .into_iter()
        .map(|(k, v)| (k, v.unwrap_or_default()))
        .collect()
}

pub(crate) fn config_regexp_in_dirs(
    dirs: &RepoDirs,
    regex: &str,
    what: Option<&str>,
) -> Result<Pairs> {
    if !force_external()
        && !(what.is_none() && std::env::var_os("GIT_CONFIG").is_some())
        && let Some(pairs) = matching(read_for(dirs, what)?.as_ref(), regex, false)
    {
        return Ok(pairs);
    }
    let mut cmd = super::command_for(dirs);
    let out = output(cmd.args(["config", "--null", "--get-regexp", regex]), None)?;
    if what.is_none() && !matches!(out.code, 0 | 1) {
        return err("config", format!("读配置失败：{}", out.stderr.trim()));
    }
    Ok(parse_config_pairs_opt(config_records_from(
        out,
        what.unwrap_or(regex),
        Some("config"),
    )?))
}

/// 在工作目录查询，保留该工作树自己的配置和条件包含。
pub fn config_regexp_in(cwd: &Path, regex: &str) -> Result<Vec<(String, String)>> {
    if !force_external()
        && let Ok(dirs) = super::discover_dirs(cwd, false)
    {
        return Ok(values(drop_cleared(config_regexp_in_dirs(
            &dirs,
            regex,
            Some(regex),
        )?)));
    }
    let mut cmd = command(cwd);
    let out = output(cmd.args(["config", "--null", "--get-regexp", regex]), None)?;
    Ok(values(drop_cleared(parse_config_pairs_opt(
        config_records_from(out, regex, Some("config"))?,
    ))))
}

impl Git {
    fn config_table(&self, what: &str, local: bool) -> Result<Option<Arc<Config>>> {
        if local && std::env::var_os("GIT_CONFIG").is_some() {
            return Ok(None);
        }
        let dirs = RepoDirs {
            worktree: None,
            git_dir: self.common_dir.clone(),
            common_dir: self.common_dir.clone(),
        };
        match read_for(&dirs, Some(what)) {
            Ok(config) => Ok(Some(config)),
            // --local 不读全局文件和 include，全量读取失败时仍可单独读本地。
            Err(_) if local => Ok(None),
            Err(e) if e.code != "config" => Err(e),
            Err(e) => match self.config_error {
                Some(code) => err(code, e.message),
                None => Ok(None),
            },
        }
    }

    fn query(&self, regex: &str, local: bool) -> Result<Pairs> {
        if !force_external()
            && let Some(config) = self.config_table(regex, local)?
            && let Some(pairs) = matching(&config, regex, local)
        {
            return Ok(pairs);
        }
        let mut args = vec!["config", "--null"];
        if local {
            args.push("--local");
        }
        args.extend(["--get-regexp", regex]);
        Ok(parse_config_pairs_opt(config_records_from(
            self.run(&args)?,
            regex,
            self.config_error,
        )?))
    }

    fn direct_all(&self, key: &str, local: bool) -> Result<Vec<String>> {
        let mut args = vec!["config", "--null"];
        if local {
            args.push("--local");
        }
        args.extend(["--get-all", key]);
        let mut out = self.run(&args)?;
        if !local {
            let raw = out.stdout.strip_suffix(b"\0").unwrap_or(&out.stdout);
            let mut at = 0;
            let mut start = 0;
            for value in raw.split(|&b| b == 0) {
                at += value.len() + 1;
                if value.trim_ascii().is_empty() {
                    start = at.min(raw.len());
                }
            }
            out.stdout = raw[start..].to_vec();
        }
        config_records_from(out, key, self.config_error)
    }

    fn all(&self, key: &str, local: bool) -> Result<Vec<String>> {
        if force_external() {
            return self.direct_all(key, local);
        }
        let name = normalize_key(key);
        let mut all: Vec<String> = if let Some(config) = self.config_table(key, local)? {
            config
                .pairs(local)
                .filter(|(k, _)| *k == name)
                .map(|(_, v)| v.unwrap_or_default().to_string())
                .collect()
        } else if local {
            return self.direct_all(key, local);
        } else {
            Vec::new()
        };
        if !local && std::env::var_os("GIT_CONFIG").is_none() && name == "core.quotepath" {
            all.push("false".into());
        }
        if !local
            && let Some(last) = all
                .iter()
                .rposition(|v| v.as_bytes().trim_ascii().is_empty())
        {
            all.drain(..=last);
        }
        all.retain(|v| !v.is_empty());
        Ok(all)
    }

    /// 与 --get-all 一致，空记录（含无值键）清掉之前的值。
    pub fn config_all(&self, key: &str) -> Result<Vec<String>> {
        self.all(key, false)
    }

    pub fn config(&self, key: &str) -> Result<Option<String>> {
        Ok(self.config_all(key)?.pop())
    }

    pub fn config_regexp(&self, regex: &str) -> Result<Vec<(String, String)>> {
        Ok(values(drop_cleared(self.query(regex, false)?)))
    }

    pub fn config_regexp_opt(&self, regex: &str) -> Result<Pairs> {
        self.query(regex, false)
    }

    pub fn config_local_all(&self, key: &str) -> Result<Vec<String>> {
        self.all(key, true)
    }

    pub fn config_local(&self, key: &str) -> Result<Option<String>> {
        Ok(self.config_local_all(key)?.pop())
    }

    pub fn config_local_regexp(&self, regex: &str) -> Result<Vec<(String, String)>> {
        Ok(values(self.query(regex, true)?))
    }

    pub fn config_bool(&self, key: &str, default: bool) -> Result<bool> {
        if force_external() {
            let out = self.run(&["config", "--type=bool", "--get", key])?;
            return match (out.code, self.config_error) {
                (0, _) => Ok(out.text() == "true"),
                (_, Some(code)) if out.code != 1 => {
                    err(code, format!("读配置 {key} 失败：{}", out.stderr.trim()))
                }
                _ => Ok(default),
            };
        }
        let Some(config) = self.config_table(key, false)? else {
            return Ok(default);
        };
        let name = normalize_key(key);
        if name == "core.quotepath" && std::env::var_os("GIT_CONFIG").is_none() {
            return Ok(false);
        }
        let mut value = default;
        for (_, raw) in config.pairs(false).filter(|(k, _)| *k == name) {
            match parse_bool(key, raw) {
                Ok(v) => value = v,
                Err(e) => {
                    return match self.config_error {
                        Some(code) => err(code, e.message),
                        None => Ok(default),
                    };
                }
            }
        }
        Ok(value)
    }
}
