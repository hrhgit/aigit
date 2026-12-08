//! 配置：都在 git 配置的 `aigit-web.*` 里，都有默认值。

use crate::{Result, err};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::platform::on_path;
use std::ffi::{OsStr, OsString};
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;

/// 默认听的地址：只听本机。
pub const DEFAULT_LISTEN: &str = "127.0.0.1:7171";
/// 默认隔多少秒重看一次没有事件的变化（插件的状态、会话忙闲）。
pub const DEFAULT_REFRESH: u64 = 10;
/// 页面上列最近多少次落地。
pub const DEFAULT_LANDINGS: usize = 15;

#[derive(Debug, Clone)]
pub struct Config {
    /// 听的地址，只能是本机。
    pub listen: SocketAddr,
    /// 没有事件时隔多少秒重看一次；0 不看。
    pub refresh: u64,
    /// 最近的落地列几次。
    pub landings: usize,
    /// 额外的插件搜索目录（多值，默认空），拼在子进程 `PATH` 最前。
    pub path: Vec<PathBuf>,
}

impl Config {
    pub fn load(git: &Git) -> Result<Self> {
        let listen = git.config("aigit-web.listen")?;
        let listen = parse_listen(listen.as_deref().unwrap_or(DEFAULT_LISTEN))?;
        let number = |key: &str, default: u64| -> Result<u64> {
            match git.config(key)? {
                None => Ok(default),
                Some(v) => match v.trim().parse() {
                    Ok(n) => Ok(n),
                    Err(_) => err(
                        "config",
                        format!("{key} 要是一个不小于 0 的整数，现在是 {v}"),
                    ),
                },
            }
        };
        Ok(Self {
            listen,
            refresh: number("aigit-web.refresh", DEFAULT_REFRESH)?,
            landings: number("aigit-web.landings", DEFAULT_LANDINGS as u64)? as usize,
            path: load_paths(git)?,
        })
    }
}

/// 读 `aigit-web.path`（多值，默认空）：额外的插件搜索目录，必须是绝对路径。
pub fn load_paths(git: &Git) -> Result<Vec<PathBuf>> {
    if git.common_dir.as_os_str().is_empty() {
        return Ok(vec![]);
    }
    parse_paths(&git.config_all("aigit-web.path")?)
}

/// 校验并解析 `aigit-web.path` 各条：只认绝对路径（内核查找插件也会忽略相对路径），
/// 同时检查能放进系统 `PATH`。
pub fn parse_paths(raw: &[String]) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::with_capacity(raw.len());
    for item in raw {
        let trimmed = item.trim();
        let path = PathBuf::from(trimmed);
        if trimmed.is_empty() || !path.is_absolute() {
            return err(
                "config",
                format!("aigit-web.path 要写绝对路径，现在是 {item:?}"),
            );
        }
        dirs.push(path);
    }
    if !dirs.is_empty() {
        std::env::join_paths(&dirs).map_err(|e| {
            crate::Error::new(
                "config",
                format!("aigit-web.path 里有不能放进 PATH 的路径：{e}"),
            )
        })?;
    }
    Ok(dirs)
}

/// 读最新 `aigit-web.path` 并拼到当前进程 `PATH` 最前；没配时返回 `Ok(None)`（照旧继承）。
pub fn path_env(git: &Git) -> Result<Option<OsString>> {
    let extra = load_paths(git)?;
    compose_path(&extra, std::env::var_os("PATH").as_deref())
}

/// 把额外的搜索目录拼在 `base`（当前 `PATH`）最前；`extra` 为空返回 `Ok(None)`。
pub fn compose_path(extra: &[PathBuf], base: Option<&OsStr>) -> Result<Option<OsString>> {
    if extra.is_empty() {
        return Ok(None);
    }
    let mut dirs = extra.to_vec();
    if let Some(base) = base {
        dirs.extend(std::env::split_paths(base));
    }
    std::env::join_paths(dirs).map(Some).map_err(|e| {
        crate::Error::new(
            "config",
            format!("aigit-web.path 里有不能放进 PATH 的路径：{e}"),
        )
    })
}

/// 在 `path_env`（或当前进程 `PATH`）里找叫 `name` 的文件。
pub fn find_on_path(name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    match path_env {
        Some(paths) => std::env::split_paths(paths)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file()),
        None => on_path(name),
    }
}

/// 读 `aigit-web.listen`：`地址:端口`，或只写端口。不是本机的地址拒绝：
/// 开到网络上要令牌，这一版不做（见 `docs/plus/web.md`）。
pub fn parse_listen(text: &str) -> Result<SocketAddr> {
    let text = text.trim();
    let full = match text.parse::<u16>() {
        Ok(port) => format!("127.0.0.1:{port}"),
        Err(_) => text.to_string(),
    };
    let addr = full
        .to_socket_addrs()
        .ok()
        .and_then(|mut addrs| addrs.next());
    let Some(addr) = addr else {
        return err(
            "config",
            format!("aigit-web.listen 要写成 地址:端口，现在是 {text}"),
        );
    };
    if !addr.ip().is_loopback() {
        return err(
            "not_local",
            format!(
                "aigit-web.listen 只能是本机的地址（比如 127.0.0.1:7171），现在是 {text}；别的机器上看用 ssh -L 转发"
            ),
        );
    }
    Ok(addr)
}

#[cfg(test)]
mod tests {
    use super::{compose_path, parse_listen, parse_paths};
    use std::path::PathBuf;

    #[test]
    fn listen_takes_loopback_and_bare_port_and_refuses_others() {
        assert_eq!(parse_listen("8080").unwrap().to_string(), "127.0.0.1:8080");
        assert_eq!(
            parse_listen("127.0.0.1:0").unwrap().to_string(),
            "127.0.0.1:0"
        );
        assert_eq!(parse_listen("[::1]:9").unwrap().to_string(), "[::1]:9");
        assert_eq!(parse_listen("0.0.0.0:80").unwrap_err().code, "not_local");
        assert_eq!(parse_listen("10.1.2.3:80").unwrap_err().code, "not_local");
        assert_eq!(parse_listen("nonsense").unwrap_err().code, "config");
    }

    #[test]
    fn paths_require_absolute_and_prepend_to_base_path() {
        assert_eq!(parse_paths(&[]).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(parse_paths(&["".into()]).unwrap_err().code, "config");
        assert_eq!(parse_paths(&["./bin".into()]).unwrap_err().code, "config");
        assert_eq!(parse_paths(&["rel/bin".into()]).unwrap_err().code, "config");

        let root = std::env::temp_dir();
        let a = root.join("aigit-web-path-a");
        let b = root.join("aigit-web-path-b");
        let base = root.join("aigit-web-path-base");
        let parsed = parse_paths(&[
            a.to_string_lossy().into_owned(),
            format!(" {} ", b.to_string_lossy()),
        ])
        .unwrap();
        assert_eq!(parsed, vec![a.clone(), b.clone()]);

        let base_env = std::env::join_paths([&base]).unwrap();
        assert_eq!(compose_path(&[], Some(&base_env)).unwrap(), None);
        let joined = compose_path(&parsed, Some(&base_env)).unwrap().unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(parts, vec![a, b, base]);
    }
}
