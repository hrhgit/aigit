//! 连接只关心工作记录的版本。所有页面共用一次文件戳检查和一份总表。
use crate::Site;
use aigit_plugin_kit::{Global, Result, err, log};
use aigit_web_kit::{WORK_CSS, WORK_HTML, WORK_JS, http, sse};
use serde_json::json;
use std::{
    io::{self, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(250);
const JSON: &str = "application/json; charset=utf-8";

struct Pages {
    site: Site,
    last_poll: Option<Instant>,
}

impl Site {
    pub fn serve(self, addr: SocketAddr, global: &Global) -> Result<()> {
        if !addr.ip().is_loopback() {
            return err("listen", "只允许监听本机回环地址");
        }
        let listener = TcpListener::bind(addr)?;
        let pages = Arc::new(Mutex::new(Pages {
            site: self,
            last_poll: None,
        }));
        let url = format!("http://{}/", listener.local_addr()?);
        global.say(json!({"ok":true,"url":url}), &url);
        for stream in listener.incoming() {
            let mut stream = stream?;
            let pages = Arc::clone(&pages);
            std::thread::spawn(move || {
                let _ = answer(&mut stream, &pages);
            });
        }
        Ok(())
    }
}

fn answer(stream: &mut TcpStream, pages: &Mutex<Pages>) -> io::Result<()> {
    let Some(req) = http::read_request(stream)? else {
        return Ok(());
    };
    let (status, kind, body) = if !http::local_host(req.header("host")) {
        (403, JSON, "")
    } else if req.method != "GET" {
        (405, JSON, "")
    } else {
        match req.path.as_str() {
            "/" => (200, "text/html; charset=utf-8", WORK_HTML),
            "/work.css" => (200, "text/css; charset=utf-8", WORK_CSS),
            "/work.js" => (200, "text/javascript; charset=utf-8", WORK_JS),
            "/api/health" => (200, JSON, r#"{"ok":true}"#),
            "/api/stream" => return stream_work(stream, pages),
            "/api/work" => {
                let result = pages.lock().unwrap().site.work();
                return match result {
                    Ok(view) => http::respond(stream, 200, JSON, view.to_string().as_bytes()),
                    Err(e) => {
                        log::failed(&e);
                        http::respond(stream, 503, JSON, e.to_json().to_string().as_bytes())
                    }
                };
            }
            _ => (404, JSON, ""),
        }
    };
    http::respond(stream, status, kind, body.as_bytes())
}

fn stream_work(stream: &mut TcpStream, pages: &Mutex<Pages>) -> io::Result<()> {
    sse::start(stream)?;
    stream.write_all(b"event: hello\ndata: {}\n\n")?;
    let mut sent = 0;
    let mut last_write = Instant::now();
    loop {
        if sse::peer_closed(stream) {
            return Ok(());
        }
        let rev = {
            let mut pages = pages.lock().unwrap();
            if sent == 0 || pages.last_poll.is_none_or(|at| at.elapsed() >= POLL) {
                pages.site.work().map_err(|e| {
                    log::failed(&e);
                    io::Error::other(e.message)
                })?;
                pages.last_poll = Some(Instant::now());
            }
            pages.site.rev
        };
        if rev != sent {
            sse::write_work(stream, rev)?;
            stream.flush()?;
            sent = rev;
            last_write = Instant::now();
        } else if last_write.elapsed() >= sse::KEEPALIVE {
            stream.write_all(b": ping\n\n")?;
            stream.flush()?;
            last_write = Instant::now();
        }
        std::thread::park_timeout(POLL);
    }
}
