//! 配置：一次 `git config --null --get-regexp` 读出全部相关配置（含按 git 规则解析
//! `aigit.landHere`），解析成单一结构往下传。

use crate::install::LAND_HERE_KEY;
use crate::role::{RoleInput, RoleReport};
use crate::{NAME, Result};
use aigit_plugin_kit::git::Git;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 一次 `git config --null --get-regexp` 匹配插件所需的全部键：
/// `aigit-upstream.*`、`aigit.{landHere,landingsFrom,preLand,onEvent,status,main}` 与全部 `remote.<名>.url`。
const CONFIG_REGEXP: &str = r"^(aigit-upstream\.|aigit\.(landhere|landingsfrom|preland|onevent|status|main)$|remote\..+\.url$)";

/// 单个仓库的一次完整配置快照（含角色判定与冲突/警告）。
#[derive(Debug, Clone)]
pub struct Config {
    /// `aigit-upstream.role` 的原始配置值（去首尾空白，空串视为未配）。
    pub role_raw: Option<String>,
    /// `aigit-upstream.remote`：git 远端的名字。不写就不同步。
    pub remote: Option<String>,
    /// `aigit-upstream.remoteAuto`：若是 `install` 自动选并写入的远端，记该远端名（兼容旧 `"true"`）。
    pub remote_auto: Option<String>,
    /// `aigit-upstream.interval`：本机有事后攒几秒一起送，默认 1。
    interval: std::result::Result<Duration, String>,
    /// `aigit-upstream.ssh`：显式配置的 ssh 命令（`None` 表示未配，`Some("ssh")` 表示显式配成 `ssh`）。
    /// 实际执行命令统一走 [`Self::ssh_command`]：配置 > `GIT_SSH_COMMAND` > `"ssh"`。
    pub ssh: Option<String>,
    /// `aigit-upstream.alarmAfter`：连不上/未同步/信箱滞留超过这么多秒记警报，默认 300。
    alarm_after: std::result::Result<Duration, String>,
    /// `aigit.landHere` 是否在任意配置层显式设置过。
    pub land_here_set: bool,
    /// `aigit.landHere` 的生效布尔值（走 `kit::Git::config_bool`，默认 `true`）。
    pub lands_here: bool,
    /// `aigit.landingsFrom` 是否在任意配置层显式设置过。
    pub landings_from_set: bool,
    /// `aigit.landingsFrom` 的生效值（去首尾空白，空串视为 `None`）。
    pub landings_from: Option<String>,
    /// `aigit.preLand` 是否登记了 `upstream`。
    pub has_pre_land: bool,
    /// `aigit.onEvent` 是否登记了 `upstream`。
    pub has_on_event: bool,
    /// `aigit.status` 是否登记了 `upstream`。
    pub has_status: bool,
    /// `aigit.main` 分支名（默认 `"main"`）。
    pub main_branch: String,
    /// 所有 `remote.<name>.url`（同名取最后一个值）。
    pub remotes: BTreeMap<String, String>,
    /// 基于本次配置快照计算的角色、冲突与警告。
    pub role: RoleReport,
    /// 数据目录（用于 `with_remote` 重算角色）。
    data_dir: PathBuf,
}

impl Config {
    /// 一次读完插件所需的全部配置并解析角色（始终只起 1 个 `git config` 进程）。
    pub fn load(git: &Git) -> Result<Self> {
        let entries = git.config_regexp_opt(CONFIG_REGEXP)?;
        let mut role_raw = None;
        let mut remote = None;
        let mut remote_auto = None;
        let mut interval_raw = None;
        let mut ssh = None;
        let mut alarm_after_raw = None;
        let mut land_here_raw: Option<Option<String>> = None;
        let mut landings_from_set = false;
        let mut landings_from = None;
        let mut has_pre_land = false;
        let mut has_on_event = false;
        let mut has_status = false;
        let mut main_branch = None;
        let mut remotes = BTreeMap::new();

        for (key, val_opt) in entries {
            let val_ref = val_opt.as_deref().unwrap_or("");
            match key.as_str() {
                "aigit-upstream.role" => role_raw = non_empty(val_ref),
                "aigit-upstream.remote" => remote = non_empty(val_ref),
                "aigit-upstream.remoteauto" => remote_auto = non_empty(val_ref),
                "aigit-upstream.interval" => interval_raw = Some(val_ref.to_string()),
                "aigit-upstream.ssh" => ssh = non_empty(val_ref),
                "aigit-upstream.alarmafter" => alarm_after_raw = Some(val_ref.to_string()),
                "aigit.landhere" => land_here_raw = Some(val_opt),
                "aigit.landingsfrom" => {
                    landings_from_set = true;
                    landings_from = non_empty(val_ref);
                }
                "aigit.preland" if val_ref.trim() == NAME => has_pre_land = true,
                "aigit.onevent" if val_ref.trim() == NAME => has_on_event = true,
                "aigit.status" if val_ref.trim() == NAME => has_status = true,
                "aigit.main" => main_branch = non_empty(val_ref),
                other => {
                    if let Some(name) = other
                        .strip_prefix("remote.")
                        .and_then(|s| s.strip_suffix(".url"))
                        && !name.is_empty()
                    {
                        remotes.insert(name.to_string(), val_ref.to_string());
                    }
                }
            }
        }

        let land_here_set = land_here_raw.is_some();
        let lands_here = match land_here_raw {
            Some(raw) => aigit_plugin_kit::git::parse_bool(LAND_HERE_KEY, raw.as_deref())?,
            None => true,
        };
        let interval = parse_duration_secs("aigit-upstream.interval", interval_raw.as_deref(), 1.0);
        let alarm_after = parse_duration_secs(
            "aigit-upstream.alarmAfter",
            alarm_after_raw.as_deref(),
            300.0,
        );
        let role = crate::role::resolve(RoleInput {
            configured: role_raw.as_deref(),
            remote: remote.as_deref(),
            lands_here_disabled: !lands_here,
            has_pre_land,
            has_on_event,
            has_status,
            data_dir: &git.data_dir,
        });

        Ok(Self {
            role_raw,
            remote,
            remote_auto,
            interval,
            ssh,
            alarm_after,
            land_here_set,
            lands_here,
            landings_from_set,
            landings_from,
            has_pre_land,
            has_on_event,
            has_status,
            main_branch: main_branch.unwrap_or_else(|| "main".to_string()),
            remotes,
            role,
            data_dir: git.data_dir.clone(),
        })
    }

    /// 远端的名字；没配时报错 `no_remote`。
    pub fn remote(&self) -> Result<&str> {
        match &self.remote {
            Some(r) => Ok(r),
            None => crate::err(
                "no_remote",
                "没有配 aigit-upstream.remote（一个 git 远端的名字），不同步",
            ),
        }
    }

    /// 当前所配远端的地址（来自本次快照的 `remote.<name>.url`，不再起 `git config`）。
    pub fn remote_url(&self) -> Option<&str> {
        self.remote
            .as_deref()
            .and_then(|name| self.remotes.get(name))
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
    }

    /// 解析当前远端的地址（本机路径或 ssh），不再起 `git config`。
    pub fn remote_where(&self, git: &Git) -> Result<Where> {
        let name = self.remote()?;
        let Some(url) = self.remotes.get(name).filter(|s| !s.trim().is_empty()) else {
            return crate::err(
                "no_remote",
                format!("aigit-upstream.remote 写的远端 {name} 没有地址（remote.{name}.url）"),
            );
        };
        parse_url(url, &git.common_dir)
    }

    /// `aigit-upstream.interval`（非法时报 `config` 错）。
    pub fn interval(&self) -> Result<Duration> {
        self.interval
            .clone()
            .map_err(|msg| crate::Error::new("config", msg))
    }

    /// `aigit-upstream.alarmAfter`（非法时报 `config` 错，全程保持 `Duration` 不截成整数）。
    pub fn alarm_after(&self) -> Result<Duration> {
        self.alarm_after
            .clone()
            .map_err(|msg| crate::Error::new("config", msg))
    }

    /// 一次校验定时参数（`interval` 与 `alarmAfter`）。
    pub fn validate_timing(&self) -> Result<()> {
        let _ = self.interval()?;
        let _ = self.alarm_after()?;
        Ok(())
    }

    /// 当前 `aigit-upstream.remote` 是否是由 `install` 自动选并写入的。
    pub fn remote_is_auto(&self) -> bool {
        let Some(cur) = self.remote.as_deref() else {
            return false;
        };
        let Some(auto) = self.remote_auto.as_deref() else {
            return false;
        };
        auto == cur || auto.eq_ignore_ascii_case("true")
    }

    /// 构造把 `remote` 暂定为 `name` 的配置副本并重算角色（供 `install` 写盘前探测连通性）。
    pub(crate) fn with_remote(&self, name: &str) -> Self {
        let mut copy = self.clone();
        copy.remote = Some(name.to_string());
        copy.role = crate::role::resolve(RoleInput {
            configured: copy.role_raw.as_deref(),
            remote: copy.remote.as_deref(),
            lands_here_disabled: !copy.lands_here,
            has_pre_land: copy.has_pre_land,
            has_on_event: copy.has_on_event,
            has_status: copy.has_status,
            data_dir: &copy.data_dir,
        });
        copy
    }

    /// 统一决定生效的 ssh 命令（控制通道、`PipeLink` 推拉与 `install` 分叉拉取三处共用）：
    /// 配置 `aigit-upstream.ssh` > 环境变量 `GIT_SSH_COMMAND` > `"ssh"`。
    pub fn ssh_command(&self) -> String {
        let env_val = std::env::var("GIT_SSH_COMMAND").ok();
        resolve_ssh_command(self.ssh.as_deref(), env_val.as_deref())
    }

    /// 连接参数（`remote` / `remote.<name>.url` / `ssh`）相对上次快照是否变化，决定守护是否重连。
    pub fn connection_changed(&self, other: &Self) -> bool {
        self.remote != other.remote
            || self.remote_url() != other.remote_url()
            || self.ssh != other.ssh
    }
}

/// 唯一决定 ssh 命令的函数：配置了 `aigit-upstream.ssh` 用配置；未配但环境有非空
/// `GIT_SSH_COMMAND` 用环境；都没有则用 `"ssh"`。
pub fn resolve_ssh_command(configured: Option<&str>, env_git_ssh: Option<&str>) -> String {
    if let Some(cmd) = configured.and_then(non_empty) {
        return cmd;
    }
    if let Some(cmd) = env_git_ssh.and_then(non_empty) {
        return cmd;
    }
    "ssh".to_string()
}

/// 统一时长阈值比较：全程以 `Duration` 比较，小数秒（如 `0.5`）不会截断成 `0` 误触发立即报警。
pub fn alarm_elapsed(waited_secs: i64, alarm_after: Duration) -> bool {
    Duration::from_secs(waited_secs.max(0) as u64) >= alarm_after
}

fn non_empty(val: &str) -> Option<String> {
    let trimmed = val.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn parse_duration_secs(
    key: &str,
    raw: Option<&str>,
    default: f64,
) -> std::result::Result<Duration, String> {
    let Some(text) = raw else {
        return Ok(Duration::from_secs_f64(default));
    };
    let parsed = text
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0);
    match parsed {
        Some(v) => Duration::try_from_secs_f64(v)
            .map_err(|_| format!("{key} 要写一个不小于 0 的有限秒数：{text}")),
        None => Err(format!("{key} 要写一个不小于 0 的有限秒数：{text}")),
    }
}

/// 远端的地址分成两种：本机的路径，或者经 ssh 去的主机和路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Where {
    Local(PathBuf),
    Ssh {
        host: String,
        port: Option<String>,
        path: String,
    },
}

/// 照 git 的规矩认地址：`ssh://[用户@]主机[:端口]/路径`、`[用户@]主机:路径`
/// 是 ssh；`file://路径` 和别的是本机路径（相对路径从 `base` 算）。
pub fn parse_url(url: &str, base: &Path) -> Result<Where> {
    if let Some(rest) = url.strip_prefix("ssh://") {
        let (auth, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => return crate::err("config", format!("认不出远端地址 {url}：没有路径")),
        };
        let (host, port) = match auth.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
                (h.to_string(), Some(p.to_string()))
            }
            _ => (auth.to_string(), None),
        };
        // `ssh://host/~/x` 和 git 一样当成家目录下的路径。
        let path = path
            .strip_prefix("/~")
            .map_or(path.to_string(), |p| format!("~{p}"));
        return Ok(Where::Ssh { host, port, path });
    }
    if let Some(path) = url.strip_prefix("file://") {
        return Ok(Where::Local(PathBuf::from(path)));
    }
    if url.contains("://") {
        return crate::err("config", format!("这一版只认 ssh 和本机路径的远端：{url}"));
    }
    // scp 的写法：第一个 `:` 在第一个 `/` 前面，且不是 Windows 的盘符。
    if let Some(colon) = url.find(':') {
        let slash = url.find('/').unwrap_or(usize::MAX);
        let drive = colon == 1 && url.as_bytes()[0].is_ascii_alphabetic();
        if colon < slash && !drive {
            let (host, path) = (&url[..colon], &url[colon + 1..]);
            return Ok(Where::Ssh {
                host: host.to_string(),
                port: None,
                path: path.to_string(),
            });
        }
    }
    let path = Path::new(url);
    Ok(Where::Local(if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }))
}

/// 给远端 shell 的一个参数加上单引号，照 git 叫 `git-receive-pack '<路径>'` 的写法。
pub fn sq(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_read_as_git_reads_them() {
        let base = Path::new("/r/.git");
        let ssh = |host: &str, port: Option<&str>, path: &str| Where::Ssh {
            host: host.into(),
            port: port.map(Into::into),
            path: path.into(),
        };
        let cases = [
            (
                "ssh://me@h:2222/srv/x.git",
                ssh("me@h", Some("2222"), "/srv/x.git"),
            ),
            ("ssh://h/~/x.git", ssh("h", None, "~/x.git")),
            ("me@h:srv/x.git", ssh("me@h", None, "srv/x.git")),
            ("/srv/x.git", Where::Local("/srv/x.git".into())),
            ("file:///srv/x.git", Where::Local("/srv/x.git".into())),
            ("../x.git", Where::Local("/r/.git/../x.git".into())),
            ("./a:b", Where::Local("/r/.git/./a:b".into())),
        ];
        for (url, want) in cases {
            assert_eq!(parse_url(url, base).unwrap(), want, "{url}");
        }
        assert!(parse_url("https://h/x.git", base).is_err());
    }

    #[test]
    fn duration_parsing_rejects_non_finite_and_negative_and_keeps_fractions() {
        for bad in [
            "-1", "-0.1", "abc", "", "inf", "+inf", "-inf", "NaN", "1e30",
        ] {
            assert!(
                parse_duration_secs("aigit-upstream.alarmAfter", Some(bad), 300.0).is_err(),
                "{bad:?} should be rejected"
            );
        }
        assert_eq!(
            parse_duration_secs("aigit-upstream.alarmAfter", None, 300.0).unwrap(),
            Duration::from_secs(300)
        );
        let half = parse_duration_secs("aigit-upstream.alarmAfter", Some("0.5"), 300.0).unwrap();
        assert_eq!(half, Duration::from_millis(500));
        assert!(!alarm_elapsed(0, half));
        assert!(alarm_elapsed(1, half));
        assert!(alarm_elapsed(0, Duration::ZERO));
    }

    #[test]
    fn quoting_survives_quotes() {
        assert_eq!(sq("a b"), "'a b'");
        assert_eq!(sq("it's"), "'it'\\''s'");
    }

    #[test]
    fn with_remote_recomputes_role_and_conflicts() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-with-remote-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let out = aigit_plugin_kit::git::output(
            aigit_plugin_kit::git::command(&root).args(["init", "-q"]),
            None,
        )
        .unwrap();
        assert_eq!(out.code, 0);
        let git = Git::discover(&root, false).unwrap();

        let standalone = Config::load(&git).unwrap();
        assert_eq!(standalone.role.role, crate::role::Role::Standalone);
        let as_client = standalone.with_remote("origin");
        assert_eq!(
            as_client.role.role,
            crate::role::Role::Client,
            "with_remote 换了 remote 后应重算角色为 Client"
        );
        assert_eq!(as_client.role.remote.as_deref(), Some("origin"));

        let out = git
            .run(&["config", "--local", "aigit-upstream.role", "server"])
            .unwrap();
        assert_eq!(out.code, 0);
        let srv = Config::load(&git).unwrap();
        assert_eq!(srv.role.role, crate::role::Role::Server);
        assert!(srv.role.fatal_conflict.is_none());
        let srv_with_remote = srv.with_remote("origin");
        assert!(
            srv_with_remote.role.fatal_conflict.is_some(),
            "server 配置经 with_remote 设上 remote 后应重算出 fatal_conflict"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_ssh_command_precedence_and_unset_vs_explicit_ssh() {
        assert_eq!(resolve_ssh_command(None, None), "ssh");
        assert_eq!(resolve_ssh_command(Some("  "), Some("")), "ssh");
        assert_eq!(resolve_ssh_command(None, Some("ssh -i /k")), "ssh -i /k");
        assert_eq!(resolve_ssh_command(Some("ssh"), Some("ssh -i /k")), "ssh");
        assert_eq!(
            resolve_ssh_command(Some("custom -p 2222"), Some("ssh -i /k")),
            "custom -p 2222"
        );

        let root = std::env::temp_dir().join(format!(
            "aigit-up-ssh-opt-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let out = aigit_plugin_kit::git::output(
            aigit_plugin_kit::git::command(&root).args(["init", "-q"]),
            None,
        )
        .unwrap();
        assert_eq!(out.code, 0);
        let git = Git::discover(&root, false).unwrap();

        let unset = Config::load(&git).unwrap();
        assert_eq!(unset.ssh, None, "未配 aigit-upstream.ssh 时应为 None");
        git.run(&["config", "--local", "aigit-upstream.ssh", "ssh"])
            .unwrap();
        let explicit = Config::load(&git).unwrap();
        assert_eq!(
            explicit.ssh.as_deref(),
            Some("ssh"),
            "显式配成 ssh 时应与未配区分"
        );
        assert!(unset.connection_changed(&explicit));
        let _ = std::fs::remove_dir_all(&root);
    }
}
