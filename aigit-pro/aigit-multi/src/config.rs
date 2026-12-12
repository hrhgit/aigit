//! 配置：全部存在 git 配置里（`aigit-multi.*`），每项都有默认值；写错的值显式报 `config` 错。

use crate::{Error, NAME, REGISTER_POINTS, Repo, Result, err, short_id};
use aigit_plugin_kit::git::parse_bool;
use aigit_plugin_kit::platform;
use std::time::Duration;

/// 默认没有通知时隔几秒问一次远端。
pub const DEFAULT_POLL_INTERVAL: u64 = 5;
/// 默认两次推送之间至少隔几秒。
pub const DEFAULT_PUSH_INTERVAL: u64 = 2;
/// 远端是 github.com 时 `install` 写入的推送间隔（秒）。
pub const GITHUB_PUSH_INTERVAL: u64 = 30;
/// 默认本机多久没有事件同步程序自己退出（秒；0 是不退）。
pub const DEFAULT_IDLE_EXIT: u64 = 0;
/// 默认落过地的版本进了共有主干后再留几天（0 是进了共有主干就不留）。
pub const DEFAULT_KEEP_DAYS: u64 = 14;
/// 默认一台机器多少天没来在状态里标为过期（0 是不标过期）。
pub const DEFAULT_STALE_DAYS: u64 = 30;
/// 默认远端连得上时，本机落地多少秒还没进共有主干才报警（0 是不报警）。
pub const DEFAULT_ALARM_AFTER: u64 = 600;
/// 默认单条远端 git 命令的超时时间（秒；0 是不限）。
pub const DEFAULT_REMOTE_TIMEOUT: u64 = 120;

/// 读取的 `aigit-multi.*` 配置（附带 `aigit.machineName`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub remote: Option<String>,
    pub paused: bool,
    pub versions: bool,
    pub poll_interval: u64,
    pub push_interval: u64,
    /// 用户（或早先安装）是否在 git 配置里显式写过 `aigit-multi.pushInterval`。
    pub has_explicit_push_interval: bool,
    pub idle_exit: u64,
    pub keep_days: u64,
    pub stale_days: u64,
    pub alarm_after: u64,
    pub remote_timeout: u64,
    /// `aigit.machineName`（随同一条 `git config --get-regexp` 顺带读出）。
    pub machine_name: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            remote: None,
            paused: false,
            versions: true,
            poll_interval: DEFAULT_POLL_INTERVAL,
            push_interval: DEFAULT_PUSH_INTERVAL,
            has_explicit_push_interval: false,
            idle_exit: DEFAULT_IDLE_EXIT,
            keep_days: DEFAULT_KEEP_DAYS,
            stale_days: DEFAULT_STALE_DAYS,
            alarm_after: DEFAULT_ALARM_AFTER,
            remote_timeout: DEFAULT_REMOTE_TIMEOUT,
            machine_name: None,
        }
    }
}

impl Config {
    /// 一次 `git config --get-regexp` 读完 `aigit-multi.*` 与 `aigit.machineName`。
    pub fn load(repo: &Repo) -> Result<Self> {
        let pairs = repo.config_regexp_opt(r"^(aigit-multi\.|aigit\.machinename$)")?;
        Self::from_pairs(&pairs)
    }

    /// 一次 `git config --get-regexp` 同时读出配置与是否已登记到全部钩子点（给 `status` / `daemon` 用）。
    pub fn load_with_installed(repo: &Repo) -> Result<(Self, bool)> {
        let pairs =
            repo.config_regexp_opt(r"^(aigit\.(onevent|status|machinename)$|aigit-multi\.)")?;
        let mut multi_pairs = Vec::new();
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
            } else if k.starts_with("aigit-multi.") || k == "aigit.machinename" {
                multi_pairs.push((k, v));
            }
        }
        let cfg = Self::from_pairs(&multi_pairs)?;
        let points_ok = REGISTER_POINTS.iter().all(|p| match p {
            crate::Point::OnEvent => on_event,
            crate::Point::Status => on_status,
            crate::Point::PreLand => false,
        });
        let installed = points_ok && cfg.remote.is_some();
        Ok((cfg, installed))
    }

    /// 从配置键值对解析 `Config`（单值项取最后一个）。
    pub fn from_pairs(pairs: &[(String, Option<String>)]) -> Result<Self> {
        let mut remote_val: Option<Option<&str>> = None;
        let mut paused_val: Option<Option<&str>> = None;
        let mut versions_val: Option<Option<&str>> = None;
        let mut poll_val: Option<Option<&str>> = None;
        let mut push_val: Option<Option<&str>> = None;
        let mut idle_val: Option<Option<&str>> = None;
        let mut keep_val: Option<Option<&str>> = None;
        let mut stale_val: Option<Option<&str>> = None;
        let mut alarm_after_val: Option<Option<&str>> = None;
        let mut remote_timeout_val: Option<Option<&str>> = None;
        let mut machine_name: Option<String> = None;

        for (key, val) in pairs {
            match key.to_ascii_lowercase().as_str() {
                "aigit-multi.remote" => remote_val = Some(val.as_deref()),
                "aigit-multi.paused" => paused_val = Some(val.as_deref()),
                "aigit-multi.versions" => versions_val = Some(val.as_deref()),
                "aigit-multi.pollinterval" => poll_val = Some(val.as_deref()),
                "aigit-multi.pushinterval" => push_val = Some(val.as_deref()),
                "aigit-multi.idleexit" => idle_val = Some(val.as_deref()),
                "aigit-multi.keepdays" => keep_val = Some(val.as_deref()),
                "aigit-multi.staledays" => stale_val = Some(val.as_deref()),
                "aigit-multi.alarmafter" => alarm_after_val = Some(val.as_deref()),
                "aigit-multi.remotetimeout" => remote_timeout_val = Some(val.as_deref()),
                "aigit.machinename" => {
                    machine_name = val
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
                        .map(str::to_string);
                }
                _ => {}
            }
        }

        let remote = match remote_val {
            Some(v) => Some(parse_remote("aigit-multi.remote", v)?),
            None => None,
        };
        let paused = match paused_val {
            Some(v) => parse_bool("aigit-multi.paused", v)?,
            None => false,
        };
        let versions = match versions_val {
            Some(v) => parse_bool("aigit-multi.versions", v)?,
            None => true,
        };
        let poll_interval = opt_u64(
            poll_val,
            "aigit-multi.pollInterval",
            DEFAULT_POLL_INTERVAL,
            "需要非负整数秒",
        )?;
        let has_explicit_push_interval = push_val.is_some();
        let push_interval = opt_u64(
            push_val,
            "aigit-multi.pushInterval",
            DEFAULT_PUSH_INTERVAL,
            "需要非负整数秒",
        )?;
        let idle_exit = opt_u64(
            idle_val,
            "aigit-multi.idleExit",
            DEFAULT_IDLE_EXIT,
            "需要非负整数秒（0 表示不退出）",
        )?;
        let keep_days = opt_u64(
            keep_val,
            "aigit-multi.keepDays",
            DEFAULT_KEEP_DAYS,
            "需要非负整数天（0 表示进了共有主干就不留）",
        )?;
        let stale_days = opt_u64(
            stale_val,
            "aigit-multi.staleDays",
            DEFAULT_STALE_DAYS,
            "需要非负整数天（0 表示不标过期）",
        )?;
        let alarm_after = opt_u64(
            alarm_after_val,
            "aigit-multi.alarmAfter",
            DEFAULT_ALARM_AFTER,
            "需要非负整数秒（0 表示不报警）",
        )?;
        let remote_timeout = opt_u64(
            remote_timeout_val,
            "aigit-multi.remoteTimeout",
            DEFAULT_REMOTE_TIMEOUT,
            "需要非负整数秒（0 表示不限）",
        )?;

        Ok(Self {
            remote,
            paused,
            versions,
            poll_interval,
            push_interval,
            has_explicit_push_interval,
            idle_exit,
            keep_days,
            stale_days,
            alarm_after,
            remote_timeout,
            machine_name,
        })
    }

    /// 单条远端 git 命令的超时时间；`0` 表示不限（返回 `None`）。
    pub fn remote_timeout_duration(&self) -> Option<Duration> {
        (self.remote_timeout > 0).then(|| Duration::from_secs(self.remote_timeout))
    }

    /// 要求已配置 `aigit-multi.remote`，否则报 `not_installed`。
    pub fn require_remote(&self) -> Result<&str> {
        self.remote.as_deref().ok_or_else(|| {
            Error::new(
                "not_installed",
                "还没有配置远端（aigit-multi.remote）：先运行 aigit multi install <远端>",
            )
        })
    }

    /// 本机给人看的名字：先取配置里的 `aigit.machineName`，再退回主机名，再退回机器号前 8 位。
    pub fn effective_machine_name(&self, machine_id: &str) -> String {
        self.machine_name
            .clone()
            .or_else(platform::hostname)
            .unwrap_or_else(|| short_id(machine_id).to_string())
    }
}

/// 计算去掉本仓库 `--local` 覆写之后，`aigit-multi.versions` 的生效值（给 `install --dry-run` 用）。
pub fn effective_versions_without_local(repo: &Repo) -> Result<bool> {
    let out = repo.run(&[
        "config",
        "--null",
        "--show-scope",
        "--get-all",
        "aigit-multi.versions",
    ])?;
    match out.code {
        1 => Ok(true),
        0 => {
            let mut last_non_local: Option<Option<String>> = None;
            let mut it = out.stdout.split(|&b| b == 0);
            while let Some(scope_bytes) = it.next() {
                if scope_bytes.is_empty() {
                    break;
                }
                let Some(val_bytes) = it.next() else {
                    break;
                };
                let scope = String::from_utf8_lossy(scope_bytes);
                if scope != "local" && scope != "worktree" {
                    let val = String::from_utf8_lossy(val_bytes).into_owned();
                    last_non_local = Some(Some(val));
                }
            }
            match last_non_local {
                Some(v) => parse_bool("aigit-multi.versions", v.as_deref()),
                None => Ok(true),
            }
        }
        _ => err(
            "config",
            format!("读配置 aigit-multi.versions 失败：{}", out.stderr.trim()),
        ),
    }
}

fn bad_config(key: &str, raw: Option<&str>, expect: &str) -> Error {
    let shown = raw.unwrap_or("<未给值>");
    Error::new("config", format!("{key} 的值 `{shown}` 不合法：{expect}"))
}

fn parse_remote(key: &str, raw: Option<&str>) -> Result<String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(bad_config(key, raw, "需要非空的 git 远端名"));
    };
    if s.contains(['\n', '\r', '\0']) || s.chars().any(char::is_whitespace) {
        return Err(bad_config(key, raw, "git 远端名不能包含空白或换行"));
    }
    Ok(s.to_string())
}

fn opt_u64(raw: Option<Option<&str>>, key: &str, default: u64, expect: &str) -> Result<u64> {
    match raw {
        Some(v) => parse_u64(key, v, expect),
        None => Ok(default),
    }
}

fn parse_u64(key: &str, raw: Option<&str>, expect: &str) -> Result<u64> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(bad_config(key, raw, expect));
    };
    s.parse::<u64>().map_err(|_| bad_config(key, raw, expect))
}

/// 判断一个 git 远端地址的主机是不是 `github.com`（支持 https/http/ssh/git URL 和 SCP 写法）。
pub fn is_github_url(url: &str) -> bool {
    let trimmed = url.trim();
    let host = if let Some((_, after_scheme)) = trimmed.split_once("://") {
        let authority = after_scheme.split('/').next().unwrap_or("");
        let after_at = authority.rsplit('@').next().unwrap_or(authority);
        after_at.split(':').next().unwrap_or("")
    } else if let Some((before_colon, _)) = trimmed.split_once(':') {
        // 排除 Windows 盘符路径（如 C:\... 或 C:/...）与带路径前缀的本地目录。
        if before_colon.len() <= 1 || before_colon.contains('/') || before_colon.contains('\\') {
            return false;
        }
        before_colon.rsplit('@').next().unwrap_or(before_colon)
    } else {
        return false;
    };
    host.eq_ignore_ascii_case("github.com")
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
    fn defaults_and_overrides() {
        assert_eq!(Config::from_pairs(&[]).unwrap(), Config::default());
        assert_eq!(Config::default().idle_exit, 0);
        assert!(!Config::default().paused);
        let cfg = Config::from_pairs(&pairs(&[
            ("aigit-multi.remote", Some("origin")),
            ("aigit-multi.paused", Some("true")),
            ("aigit-multi.versions", Some("false")),
            ("aigit-multi.pollinterval", Some("1")),
            ("aigit-multi.pushinterval", Some("30")),
            ("aigit-multi.idleexit", Some("60")),
            ("aigit-multi.keepdays", Some("7")),
            ("aigit-multi.staledays", Some("60")),
            ("aigit-multi.alarmafter", Some("120")),
            ("aigit-multi.remotetimeout", Some("0")),
            ("aigit-multi.futurekey", Some("ignored")),
        ]))
        .unwrap();
        assert_eq!(cfg.remote.as_deref(), Some("origin"));
        assert!(cfg.paused);
        assert!(!cfg.versions);
        assert_eq!(cfg.poll_interval, 1);
        assert_eq!(cfg.push_interval, 30);
        assert!(cfg.has_explicit_push_interval);
        assert_eq!(cfg.idle_exit, 60);
        assert_eq!(cfg.keep_days, 7);
        assert_eq!(cfg.stale_days, 60);
        assert_eq!(cfg.alarm_after, 120);
        assert_eq!(cfg.remote_timeout, 0);
        assert_eq!(cfg.remote_timeout_duration(), None);
        assert_eq!(
            Config::default().remote_timeout_duration(),
            Some(Duration::from_secs(DEFAULT_REMOTE_TIMEOUT))
        );
    }

    #[test]
    fn rejects_invalid_values() {
        for (k, v) in [
            ("aigit-multi.remote", Some("")),
            ("aigit-multi.remote", None),
            ("aigit-multi.remote", Some("bad remote")),
            ("aigit-multi.paused", Some("maybe")),
            ("aigit-multi.versions", Some("maybe")),
            ("aigit-multi.pollInterval", Some("-1")),
            ("aigit-multi.pollInterval", Some("5s")),
            ("aigit-multi.pushInterval", Some("abc")),
            ("aigit-multi.idleExit", Some("-10")),
            ("aigit-multi.keepDays", Some("14d")),
            ("aigit-multi.staleDays", None),
            ("aigit-multi.alarmAfter", Some("-5")),
            ("aigit-multi.alarmAfter", Some("10m")),
            ("aigit-multi.alarmAfter", None),
            ("aigit-multi.remoteTimeout", Some("-1")),
            ("aigit-multi.remoteTimeout", Some("120s")),
            ("aigit-multi.remoteTimeout", None),
        ] {
            let err = Config::from_pairs(&pairs(&[(k, v)])).unwrap_err();
            assert_eq!(err.code, "config", "{k}={v:?}: {err}");
            assert!(
                err.message
                    .to_ascii_lowercase()
                    .contains(&k.to_ascii_lowercase()),
                "error should name key {k}: {}",
                err.message
            );
        }
    }

    #[test]
    fn detects_github_urls_accurately() {
        assert!(is_github_url("https://github.com/org/repo.git"));
        assert!(is_github_url("https://user@GITHUB.COM/org/repo"));
        assert!(is_github_url("ssh://git@github.com:22/org/repo.git"));
        assert!(is_github_url("git@github.com:org/repo.git"));
        assert!(is_github_url("github.com:org/repo.git"));

        assert!(!is_github_url("https://evilgithub.com/org/repo.git"));
        assert!(!is_github_url("https://github.com.evil.com/org/repo.git"));
        assert!(!is_github_url("/tmp/github.com/repo.git"));
        assert!(!is_github_url("C:\\github.com\\repo.git"));
        assert!(!is_github_url("git@gitlab.com:org/repo.git"));
    }
}
