//! 配置：都在 git 配置的 `aigit-upstream.*` 里，都有默认值。

use crate::Result;
use aigit_plugin_kit::git::Git;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 本机服务和一次性同步用的配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// `aigit-upstream.remote`：git 远端的名字。不写就不同步。
    pub remote: Option<String>,
    /// `aigit-upstream.interval`：本机有事后攒几秒一起送，默认 1。
    pub interval: Duration,
    /// `aigit-upstream.ssh`：照 `GIT_SSH_COMMAND`，默认 `ssh`。
    pub ssh: String,
    /// `aigit-upstream.alarmAfter`：连不上超过这么多秒记一条警报，默认 300。
    pub alarm_after: Duration,
}

impl Config {
    pub fn load(git: &Git) -> Result<Self> {
        let secs = |key: &str, default: f64| -> Result<Duration> {
            let set = git.config(key)?;
            let v = match set {
                Some(text) => text.trim().parse::<f64>().ok().filter(|v| *v >= 0.0),
                None => Some(default),
            };
            match v {
                Some(v) => Ok(Duration::from_secs_f64(v)),
                None => crate::err("config", format!("{key} 要写一个不小于 0 的秒数")),
            }
        };
        let remote = git.config("aigit-upstream.remote")?;
        Ok(Self {
            remote: remote.filter(|r| !r.trim().is_empty()),
            interval: secs("aigit-upstream.interval", 1.0)?,
            ssh: git
                .config("aigit-upstream.ssh")?
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "ssh".to_string()),
            alarm_after: secs("aigit-upstream.alarmAfter", 300.0)?,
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

/// 远端 `name` 的地址（`remote.<name>.url`）。
pub fn remote_where(git: &Git, name: &str) -> Result<Where> {
    let key = format!("remote.{name}.url");
    let Some(url) = git.config(&key)? else {
        return crate::err(
            "no_remote",
            format!("aigit-upstream.remote 写的远端 {name} 没有地址（{key}）"),
        );
    };
    parse_url(&url, &git.common_dir)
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
    fn quoting_survives_quotes() {
        assert_eq!(sq("a b"), "'a b'");
        assert_eq!(sq("it's"), "'it'\\''s'");
    }
}
