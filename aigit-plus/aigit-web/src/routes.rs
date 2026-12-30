//! HTTP 路由与静态页面分发：只服务本机，每个连接答完一个请求就关（SSE 推送除外）。

use crate::http::{self, Request};
use crate::hub::Hub;
use crate::{act, guard};
use aigit_web_kit::{BASE_CSS, WORK_CSS, WORK_HTML, WORK_JS};
use serde_json::json;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

const INDEX: &str = include_str!("page/overview.html");
static CSS: LazyLock<String> = LazyLock::new(|| [BASE_CSS, include_str!("page/app.css")].concat());
const JS: &str = include_str!("page/app.js");
const ACT_JS: &str = concat!(
    include_str!("page/act.js"),
    "\n",
    include_str!("page/machines.js")
);
const ISSUES: &str = include_str!("page/issues.html");
const ISSUES_JS: &str = include_str!("page/issues.js");

pub(crate) struct ConnGuard(pub(crate) Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 答一个连接上的一个请求。
pub(crate) fn handle(
    hub: &Hub,
    mut stream: TcpStream,
    token: &str,
    shutdown: &AtomicBool,
    addr: SocketAddr,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let Some(req) = http::read_request(&stream)? else {
        return Ok(());
    };
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    if !http::local_host(req.header("host")) {
        return http::respond(
            &mut stream,
            403,
            "text/plain; charset=utf-8",
            "只答本机的名字（127.0.0.1、localhost）".as_bytes(),
        );
    }
    let json_type = "application/json; charset=utf-8";
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => http::respond(
            &mut stream,
            200,
            "text/html; charset=utf-8",
            WORK_HTML.as_bytes(),
        ),
        ("GET", "/work.css") => http::respond(
            &mut stream,
            200,
            "text/css; charset=utf-8",
            WORK_CSS.as_bytes(),
        ),
        ("GET", "/work.js") => http::respond(
            &mut stream,
            200,
            "text/javascript; charset=utf-8",
            WORK_JS.as_bytes(),
        ),
        ("GET", "/api/work") => http::respond(&mut stream, 200, json_type, hub.work().as_bytes()),
        ("GET", "/api/turn") => {
            let start = req.param("start").and_then(|v| v.parse().ok());
            let found = req.param("agent").zip(req.param("session")).zip(start);
            let (code, body) =
                match found.and_then(|((agent, session), at)| hub.turn(agent, session, at)) {
                    Some(turn) => (200, json!({"ok": true, "turn": turn})),
                    None => (404, json!({"ok": false, "error": "not_found"})),
                };
            http::respond(&mut stream, code, json_type, body.to_string().as_bytes())
        }
        ("GET", "/overview") => http::respond(
            &mut stream,
            200,
            "text/html; charset=utf-8",
            INDEX.replace("{{TOKEN}}", token).as_bytes(),
        ),
        ("GET", "/issues") => http::respond(
            &mut stream,
            200,
            "text/html; charset=utf-8",
            ISSUES.as_bytes(),
        ),
        ("GET", "/issues.js") => http::respond(
            &mut stream,
            200,
            "text/javascript; charset=utf-8",
            ISSUES_JS.as_bytes(),
        ),
        ("GET", "/api/issues") => {
            let body = hub.source().issues().to_string();
            http::respond(&mut stream, 200, json_type, body.as_bytes())
        }
        ("GET", "/act.js") => http::respond(
            &mut stream,
            200,
            "text/javascript; charset=utf-8",
            ACT_JS.as_bytes(),
        ),
        ("POST", "/api/do") => {
            let (code, body) = match guard::check_action(&req, token) {
                Ok(()) => {
                    let (code, body) = act::run(hub.source(), &req.body);
                    let command = body["command"].as_str().unwrap_or("?");
                    if body["ok"] == true {
                        eprintln!("aigit-web：网页上动手 {command}：成了");
                        aigit_plugin_kit::note!("action", "网页上动手 {command}：成了");
                    } else {
                        let code = body["error"].as_str().unwrap_or("action");
                        aigit_plugin_kit::warn!(
                            code = code,
                            "aigit-web：网页上动手 {command}：没成"
                        );
                    }
                    hub.poke(); // 不等事件，马上重看一遍
                    (code, body)
                }
                Err((error, message)) => {
                    let body = json!({"ok": false, "error": error, "message": message});
                    (403, body)
                }
            };
            http::respond(&mut stream, code, json_type, body.to_string().as_bytes())
        }
        ("GET", "/app.css") => {
            http::respond(&mut stream, 200, "text/css; charset=utf-8", CSS.as_bytes())
        }
        ("GET", "/app.js") => http::respond(
            &mut stream,
            200,
            "text/javascript; charset=utf-8",
            JS.as_bytes(),
        ),
        ("GET", "/api/state") => http::respond(&mut stream, 200, json_type, hub.state().as_bytes()),
        ("GET", "/api/models" | "/api/card" | "/api/sessions") => {
            let args = match (
                req.path.as_str(),
                req.param("on"),
                req.param("all"),
                req.param("id"),
            ) {
                ("/api/models", None, None, _) => Some(vec!["agent", "models"]),
                ("/api/models", None, Some("1"), _) => {
                    Some(vec!["agent", "models", "--all-machines"])
                }
                ("/api/models", Some(on), None, _)
                    if !on.trim().is_empty() && !on.starts_with('-') =>
                {
                    Some(vec!["agent", "models", "--on", on])
                }
                ("/api/card", _, _, Some(id)) if act::valid_id(id) => {
                    Some(vec!["card", "show", id, "--full", "--log", "--recent"])
                }
                ("/api/sessions", ..) => Some(vec!["message", "sessions"]),
                _ => None,
            };
            let (code, body) = match args {
                Some(args) => (200, hub.source().ask(&args)),
                None => (
                    400,
                    json!({"ok":false,"error":"usage","message":"请核对机器或卡号"}),
                ),
            };
            http::respond(&mut stream, code, json_type, body.to_string().as_bytes())
        }
        ("GET", "/api/health") => {
            let (seq, clients) = hub.health();
            let body =
                json!({"ok": true, "pid": std::process::id(), "seq": seq, "clients": clients});
            http::respond(&mut stream, 200, json_type, body.to_string().as_bytes())
        }
        ("GET", "/api/stream") => {
            stream.set_write_timeout(Some(Duration::from_secs(60)))?;
            hub.stream(&mut stream, since(&req))
        }
        ("POST", "/api/stop") => match guard::check_token(&req, token) {
            Ok(()) => {
                http::respond(&mut stream, 200, json_type, b"{\"ok\":true}")?;
                eprintln!("aigit-web：叫停了");
                aigit_plugin_kit::note!("stopped", "叫停了");
                shutdown.store(true, Ordering::SeqCst);
                hub.stop();
                let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
                Ok(())
            }
            Err((error, message)) => {
                let body = json!({"ok": false, "error": error, "message": message});
                http::respond(&mut stream, 403, json_type, body.to_string().as_bytes())
            }
        },
        (
            _,
            "/" | "/work.css" | "/work.js" | "/api/work" | "/api/turn" | "/overview" | "/app.css"
            | "/app.js" | "/act.js" | "/api/state" | "/api/health" | "/api/stream" | "/api/do"
            | "/api/models" | "/api/card" | "/api/sessions" | "/issues" | "/issues.js"
            | "/api/issues",
        ) => http::respond(
            &mut stream,
            405,
            json_type,
            b"{\"ok\":false,\"error\":\"method\"}",
        ),
        _ => http::respond(
            &mut stream,
            404,
            json_type,
            b"{\"ok\":false,\"error\":\"not_found\"}",
        ),
    }
}

/// 页面看到的最后一个事件：浏览器重连时带的 `Last-Event-ID`，或者网址里的 `since`。
fn since(req: &Request) -> Option<i64> {
    let header = req
        .header("last-event-id")
        .and_then(|v| v.trim().parse().ok());
    header.or_else(|| req.param("since").and_then(|v| v.parse().ok()))
}

pub(crate) fn respond_busy(stream: &mut TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = http::respond(
        stream,
        503,
        "application/json; charset=utf-8",
        "{\"ok\":false,\"error\":\"busy\",\"message\":\"连接数已满\"}".as_bytes(),
    );
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut drain = [0u8; 512];
    let _ = std::io::Read::read(stream, &mut drain);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn conn_guard_decrements_on_normal_drop_and_panic() {
        let open = Arc::new(AtomicUsize::new(0));
        open.fetch_add(1, Ordering::SeqCst);
        {
            let _g = ConnGuard(open.clone());
            assert_eq!(open.load(Ordering::SeqCst), 1);
        }
        assert_eq!(open.load(Ordering::SeqCst), 0);

        open.fetch_add(1, Ordering::SeqCst);
        let open_panic = open.clone();
        let res = std::panic::catch_unwind(move || {
            let _g = ConnGuard(open_panic);
            panic!("boom");
        });
        assert!(res.is_err());
        assert_eq!(
            open.load(Ordering::SeqCst),
            0,
            "线程 panic 时 RAII 守卫也必须归还连接名额"
        );
    }

    #[test]
    fn connection_cap_responds_with_503() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            respond_busy(&mut stream);
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .write_all(b"GET /api/stream HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        client.read_to_string(&mut resp).unwrap();
        srv.join().unwrap();
        assert!(
            resp.starts_with("HTTP/1.1 503 Service Unavailable"),
            "{resp}"
        );
        assert!(resp.contains("\"error\":\"busy\""), "{resp}");
    }
}
