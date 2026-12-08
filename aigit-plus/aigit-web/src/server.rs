//! 服务的起停：`start`、`stop`、`status`，和服务本身（`_serve`）。
//!
//! 照 git 的 `fsmonitor--daemon`：每个仓库一个，靠数据目录下 `web/server.lock` 的文件锁保证
//! 只有一个；锁跟着进程走，进程没了锁就放了。服务起来后把地址、进程号和一个口令写进
//! `web/server.json`；`stop` 带着口令请它自己退出，不理就杀掉。

use crate::config::Config;
use crate::fetch::Source;
use crate::http::{self, Request};
use crate::hub::Hub;
use crate::{Error, Result, act, err, guard, platform};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::fs::{File, TryLockError};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 等服务起来、停下最多等多久。
const WAIT: Duration = Duration::from_secs(15);
/// 同时最多开着多少个连接。
const MAX_CONNECTIONS: usize = 128;
/// 一条 aigit 命令最多等多久。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

const INDEX: &str = include_str!("page/index.html");
const CSS: &str = include_str!("page/app.css");
const JS: &str = include_str!("page/app.js");
const ACT_JS: &str = include_str!("page/act.js");

/// 服务在数据目录下的几个文件。
pub struct Paths {
    pub dir: PathBuf,
    lock: PathBuf,
    info: PathBuf,
    failed: PathBuf,
    pub log: PathBuf,
}

impl Paths {
    pub fn new(git: &Git) -> Self {
        let dir = git.data_dir.join("web");
        Self {
            lock: dir.join("server.lock"),
            info: dir.join("server.json"),
            failed: dir.join("start-failed.json"),
            log: dir.join("server.log"),
            dir,
        }
    }

    /// 有服务在跑没有：锁被别人拿着就是有。
    pub fn running(&self) -> Result<bool> {
        if !self.lock.exists() {
            return Ok(false);
        }
        let file = File::options().write(true).open(&self.lock)?;
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// 服务写下的 `server.json`。
    pub fn info(&self) -> Option<Value> {
        let text = std::fs::read_to_string(&self.info).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn write_json(path: &Path, value: &Value) -> Result<()> {
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, value.to_string())?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

fn addr_of(info: &Value) -> Option<SocketAddr> {
    info["addr"].as_str()?.parse().ok()
}

/// 在哪个目录里跑 aigit 的命令：锚定到稳定的主仓库顶层（普通仓库）或 git 公共目录（裸仓库），
/// 不绑在可删除的附属 worktree 上，避免 worktree 被移除后后续拉取报 ENOENT。
pub fn workdir(git: &Git, _start: &Path) -> PathBuf {
    if git.common_dir.file_name().and_then(|n| n.to_str()) == Some(".git")
        && let Some(parent) = git.common_dir.parent()
        && parent.is_dir()
    {
        return parent.to_path_buf();
    }
    git.common_dir.clone()
}

/// `aigit web start`：没在跑就在后台起一个，等它能回答了再返回。顺带登记 `aigit.onEvent`。
pub fn start(git: &Git, start: &Path) -> Result<Value> {
    let paths = Paths::new(git);
    let installed = git.on_event(crate::NAME)?;
    if !installed {
        git.set_on_event(crate::NAME, true)?;
    }
    if paths.running()? {
        let info = paths.info().unwrap_or(Value::Null);
        return Ok(
            json!({"ok": true, "running": true, "started": false, "url": info["url"], "pid": info["pid"]}),
        );
    }
    Config::load(git)?; // 配置写错了当场说，不等后台的服务说
    std::fs::create_dir_all(&paths.dir)?;
    let _ = std::fs::remove_file(&paths.failed);
    let nonce = crate::guard::new_token()?;
    let cwd = workdir(git, start);
    let cwd_text = cwd.to_string_lossy().into_owned();
    let aigit = aigit_plugin_kit::aigit::exe();
    let envs = [
        ("AIGIT_EXE", aigit.as_os_str()),
        ("AIGIT_DIR", git.data_dir.as_os_str()),
    ];
    let exe = std::env::current_exe()?;
    let args = ["-C", &cwd_text, "_serve", "--nonce", &nonce];
    let pid = platform::spawn_detached(&exe, &args, &cwd, &paths.log, &envs)?;
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if let Some(info) = paths.info().filter(|i| i["nonce"] == nonce.as_str()) {
            return Ok(
                json!({"ok": true, "running": true, "started": true, "url": info["url"], "pid": info["pid"]}),
            );
        }
        if let Some(f) = read(&paths.failed).filter(|f| f["nonce"] == nonce.as_str()) {
            let msg = f["message"].as_str().unwrap_or("服务没能起来").to_string();
            return Err(Error::new(code(&f["error"]), msg));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    err(
        "timeout",
        format!(
            "服务（进程 {pid}）{} 秒内没起来，看 {}",
            WAIT.as_secs(),
            paths.log.display()
        ),
    )
}

fn read(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// 后台写下的错误码换回成固定的几个。
fn code(v: &Value) -> &'static str {
    match v.as_str() {
        Some("listen") => "listen",
        Some("not_local") => "not_local",
        Some("config") => "config",
        Some("aigit") => "aigit",
        _ => "serve",
    }
}

/// `aigit web stop`：请服务自己退出，不理就杀掉。
pub fn stop(git: &Git) -> Result<Value> {
    let paths = Paths::new(git);
    if !paths.running()? {
        return Ok(json!({"ok": true, "running": false, "stopped": false}));
    }
    let info = paths.info().unwrap_or(Value::Null);
    let token = info["token"].as_str().unwrap_or("");
    if let Some(addr) = addr_of(&info) {
        let headers = [("X-Aigit-Web-Token", token)];
        let _ = http::call(addr, "POST", "/api/stop", &headers, Duration::from_secs(3));
    }
    let gone = |within: Duration| -> Result<bool> {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if !paths.running()? {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(false)
    };
    let mut killed = false;
    if !gone(Duration::from_secs(5))? {
        if let Some(pid) = info["pid"].as_u64() {
            killed = platform::kill_pid(pid as u32);
        }
        if !gone(Duration::from_secs(3))? {
            return err("stuck", format!("服务（进程 {}）停不下来", info["pid"]));
        }
    }
    let _ = std::fs::remove_file(&paths.info);
    Ok(json!({"ok": true, "running": false, "stopped": true, "killed": killed}))
}

/// `aigit web status`：在不在跑、地址、推到第几个事件、几个页面连着。照插件的约定带
/// `alarms` 和 `held`（这个插件不替人传话，`held` 总是空的）。
pub fn status(git: &Git) -> Result<Value> {
    let paths = Paths::new(git);
    let installed = git.on_event(crate::NAME)?;
    let mut out = json!({
        "ok": true, "installed": installed, "running": false, "url": null, "pid": null,
        "started": null, "seq": null, "clients": null, "alarms": [], "held": [],
    });
    if !paths.running()? {
        return Ok(out);
    }
    let info = paths.info().unwrap_or(Value::Null);
    out["running"] = json!(true);
    for k in ["url", "pid", "started"] {
        out[k] = info[k].clone();
    }
    let health =
        addr_of(&info).map(|a| http::call(a, "GET", "/api/health", &[], Duration::from_secs(2)));
    match health {
        Some(Ok((200, body))) => {
            let h: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            out["seq"] = h["seq"].clone();
            out["clients"] = h["clients"].clone();
        }
        other => {
            let why = match other {
                Some(Ok((code, _))) => format!("回答 {code}"),
                Some(Err(e)) => e.to_string(),
                None => "server.json 里没有地址".to_string(),
            };
            let text = format!("服务在跑（进程 {}），但问不通：{why}", info["pid"]);
            out["alarms"] = json!([{"kind": "unreachable", "text": text, "since": crate::now()}]);
        }
    }
    Ok(out)
}

/// `aigit-web on-event`：有服务在跑就敲一下门，让它去读新事件。没在跑什么也不做：
/// 事件存在中心里，服务起来时、页面重连时会补上。
pub fn poke(git: &Git) -> Result<()> {
    let paths = Paths::new(git);
    if !paths.running()? {
        return Ok(());
    }
    let info = paths.info().unwrap_or(Value::Null);
    let token = info["token"].as_str().unwrap_or("");
    if let Some(addr) = addr_of(&info) {
        let headers = [("X-Aigit-Web-Token", token)];
        http::call(addr, "POST", "/api/poke", &headers, Duration::from_secs(2))?;
    }
    Ok(())
}

/// 服务本身。拿到锁、听好端口、整理出第一份总览之后才写 `server.json`。
pub fn serve(git: &Git, cwd: &Path, nonce: &str) -> Result<()> {
    let paths = Paths::new(git);
    let result = serve_inner(git, cwd, nonce, &paths);
    if let Err(e) = &result {
        let failed = json!({"nonce": nonce, "error": e.code, "message": e.message});
        let _ = Paths::write_json(&paths.failed, &failed);
    }
    result
}

fn serve_inner(git: &Git, cwd: &Path, nonce: &str, paths: &Paths) -> Result<()> {
    std::fs::create_dir_all(&paths.dir)?;
    let lock = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&paths.lock)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return err("serve", "已经有一个服务在跑"),
        Err(TryLockError::Error(e)) => return Err(e.into()),
    }
    let config = Config::load(git)?;
    let listener = TcpListener::bind(config.listen).map_err(|e| {
        let text = format!(
            "没能听 {}：{e}（换个端口：git config aigit-web.listen 127.0.0.1:<端口>）",
            config.listen
        );
        Error::new("listen", text)
    })?;
    let addr = listener.local_addr()?;
    let stable_cwd = workdir(git, cwd);
    let source = Source {
        cwd: stable_cwd.clone(),
        git: git.clone(),
        timeout: COMMAND_TIMEOUT,
        landings: config.landings,
    };
    let (hub, cache) = Hub::new(source, config.refresh)?;
    let token = crate::guard::new_token()?;
    let info = json!({
        "nonce": nonce, "pid": std::process::id(), "addr": addr.to_string(),
        "url": format!("http://{addr}/"), "token": token, "started": crate::now(),
        "cwd": stable_cwd.to_string_lossy(),
    });
    Paths::write_json(&paths.info, &info)?;
    eprintln!(
        "aigit-web：在 http://{addr}/ 上，进程 {}",
        std::process::id()
    );
    let runner = hub.clone();
    let hub_thread = std::thread::spawn(move || runner.run(cache));
    let open = Arc::new(AtomicUsize::new(0));
    let shutdown = Arc::new(AtomicBool::new(false));
    for stream in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(mut stream) = stream else { continue };
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        if open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            respond_busy(&mut stream);
            continue;
        }
        open.fetch_add(1, Ordering::SeqCst);
        let guard = ConnGuard(open.clone());
        let (hub, token, shutdown) = (hub.clone(), token.clone(), shutdown.clone());
        let _ = std::thread::Builder::new().spawn(move || {
            let _guard = guard;
            use std::io::ErrorKind::{BrokenPipe, ConnectionReset};
            if let Err(e) = handle(&hub, stream, &token, &shutdown, addr)
                && !matches!(e.kind(), BrokenPipe | ConnectionReset)
            {
                eprintln!("aigit-web：{e}");
            }
        });
    }
    hub.stop();
    let _ = hub_thread.join();
    let _ = std::fs::remove_file(&paths.info);
    drop(listener);
    drop(lock);
    Ok(())
}

/// 答一个连接上的一个请求。
fn handle(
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
            INDEX.replace("{{TOKEN}}", token).as_bytes(),
        ),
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
                    eprintln!(
                        "aigit-web：网页上动手 {}：{}",
                        body["command"].as_str().unwrap_or("?"),
                        if body["ok"] == true {
                            "成了"
                        } else {
                            "没成"
                        }
                    );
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
        ("POST", "/api/poke") => match guard::check_token(&req, token) {
            Ok(()) => {
                hub.poke();
                http::respond(&mut stream, 200, json_type, b"{\"ok\":true}")
            }
            Err((error, message)) => {
                let body = json!({"ok": false, "error": error, "message": message});
                http::respond(&mut stream, 403, json_type, body.to_string().as_bytes())
            }
        },
        ("POST", "/api/stop") => match guard::check_token(&req, token) {
            Ok(()) => {
                http::respond(&mut stream, 200, json_type, b"{\"ok\":true}")?;
                eprintln!("aigit-web：叫停了");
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
            "/" | "/app.css" | "/app.js" | "/act.js" | "/api/state" | "/api/health" | "/api/stream"
            | "/api/poke" | "/api/do",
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

fn respond_busy(stream: &mut TcpStream) {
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
