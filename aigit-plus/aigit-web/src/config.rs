//! 配置：都在 git 配置的 `aigit-web.*` 里，都有默认值。

use crate::{Result, err};
use aigit_plugin_kit::git::Git;
use std::net::{SocketAddr, ToSocketAddrs};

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
        })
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
    use super::parse_listen;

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
}
