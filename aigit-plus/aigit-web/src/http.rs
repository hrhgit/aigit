//! 一个够用的 HTTP/1.1：读请求、写回答，和一个给命令行用的小客户端。
//!
//! 只服务本机，请求都很小：请求头最多 16 KB，请求体最多 64 KB，每个连接答完一个请求就关
//! （推送的连接除外，见 `hub`）。

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;

#[derive(Debug, Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// 一个请求头的值（名字不分大小写）。
    pub fn header(&self, name: &str) -> Option<&str> {
        let found = self
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name));
        found.map(|(_, v)| v.as_str())
    }

    /// 网址里 `?` 后面的一项。
    pub fn param(&self, name: &str) -> Option<&str> {
        let found = self.query.iter().find(|(k, _)| k == name);
        found.map(|(_, v)| v.as_str())
    }
}

fn bad(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.to_string())
}

/// 读一个请求。对方没发就关了是 `None`。
pub fn read_request(stream: &TcpStream) -> io::Result<Option<Request>> {
    let mut reader = BufReader::new(stream.take((MAX_HEAD + MAX_BODY) as u64));
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Err(bad("请求行不对"));
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut req = Request {
        method: method.to_string(),
        path: path.to_string(),
        query: parse_query(query),
        ..Request::default()
    };
    let mut head = line.len();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        head += n;
        if head > MAX_HEAD {
            return Err(bad("请求头太长"));
        }
        let text = line.trim_end();
        if n == 0 || text.is_empty() {
            break;
        }
        if let Some((k, v)) = text.split_once(':') {
            req.headers
                .push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let len: usize = req
        .header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        return Err(bad("请求体太长"));
    }
    req.body = vec![0; len];
    reader.read_exact(&mut req.body)?;
    Ok(Some(req))
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    let pairs = query.split('&').filter(|p| !p.is_empty());
    let pair = |p: &str| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        (unescape(k), unescape(v))
    };
    pairs.map(pair).collect()
}

/// `%xx` 和 `+` 还原成原来的字。
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| (b as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        out.push((hi * 16 + lo) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 请求的 `Host` 是不是本机的名字。别的名字一律拒绝，防别的网站借浏览器来读（DNS 重绑定）。
/// 端口不看：用 `ssh -L` 转发时浏览器里的端口和服务听的不一样。
pub fn local_host(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    let (name, port) = match host.strip_prefix('[') {
        Some(rest) => {
            let Some((addr, tail)) = rest.split_once(']') else {
                return false;
            };
            let port = match tail {
                "" => None,
                t => match t.strip_prefix(':') {
                    Some(p) => Some(p),
                    None => return false,
                },
            };
            (addr, port)
        }
        None => match host.split_once(':') {
            Some((n, p)) => (n, Some(p)),
            None => (host, None),
        },
    };
    if let Some(port) = port
        && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

/// 不让别的网页把这个页面嵌进去、骗人点上面的按钮。
pub const NO_FRAMES: &str =
    "X-Frame-Options: DENY\r\nContent-Security-Policy: frame-ancestors 'none'\r\n";

/// 写一个完整的回答，写完连接就不用了。
pub fn respond(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{NO_FRAMES}Connection: close\r\n\r\n",
        reason(status),
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// 给命令行用：向 `addr` 发一个请求，给出状态码和回答的正文。
pub fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    timeout: Duration,
) -> io::Result<(u16, String)> {
    send(addr, method, path, headers, b"", timeout)
}

/// 和 `call` 一样，带一个请求体。`Host` 是 `127.0.0.1`。
pub fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
) -> io::Result<(u16, String)> {
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    let mut text = String::new();
    stream.read_to_string(&mut text)?;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| bad("回答的状态行不对"))?;
    Ok((status, body.to_string()))
}

#[cfg(test)]
mod tests {
    use super::{local_host, parse_query, unescape};

    #[test]
    fn host_must_be_a_local_name() {
        assert!(local_host(Some("127.0.0.1:7171")));
        assert!(local_host(Some("localhost:9000")));
        assert!(local_host(Some("LOCALHOST")));
        assert!(local_host(Some("[::1]:7171")));
        assert!(!local_host(Some("evil.example:7171")));
        assert!(!local_host(Some("127.0.0.1.evil.example")));
        assert!(!local_host(None));
    }

    #[test]
    fn query_is_split_and_unescaped() {
        let q = parse_query("since=12&x=a%20b+c&flag");
        assert_eq!(q[0], ("since".into(), "12".into()));
        assert_eq!(q[1], ("x".into(), "a b c".into()));
        assert_eq!(q[2], ("flag".into(), "".into()));
        assert_eq!(unescape("100%"), "100%");
        assert_eq!(unescape("%e4%b8%ad"), "中");
    }
}
