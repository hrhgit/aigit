//! 能动手的接口防别的网页借浏览器来发请求（CSRF、DNS 重绑定、把页面嵌进别的网页骗人点）。
//!
//! 只看的接口只查 `Host`（见 `http::local_host`）。能动手的接口（`POST /api/do`）在做任何事
//! 之前一条条查，哪条不对都拒绝、什么也不做：
//!
//! 1. `Host` 是本机的名字（DNS 重绑定来的请求 `Host` 是别人的域名）。
//! 2. `Origin` 必须有，而且就是 `http://` 加上这个 `Host`：浏览器发 POST 一定带 `Origin`，
//!    别的网站发来的是它自己的来源。用 `ssh -L` 转发时两边一起变，照样对得上。
//! 3. 浏览器带了 `Sec-Fetch-Site` 的，要是 `same-origin`。
//! 4. `Content-Type` 是 `application/json`，并且带着口令头 `X-Aigit-Web-Token`：两样都让别的
//!    网站的请求先要“预检”，服务不答应预检，浏览器就不发。
//! 5. 口令对得上：服务每次起来时新生成一个，写在 `server.json` 里，放进发给页面的 HTML。
//!    别的网站读不到这个页面（同源策略，`Host` 不对也不给），也就拿不到口令。

use crate::http::{self, Request};

/// 口令放在哪个请求头里。
pub const TOKEN_HEADER: &str = "x-aigit-web-token";

/// 仅需口令保护的本机管理接口（`POST /api/poke`、`POST /api/stop`）：
/// 查本机 `Host`、若带浏览器来源头则必须同源，并用常量时间核对 `X-Aigit-Web-Token`。
pub fn check_token(req: &Request, token: &str) -> Result<(), (&'static str, String)> {
    let host = req.header("host");
    if !http::local_host(host) {
        return Err(("host", "只答本机的名字（127.0.0.1、localhost）".into()));
    }
    let host = host.unwrap_or_default();
    if let Some(origin) = req.header("origin")
        && !origin.eq_ignore_ascii_case(&format!("http://{host}"))
    {
        let text = format!("来源 {origin} 不是这个服务（http://{host}）的页面");
        return Err(("origin", text));
    }
    if let Some(site) = req.header("sec-fetch-site")
        && !site.eq_ignore_ascii_case("same-origin")
    {
        return Err((
            "origin",
            format!("浏览器说这个请求来自 {site}，不是同一个页面"),
        ));
    }
    match req.header(TOKEN_HEADER) {
        Some(given) if same(given.as_bytes(), token.as_bytes()) => Ok(()),
        Some(_) => Err(("token", "口令不对：服务重启过就重新打开页面".into())),
        None => Err(("token", "没有口令（X-Aigit-Web-Token）".into())),
    }
}

/// 一个能动手的请求放不放行：放行是 `Ok`，不放行给出错误码和原因。
pub fn check_action(req: &Request, token: &str) -> Result<(), (&'static str, String)> {
    let host = req.header("host");
    if !http::local_host(host) {
        return Err(("host", "只答本机的名字（127.0.0.1、localhost）".into()));
    }
    let host = host.unwrap_or_default();
    let Some(origin) = req.header("origin") else {
        return Err(("origin", "没有 Origin：动手要从总览的页面上发".into()));
    };
    if !origin.eq_ignore_ascii_case(&format!("http://{host}")) {
        let text = format!("来源 {origin} 不是这个服务（http://{host}）的页面");
        return Err(("origin", text));
    }
    if let Some(site) = req.header("sec-fetch-site")
        && !site.eq_ignore_ascii_case("same-origin")
    {
        return Err((
            "origin",
            format!("浏览器说这个请求来自 {site}，不是同一个页面"),
        ));
    }
    let json = req.header("content-type").is_some_and(|t| {
        let t = t.split(';').next().unwrap_or("").trim();
        t.eq_ignore_ascii_case("application/json")
    });
    if !json {
        return Err(("content_type", "请求体要是 application/json".into()));
    }
    match req.header(TOKEN_HEADER) {
        Some(given) if same(given.as_bytes(), token.as_bytes()) => Ok(()),
        Some(_) => Err(("token", "口令不对：服务重启过就重新打开页面".into())),
        None => Err(("token", "没有口令（X-Aigit-Web-Token）".into())),
    }
}

/// 比较口令，花的时间不随第几个字不同而变。
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 一个新口令：操作系统给的 128 位随机数，写成 32 个十六进制字。
pub fn new_token() -> std::io::Result<String> {
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf).map_err(std::io::Error::other)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::{check_action, new_token};
    use crate::http::Request;

    fn req(headers: &[(&str, &str)]) -> Request {
        Request {
            method: "POST".into(),
            path: "/api/do".into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Request::default()
        }
    }

    const GOOD: [(&str, &str); 4] = [
        ("Host", "127.0.0.1:7171"),
        ("Origin", "http://127.0.0.1:7171"),
        ("Content-Type", "application/json"),
        ("X-Aigit-Web-Token", "abc"),
    ];

    fn with(change: (&str, &str)) -> Request {
        let mut h: Vec<(&str, &str)> = GOOD
            .iter()
            .copied()
            .filter(|(k, _)| *k != change.0)
            .collect();
        if !change.1.is_empty() {
            h.push(change);
        }
        req(&h)
    }

    fn code(r: &Request) -> &'static str {
        check_action(r, "abc").err().map_or("ok", |(c, _)| c)
    }

    #[test]
    fn only_the_page_itself_with_the_token_may_act() {
        assert_eq!(code(&req(&GOOD)), "ok");
        assert_eq!(code(&with(("Host", "evil.example:7171"))), "host");
        assert_eq!(code(&with(("Origin", ""))), "origin");
        assert_eq!(code(&with(("Origin", "http://evil.example"))), "origin");
        assert_eq!(code(&with(("Origin", "http://127.0.0.1:9999"))), "origin");
        assert_eq!(code(&with(("Origin", "null"))), "origin");
        assert_eq!(code(&with(("Content-Type", "text/plain"))), "content_type");
        assert_eq!(code(&with(("X-Aigit-Web-Token", ""))), "token");
        assert_eq!(code(&with(("X-Aigit-Web-Token", "abd"))), "token");
        assert_eq!(code(&with(("X-Aigit-Web-Token", "ab"))), "token");
        let mut h = GOOD.to_vec();
        h.push(("Sec-Fetch-Site", "cross-site"));
        assert_eq!(code(&req(&h)), "origin");
        h.pop();
        h.push(("Sec-Fetch-Site", "same-origin"));
        assert_eq!(code(&req(&h)), "ok");
        // ssh -L 转发：浏览器里的端口和服务听的不一样，Host 和 Origin 一起变。
        let fwd = with(("Host", "localhost:9000"));
        let mut h = fwd.headers.clone();
        h.retain(|(k, _)| k != "Origin");
        h.push(("Origin".into(), "http://localhost:9000".into()));
        let fwd = Request { headers: h, ..fwd };
        assert_eq!(code(&fwd), "ok");
    }

    #[test]
    fn tokens_are_random_and_long() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn token_guard_blocks_cross_origin_and_missing_token() {
        use super::check_token;
        let cli = req(&[("Host", "127.0.0.1:7171"), ("X-Aigit-Web-Token", "abc")]);
        assert!(check_token(&cli, "abc").is_ok());
        let no_tok = req(&[("Host", "127.0.0.1:7171")]);
        assert_eq!(check_token(&no_tok, "abc").unwrap_err().0, "token");
        let cross_origin = req(&[
            ("Host", "127.0.0.1:7171"),
            ("Origin", "http://evil.example"),
            ("X-Aigit-Web-Token", "abc"),
        ]);
        assert_eq!(check_token(&cross_origin, "abc").unwrap_err().0, "origin");
        let cross_site = req(&[
            ("Host", "127.0.0.1:7171"),
            ("Sec-Fetch-Site", "cross-site"),
            ("X-Aigit-Web-Token", "abc"),
        ]);
        assert_eq!(check_token(&cross_site, "abc").unwrap_err().0, "origin");
        let bad_host = req(&[("Host", "127.0.0.1:evil"), ("X-Aigit-Web-Token", "abc")]);
        assert_eq!(check_token(&bad_host, "abc").unwrap_err().0, "host");
    }
}
