//! 服务的起停：`start`、`stop`、`status`，和服务本身（`_serve`）。
//!
//! 照 git 的 `fsmonitor--daemon`：每个仓库一个，靠数据目录下 `web/server.lock` 的文件锁保证
//! 只有一个；锁跟着进程走，进程没了锁就放了。服务起来后把地址、进程号和一个口令写进
//! `web/server.json`；`stop` 带着口令请它自己退出，不理就杀掉。

use crate::config::Config;
use crate::fetch::Source;
use crate::http;
use crate::hub::Hub;
use crate::routes::{self, ConnGuard};
use crate::watch::Watcher;
use crate::{Error, Result, err};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::platform;
use aigit_plugin_kit::run_lock::RunLockWatch;
use serde_json::{Value, json};
use std::fs::{File, TryLockError};
use std::io::Write;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

/// 等服务起来、停下最多等多久。
const WAIT: Duration = Duration::from_secs(15);
/// 同时最多开着多少个连接。
const MAX_CONNECTIONS: usize = 128;
/// 一条 aigit 命令最多等多久。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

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

    fn open_lock(&self) -> Result<File> {
        std::fs::create_dir_all(&self.dir)?;
        Ok(File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&self.lock)?)
    }

    /// 尝试拿锁并清掉上次崩溃残留的 `server.json`；若锁已被在跑的服务拿着，不动它并返回 `false`。
    fn clean_stale_info(&self) -> Result<bool> {
        let lock = self.open_lock()?;
        match lock.try_lock() {
            Ok(()) => {
                let _ = std::fs::remove_file(&self.info);
                Ok(true)
            }
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// 原子写 JSON：带进程号和序号的独立临时文件 + `sync_all` + 改名，避免并发覆写。
    fn write_json(path: &Path, value: &Value) -> Result<()> {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state");
        let tmp = path.with_file_name(format!("{name}.{}.{seq}.tmp", std::process::id()));
        let write = (|| -> std::io::Result<()> {
            let mut f = File::create(&tmp)?;
            f.write_all(value.to_string().as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }
}

fn addr_of(info: &Value) -> Option<SocketAddr> {
    info["addr"].as_str()?.parse().ok()
}

fn info_pid(info: &Value) -> Option<u32> {
    info["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|&p| p > 0)
}

/// `server.json` 里的 PID 是否还活着；崩溃遗留的旧文件里是死 PID，不能当成当前持锁服务。
fn is_live_info(info: &Value) -> bool {
    info_pid(info).is_some_and(platform::is_process_alive)
}

/// `server.json` 是否已经就绪（而非启动窗口期写下的 `"starting"` 占位）。
fn is_ready(info: &Value) -> bool {
    info["state"] != "starting" && info["url"].is_string() && addr_of(info).is_some()
}

/// `server.json` 所指的服务是否真在 `/api/health` 上以同一 PID 应答（防旧 PID 被复用）。
fn health_matches(info: &Value) -> bool {
    let Some(addr) = addr_of(info) else {
        return false;
    };
    let Some(pid) = info_pid(info) else {
        return false;
    };
    let Ok((200, body)) = http::call(addr, "GET", "/api/health", &[], Duration::from_secs(2))
    else {
        return false;
    };
    serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|h| h["pid"].as_u64())
        == Some(u64::from(pid))
}

/// 等正在启动中的服务就绪；若期间它退出了返回 `Ok(None)`，超时报错。
fn wait_ready(paths: &Paths, within: Duration) -> Result<Option<Value>> {
    let deadline = Instant::now() + within;
    loop {
        if !paths.running()? {
            return Ok(None);
        }
        if let Some(info) = paths
            .info()
            .filter(|i| is_ready(i) && is_live_info(i) && health_matches(i))
        {
            return Ok(Some(info));
        }
        if Instant::now() >= deadline {
            return err(
                "timeout",
                format!(
                    "已在启动的服务 {} 秒内没就绪，看 {}",
                    within.as_secs(),
                    paths.log.display()
                ),
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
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

/// `aigit web install`：先核对依赖插件，再按 `REGISTER_POINTS` 登记（不自动起服务）。
pub fn install(git: &Git, cwd: &Path) -> Result<Value> {
    aigit_plugin_kit::aigit::require_plugins(git, cwd, crate::NAME, crate::REQUIRED_PLUGINS)?;
    git.set_registered_points(crate::NAME, crate::REGISTER_POINTS, true)
}

/// `aigit web uninstall`：在跑就先停，再按 `REGISTER_POINTS` 撤掉登记。
pub fn uninstall(git: &Git) -> Result<Value> {
    let mut stopped = false;
    if Paths::new(git).running()? || git.config_local("aigit.daemon.web")?.is_some() {
        let s = stop(git)?;
        stopped = s["stopped"] == true;
    }
    let mut out = git.set_registered_points(crate::NAME, crate::REGISTER_POINTS, false)?;
    let changed = stopped || out["changed"] == true;
    out["changed"] = json!(changed);
    out["stopped"] = json!(stopped);
    Ok(out)
}

/// `aigit web start`：没在跑就在后台起一个，等它能回答了再返回。
pub fn start(git: &Git, start: &Path) -> Result<Value> {
    let paths = Paths::new(git);
    aigit_plugin_kit::aigit::require_plugins(git, start, crate::NAME, crate::REQUIRED_PLUGINS)?;
    Config::load(git)?;
    let added = aigit_plugin_kit::daemon::register(git, crate::NAME, true)?;
    let result = start_service(git, start, &paths);
    if added && result.is_err() {
        aigit_plugin_kit::daemon::register(git, crate::NAME, false)?;
    }
    result
}

pub fn tick(git: &Git, start: &Path) -> Result<()> {
    let paths = Paths::new(git);
    if !paths.running()? && git.config_local("aigit.daemon.web")?.as_deref() == Some("v1") {
        start_service(git, start, &paths)?;
    }
    Ok(())
}

fn start_service(git: &Git, start: &Path, paths: &Paths) -> Result<Value> {
    aigit_plugin_kit::aigit::require_plugins(git, start, crate::NAME, crate::REQUIRED_PLUGINS)?;
    if paths.running()?
        && let Some(info) = wait_ready(paths, WAIT)?
    {
        return Ok(
            json!({"ok": true, "running": true, "started": false, "url": info["url"], "pid": info["pid"]}),
        );
    }
    Config::load(git)?; // 配置写错了当场说，不等后台的服务说
    std::fs::create_dir_all(&paths.dir)?;
    if !paths.clean_stale_info()?
        && let Some(info) = wait_ready(paths, WAIT)?
    {
        return Ok(
            json!({"ok": true, "running": true, "started": false, "url": info["url"], "pid": info["pid"]}),
        );
    }
    let _ = std::fs::remove_file(&paths.failed);
    let nonce = crate::guard::new_token()?;
    let cwd = workdir(git, start);
    let cwd_text = cwd.to_string_lossy().into_owned();
    let aigit = aigit_plugin_kit::aigit::exe();
    let envs = [("AIGIT_EXE", aigit.as_os_str())];
    let exe = platform::invoked_exe()?;
    let args = ["-C", &cwd_text, "_serve", "--nonce", &nonce];
    let pid = platform::spawn_detached(&exe, &args, &cwd, &paths.log, &envs)?;
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if let Some(info) = paths
            .info()
            .filter(|i| i["nonce"] == nonce.as_str() && is_ready(i))
        {
            return Ok(
                json!({"ok": true, "running": true, "started": true, "url": info["url"], "pid": info["pid"]}),
            );
        }
        if let Some(f) = read(&paths.failed).filter(|f| f["nonce"] == nonce.as_str()) {
            if f["error"] == "already_running"
                && let Some(info) = wait_ready(paths, WAIT)?
            {
                return Ok(
                    json!({"ok": true, "running": true, "started": false, "url": info["url"], "pid": info["pid"]}),
                );
            }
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
        Some("missing_dependency") => "missing_dependency",
        _ => "serve",
    }
}

/// `aigit web stop`：请服务自己退出，不理（或仍在启动窗口）就杀掉。
pub fn stop(git: &Git) -> Result<Value> {
    aigit_plugin_kit::daemon::register(git, crate::NAME, false)?;
    let paths = Paths::new(git);
    if !paths.running()? {
        let _ = paths.clean_stale_info();
        return Ok(json!({"ok": true, "running": false, "stopped": false}));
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
    // 若服务刚拿锁还没覆写旧 `server.json` 或处于 `"starting"`，稍等一下它就绪或写出真实 PID。
    let wait_info = Instant::now() + Duration::from_millis(500);
    while paths.running()?
        && paths
            .info()
            .as_ref()
            .is_none_or(|i| !is_live_info(i) || !is_ready(i))
        && Instant::now() < wait_info
    {
        std::thread::sleep(Duration::from_millis(25));
    }
    let info = paths.info().filter(is_live_info).unwrap_or(Value::Null);
    let mut graceful = false;
    if is_ready(&info)
        && let Some(addr) = addr_of(&info)
    {
        let token = info["token"].as_str().unwrap_or("");
        let headers = [("X-Aigit-Web-Token", token)];
        let _ = http::call(addr, "POST", "/api/stop", &headers, Duration::from_secs(3));
        graceful = gone(Duration::from_secs(5))?;
    } else if !paths.running()? {
        graceful = true;
    }
    let mut killed = false;
    if !graceful {
        // 若仍在占锁后写 `"starting"` 的短暂间隙，等到写出真实活 PID 再杀，绝不误杀旧 PID。
        let wait_pid = Instant::now() + Duration::from_secs(3);
        while paths.running()?
            && paths.info().as_ref().is_none_or(|i| !is_live_info(i))
            && Instant::now() < wait_pid
        {
            std::thread::sleep(Duration::from_millis(25));
        }
        if paths.running()? {
            let latest = paths.info().filter(is_live_info).unwrap_or(info);
            if let Some(pid) = info_pid(&latest) {
                killed = platform::kill_pid(pid);
            }
            if !gone(Duration::from_secs(3))? {
                return err("stuck", format!("服务（进程 {}）停不下来", latest["pid"]));
            }
        }
    }
    let _ = paths.clean_stale_info();
    Ok(json!({"ok": true, "running": false, "stopped": true, "killed": killed}))
}

/// `aigit web status`：是否已登记、在不在跑、地址、推到第几个事件、几个页面连着。照插件的约定带
/// `alarms` 和 `held`（这个插件不替人传话，`held` 总是空的）。
pub fn status(git: &Git) -> Result<Value> {
    let reg = git.check_points(crate::NAME, crate::REGISTER_POINTS, "aigit web install")?;
    let paths = Paths::new(git);
    let mut out = json!({
        "ok": true, "installed": reg.complete, "registration": reg.to_json(),
        "running": false, "starting": false, "daemon_outdated": false, "daemon_verified": false,
        "url": null, "pid": null, "started": null, "seq": null, "clients": null,
        "alarms": [], "held": [],
    });
    if !paths.running()? {
        return Ok(out);
    }
    // 新服务刚拿锁、尚未把崩溃残留的旧 `server.json` 覆写成 `"starting"` 时，稍等其落盘。
    let wait_live = Instant::now() + Duration::from_millis(500);
    while paths.running()?
        && paths.info().as_ref().is_none_or(|i| !is_live_info(i))
        && Instant::now() < wait_live
    {
        std::thread::sleep(Duration::from_millis(25));
    }
    if !paths.running()? {
        return Ok(out);
    }
    out["running"] = json!(true);
    let info = paths.info().filter(is_live_info);
    if info.as_ref().is_none_or(|i| !is_ready(i)) {
        out["starting"] = json!(true);
        if let Some(i) = &info {
            for k in ["pid", "started"] {
                out[k] = i[k].clone();
            }
        }
        return Ok(out);
    }
    let info = info.unwrap_or(Value::Null);
    if let Ok(exe) = serde_json::from_value::<platform::ExeFingerprint>(info["daemon_exe"].clone())
    {
        let status = exe.check_current();
        out["daemon_verified"] = json!(status != platform::ExeStatus::Unreadable);
        out["daemon_outdated"] = json!(status == platform::ExeStatus::Changed);
    }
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
    let lock = paths.open_lock()?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return err("already_running", "已经有一个服务在跑"),
        Err(TryLockError::Error(e)) => return Err(e.into()),
    }
    // 占锁后立刻覆写旧 `server.json`，避免崩溃后重启窗口期被 `stop`/`status`/`start` 读到旧 PID。
    let started = crate::now();
    let starting = json!({
        "state": "starting",
        "nonce": nonce,
        "pid": std::process::id(),
        "started": started,
    });
    Paths::write_json(&paths.info, &starting)?;
    let mut run_lock = RunLockWatch::from_env();
    let watch = platform::ExeWatch::for_current_exe();
    let mut next_check = Instant::now();
    let booted = boot_server(git, cwd, nonce, started, paths, watch.as_ref());
    let (listener, addr, hub, cache, token) = match booted {
        Ok(parts) => parts,
        Err(e) => {
            let _ = std::fs::remove_file(&paths.info);
            return Err(e);
        }
    };
    eprintln!(
        "aigit-web：在 http://{addr}/ 上，进程 {}",
        std::process::id()
    );
    aigit_plugin_kit::note!("started", "在 http://{addr}/ 上");
    let runner = hub.clone();
    let hub_thread = std::thread::spawn(move || runner.run(cache));
    let watcher = Watcher::new();
    let watch_thread = {
        let watcher = watcher.clone();
        let hub = hub.clone();
        std::thread::spawn(move || watcher.run(&hub))
    };
    let open = Arc::new(AtomicUsize::new(0));
    let shutdown = Arc::new(AtomicBool::new(false));
    while !shutdown.load(Ordering::SeqCst) && !run_lock.as_mut().is_some_and(RunLockWatch::ended) {
        if Instant::now() >= next_check {
            next_check = Instant::now() + Duration::from_secs(1);
            if watch.as_ref().is_some_and(platform::ExeWatch::has_changed) {
                break;
            }
        }
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::WouldBlock {
                    std::thread::sleep(Duration::from_millis(20));
                }
                continue;
            }
        };
        // 有些平台接受的连接会继承监听器的非阻塞模式。
        if stream.set_nonblocking(false).is_err() {
            continue;
        }
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        if open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            routes::respond_busy(&mut stream);
            continue;
        }
        open.fetch_add(1, Ordering::SeqCst);
        let guard = ConnGuard(open.clone());
        let (hub, token, shutdown) = (hub.clone(), token.clone(), shutdown.clone());
        let _ = std::thread::Builder::new().spawn(move || {
            let _guard = guard;
            use std::io::ErrorKind::{BrokenPipe, ConnectionReset};
            if let Err(e) = routes::handle(&hub, stream, &token, &shutdown, addr)
                && !matches!(e.kind(), BrokenPipe | ConnectionReset)
            {
                aigit_plugin_kit::warn!("aigit-web：{e}");
            }
        });
    }
    watcher.stop();
    hub.stop();
    let _ = watch_thread.join();
    let _ = hub_thread.join();
    let _ = std::fs::remove_file(&paths.info);
    drop(listener);
    drop(lock);
    if !shutdown.load(Ordering::SeqCst)
        && !run_lock.as_mut().is_some_and(RunLockWatch::ended)
        && let Some(watch) = watch.filter(platform::ExeWatch::has_changed)
    {
        return aigit_plugin_kit::daemon::handoff(&watch);
    }
    Ok(())
}

type Booted = (
    TcpListener,
    SocketAddr,
    Arc<Hub>,
    crate::fetch::Cache,
    String,
);

fn boot_server(
    git: &Git,
    cwd: &Path,
    nonce: &str,
    started: i64,
    paths: &Paths,
    watch: Option<&platform::ExeWatch>,
) -> Result<Booted> {
    let stable_cwd = workdir(git, cwd);
    aigit_plugin_kit::aigit::require_plugins(
        git,
        &stable_cwd,
        crate::NAME,
        crate::REQUIRED_PLUGINS,
    )?;
    let config = Config::load(git)?;
    let listener = TcpListener::bind(config.listen).map_err(|e| {
        let text = format!(
            "没能听 {}：{e}（换个端口：git config aigit-web.listen 127.0.0.1:<端口>）",
            config.listen
        );
        Error::new("listen", text)
    })?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let source = Source {
        cwd: stable_cwd.clone(),
        git: git.clone(),
        timeout: COMMAND_TIMEOUT,
        landings: config.landings,
    };
    let (hub, cache) = Hub::new(source, config.refresh)?;
    let token = crate::guard::new_token()?;
    let info = json!({
        "state": "ready", "nonce": nonce, "pid": std::process::id(), "addr": addr.to_string(),
        "url": format!("http://{addr}/"), "token": token, "started": started,
        "cwd": stable_cwd.to_string_lossy(),
        "daemon_exe": watch.map(platform::ExeWatch::fingerprint),
    });
    Paths::write_json(&paths.info, &info)?;
    Ok((listener, addr, hub, cache, token))
}
