//! 和服务器之间的那条连接：可以替换的接口。
//!
//! 线上一行一个 JSON。往上是请求 `{"call":<号>,"op":…}`，往下是回答
//! `{"re":<号>,…}` 和服务器主动推的 `{"push":…}`。git 对象（版本提交、主干）
//! 不走这条线，走 git 自己的推送和拉取，也放在这个接口里，好让假网络一起断。

use serde_json::Value;

/// 连接出了什么事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkError {
    /// 线断了（或者从来没连上），要重连。
    Down(String),
    /// 等不到回答。请求可能到了、也可能没到：重发要带同一个请求号。
    Timeout,
    /// 对端返回了非 JSON 行、非 JSON 对象或 `re` 不匹配的错误帧。
    Protocol(String),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkError::Down(why) => write!(f, "和服务器的连接断了：{why}"),
            LinkError::Timeout => write!(f, "等服务器的回答超时"),
            LinkError::Protocol(why) => write!(f, "服务器协议错误：{why}"),
        }
    }
}

impl From<LinkError> for crate::Error {
    fn from(e: LinkError) -> Self {
        match e {
            LinkError::Protocol(_) => crate::Error::new("protocol", e.to_string()),
            LinkError::Down(_) | LinkError::Timeout => crate::Error::new("offline", e.to_string()),
        }
    }
}

pub type LinkResult<T> = std::result::Result<T, LinkError>;

/// 到服务器的一条连接。
pub trait Link {
    /// 送一个请求，等它的回答（回答里的 `re` 已经去掉）。
    fn call(&mut self, req: Value) -> LinkResult<Value>;

    /// 服务器推下来、还没取走的东西。
    fn pushes(&mut self) -> Vec<Value>;

    /// 把本机仓库里的提交推到服务器上：`refspecs` 照 `git push` 写。
    fn push(&mut self, refspecs: &[String]) -> LinkResult<()>;

    /// 从服务器拉：`refspecs` 照 `git fetch` 写。
    fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()>;

    /// 测试用故障点：模拟在非 RPC 窗口（如取信后执行前、执行后落盘前）进程被杀。
    /// 真实连接默认不做任何事。
    fn fault(&mut self, _at: &str) -> LinkResult<()> {
        Ok(())
    }
}

/// 请求的回答是不是 `{"ok":true,…}`；不是的话给出错误码和那句话。
pub fn answer(v: &Value) -> std::result::Result<&Value, (String, String)> {
    if v["ok"] == Value::Bool(true) {
        return Ok(v);
    }
    let code = v["error"].as_str().unwrap_or("server").to_string();
    let msg = v["message"].as_str().unwrap_or("").to_string();
    Err((code, msg))
}
