//! 配置：全部存在 git 配置里（`aigit-multi.*`），每项都有默认值；写错的值显式报 `config` 错。

use crate::before_advance::Policy;
use crate::{Error, NAME, REGISTER_POINTS, Repo, Result, short_id};
use aigit_plugin_kit::git::{drop_cleared, parse_bool};
use aigit_plugin_kit::platform;
use aigit_plugin_kit::settings::{Kind, Scope, Setting};
use std::collections::BTreeMap;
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
    /// 只拉来源，保留配置顺序。主干始终只认 remote。
    pub also: Vec<String>,
    pub facts: BTreeMap<String, crate::facts::Capability>,
    /// Optional local provider when one plugin owns several independent facts.
    pub fact_providers: BTreeMap<String, String>,
    pub fact_refresh: BTreeMap<String, u64>,
    /// 具备 offer 和 receive 两种能力的版本提供方。off 时仍可收发其余事实。
    pub drafts: Option<String>,
    pub check: Option<String>,
    pub before_advance: BTreeMap<String, Policy>,
    pub notify: bool,
    pub wait_command: Option<String>,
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
            also: Vec::new(),
            facts: BTreeMap::new(),
            fact_providers: BTreeMap::new(),
            fact_refresh: BTreeMap::new(),
            drafts: Some("versions".into()),
            check: None,
            before_advance: BTreeMap::new(),
            notify: false,
            wait_command: None,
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

/// 未配置远端时的统一提示（`Config::require_remote` 与 `daemon::run_daemon` 共用）。
pub(crate) const NOT_INSTALLED_REMOTE_MSG: &str =
    "还没有配置远端（aigit-multi.remote）：先运行 aigit multi install <远端>";

/// 空值表示同一个键前面写的都不算，仓库设置靠它盖过本机写的。
/// 接哪个远端不归仓库定，写成空的照旧算写错，不当成没接多机。
fn in_effect(pairs: Vec<(String, Option<String>)>) -> Vec<(String, Option<String>)> {
    let is_remote = |(key, _): &(String, Option<String>)| key == "aigit-multi.remote";
    let (mut kept, rest): (Vec<_>, Vec<_>) = pairs.into_iter().partition(is_remote);
    kept.extend(drop_cleared(rest));
    kept
}

/// 供 `aigit settings` 列出，默认值和 [`Config::default`] 一致。
/// 接哪个远端由 `aigit multi install` 定，不当成设置。
pub fn settings() -> Vec<Setting> {
    let c = Config::default();
    let machine = |key: &str, value: u64, title: &str| {
        let key = format!("aigit-multi.{key}");
        Setting::new(Scope::Machine, Kind::Number, &key, "多机同步", title)
            .default(&value.to_string())
    };
    vec![
        Setting::new(
            Scope::Repo,
            Kind::Switch,
            "aigit-multi.versions",
            "共享",
            "主干以外的共享总开关，关掉就只同步主干",
        )
        .default("true"),
        Setting::new(
            Scope::Repo,
            Kind::Text,
            "aigit-multi.check",
            "检查与自动化",
            "推主干之前由哪个插件检查，写成 v1:<插件名>",
        ),
        Setting::new(
            Scope::Machine,
            Kind::Switch,
            "aigit-multi.notify",
            "多机同步",
            "向远端订阅变化和 Git 对象",
        )
        .default("false"),
        machine(
            "pollInterval",
            c.poll_interval,
            "没有通知时隔几秒问一次远端",
        ),
        machine("pushInterval", c.push_interval, "两次推送至少隔几秒"),
        machine(
            "remoteTimeout",
            c.remote_timeout,
            "一条远端命令的超时秒数，0 是不限",
        ),
        machine(
            "alarmAfter",
            c.alarm_after,
            "落地多久没进共有主干就报警，秒，0 是不报",
        ),
        machine("keepDays", c.keep_days, "进了共有主干的版本再留几天"),
        machine(
            "staleDays",
            c.stale_days,
            "一台机器几天没来算过期，0 是不标",
        ),
        machine(
            "idleExit",
            c.idle_exit,
            "本机多久没事就退出同步程序，秒，0 是不退",
        ),
    ]
}

impl Config {
    /// 一次 `git config --get-regexp` 读完 `aigit-multi.*` 与 `aigit.machineName`。
    pub fn load(repo: &Repo) -> Result<Self> {
        let pairs = repo.config_regexp_opt(r"^(aigit-multi\.|aigit\.machinename$)")?;
        Self::from_pairs(&in_effect(pairs))
    }

    /// 一次 `git config --get-regexp` 同时读出配置与是否已登记到全部钩子点（给 `status` / `daemon` 用）。
    pub fn load_with_installed(repo: &Repo) -> Result<(Self, bool)> {
        let pairs =
            repo.config_regexp_opt(r"^(aigit\.(onevent|status|machinename)$|aigit-multi\.)")?;
        let mut multi_pairs = Vec::new();
        let mut on_event = false;
        let mut on_status = false;
        for (k, v) in in_effect(pairs) {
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

    /// 从配置键值对解析 `Config`（单值项取最后一个，与 git config 优先级一致）。
    pub fn from_pairs(pairs: &[(String, Option<String>)]) -> Result<Self> {
        let mut last: BTreeMap<String, Option<&str>> = BTreeMap::new();
        let mut cfg = Self::default();
        for (key, val) in pairs {
            if key.eq_ignore_ascii_case("aigit-multi.also") {
                let source = parse_remote("aigit-multi.also", val.as_deref())?;
                if !cfg.also.contains(&source) {
                    cfg.also.push(source);
                }
            } else {
                last.insert(key.to_ascii_lowercase(), val.as_deref());
            }
        }
        // 单配 waitCommand 仍会启用订阅，显式的 notify=false 优先。
        cfg.notify = last.contains_key("aigit-multi.waitcommand");
        for (key, val) in last {
            cfg.apply_pair(&key, val)?;
        }
        cfg.also.retain(|name| cfg.remote.as_ref() != Some(name));
        Ok(cfg)
    }

    fn apply_pair(&mut self, key: &str, val: Option<&str>) -> Result<()> {
        if let Some(name) = key.strip_prefix("aigit-multi.beforeadvance.") {
            validate_plugin_name(name)?;
            let policy = match val {
                Some("v1") => Policy::Optional,
                Some("v1:required") => Policy::Required,
                _ => return crate::err("protocol", format!("{key} 只支持 v1 或 v1:required")),
            };
            self.before_advance.insert(name.to_string(), policy);
            return Ok(());
        }
        if let Some(name) = key.strip_prefix("aigit-multi.factrefresh.") {
            validate_plugin_name(name)?;
            let seconds = parse_u64(key, val, "需要非负整数秒")?;
            if seconds != 0 {
                self.fact_refresh.insert(name.into(), seconds);
            }
            return Ok(());
        }
        if let Some(name) = key.strip_prefix("aigit-multi.fact.") {
            validate_plugin_name(name)?;
            if val != Some("off") {
                let val = match val.and_then(|s| s.rsplit_once(':')) {
                    Some((mode, provider)) if mode.contains(':') => {
                        validate_plugin_name(provider)?;
                        self.fact_providers.insert(name.into(), provider.into());
                        Some(mode)
                    }
                    _ => val,
                };
                let capability = crate::facts::Capability::parse(name, val)?;
                self.facts.insert(name.to_string(), capability);
            }
            return Ok(());
        }
        match key {
            "aigit-multi.remote" => {
                self.remote = Some(parse_remote("aigit-multi.remote", val)?);
            }
            "aigit-multi.check" => self.check = crate::facts::provider(key, val)?,
            "aigit-multi.drafts" => {
                self.drafts = crate::facts::provider("aigit-multi.drafts", val)?;
            }
            "aigit-multi.notify" => self.notify = parse_bool("aigit-multi.notify", val)?,
            "aigit-multi.waitcommand" => {
                self.wait_command = Some(
                    val.filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| bad_config("aigit-multi.waitCommand", val, "需要通知命令"))?
                        .to_string(),
                );
            }
            "aigit-multi.paused" => {
                self.paused = parse_bool("aigit-multi.paused", val)?;
            }
            "aigit-multi.versions" => {
                self.versions = parse_bool("aigit-multi.versions", val)?;
            }
            "aigit-multi.pollinterval" => {
                self.poll_interval = parse_u64("aigit-multi.pollInterval", val, "需要非负整数秒")?;
            }
            "aigit-multi.pushinterval" => {
                self.has_explicit_push_interval = true;
                self.push_interval = parse_u64("aigit-multi.pushInterval", val, "需要非负整数秒")?;
            }
            "aigit-multi.idleexit" => {
                self.idle_exit = parse_u64(
                    "aigit-multi.idleExit",
                    val,
                    "需要非负整数秒（0 表示不退出）",
                )?;
            }
            "aigit-multi.keepdays" => {
                self.keep_days = parse_u64(
                    "aigit-multi.keepDays",
                    val,
                    "需要非负整数天（0 表示进了共有主干就不留）",
                )?;
            }
            "aigit-multi.staledays" => {
                self.stale_days = parse_u64(
                    "aigit-multi.staleDays",
                    val,
                    "需要非负整数天（0 表示不标过期）",
                )?;
            }
            "aigit-multi.alarmafter" => {
                self.alarm_after = parse_u64(
                    "aigit-multi.alarmAfter",
                    val,
                    "需要非负整数秒（0 表示不报警）",
                )?;
            }
            "aigit-multi.remotetimeout" => {
                self.remote_timeout = parse_u64(
                    "aigit-multi.remoteTimeout",
                    val,
                    "需要非负整数秒（0 表示不限）",
                )?;
            }
            "aigit.machinename" => {
                self.machine_name = val
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
                    .map(str::to_string);
            }
            _ => {}
        }
        Ok(())
    }

    /// 单条远端 git 命令的超时时间；`0` 表示不限（返回 `None`）。
    pub fn remote_timeout_duration(&self) -> Option<Duration> {
        (self.remote_timeout > 0).then(|| Duration::from_secs(self.remote_timeout))
    }

    /// 要求已配置 `aigit-multi.remote`，否则报 `not_installed`。
    pub fn require_remote(&self) -> Result<&str> {
        self.remote
            .as_deref()
            .ok_or_else(|| Error::new("not_installed", NOT_INSTALLED_REMOTE_MSG))
    }

    /// 本机给人看的名字：先取配置里的 `aigit.machineName`，再退回主机名，再退回机器号前 8 位。
    pub fn effective_machine_name(&self, machine_id: &str) -> String {
        self.machine_name
            .clone()
            .or_else(platform::hostname)
            .unwrap_or_else(|| short_id(machine_id).to_string())
    }
}

pub(crate) fn validate_plugin_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || name.starts_with('-')
    {
        return crate::err("config", format!("无效的多机插件名称 {name}"));
    }
    Ok(())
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
    fn switched_off_and_cleared_values_are_not_errors() {
        let kept = drop_cleared(pairs(&[
            ("aigit-multi.fact.card", Some("v1:both")),
            ("aigit-multi.fact.board", Some("v1:both")),
            ("aigit-multi.check", Some("v1:gate")),
            ("aigit-multi.factrefresh.card", Some("60")),
            ("aigit-multi.fact.card", Some("off")),
            ("aigit-multi.check", Some("")),
            ("aigit-multi.factrefresh.card", Some("")),
        ]));
        let cfg = Config::from_pairs(&kept).unwrap();
        assert_eq!(cfg.facts.keys().collect::<Vec<_>>(), ["board"]);
        assert!(cfg.check.is_none() && cfg.fact_refresh.is_empty());
    }

    #[test]
    fn a_named_fact_can_share_a_local_provider() {
        let key = "aigit-multi.fact.test-jobs";
        let cfg = Config::from_pairs(&pairs(&[(key, Some("v1:both:test"))])).unwrap();
        assert_eq!(cfg.fact_providers["test-jobs"], "test");
        assert_eq!(cfg.facts["test-jobs"], crate::facts::Capability::Both);
        for bad in [
            "v1:both:",
            "v1:both:../other",
            "v2:both:test",
            "v1:bad:test",
        ] {
            assert!(Config::from_pairs(&pairs(&[(key, Some(bad))])).is_err());
        }
    }

    #[test]
    fn before_advance_registration_only_accepts_the_supported_protocol() {
        let key = "aigit-multi.beforeAdvance.example";
        let cfg = Config::from_pairs(&pairs(&[(key, Some("v1"))])).unwrap();
        assert_eq!(cfg.before_advance["example"], Policy::Optional);
        let cfg = Config::from_pairs(&pairs(&[(key, Some("v1:required"))])).unwrap();
        assert_eq!(cfg.before_advance["example"], Policy::Required);
        let error = Config::from_pairs(&pairs(&[(key, Some("v2"))])).unwrap_err();
        assert_eq!(error.code, "protocol");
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
