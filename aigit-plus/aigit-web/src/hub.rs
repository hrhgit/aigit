//! 服务的中间：记着看到第几个事件、现在的总览，把变化推给连着的页面。
//!
//! 一个线程负责拿数据：被事件监听线程（`aigit events --wait`）叫醒或到了 `aigit-web.refresh` 秒，
//! 就按序号读新事件、一个个推出去，再重新整理总览，变了就推。页面用 SSE 连着：事件带 `id`（aigit
//! 的事件序号），断线重连时浏览器带上最后一个，服务从中心补上中间的事件，不丢不重；
//! 服务重启过也一样，因为事件存在中心里，不在服务里。

use crate::fetch::{AigitEnv, Cache, Source, aigit_json};
use crate::view;
use serde_json::{Value, json};
use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// 一次读多少个事件。
const PAGE: usize = 1000;
/// 没有东西推时隔多久发一个空行，让断了的连接早点被发现。
const KEEPALIVE: Duration = Duration::from_secs(15);
/// 被叫醒后再等一会儿，把一阵连着来的事件合成一次。
const SETTLE: Duration = Duration::from_millis(150);

/// 推给页面的一条。
#[derive(Clone)]
enum Msg {
    Event(i64, Arc<String>),
    State(Arc<String>),
}

struct Inner {
    /// 推出去的最后一个事件的序号。
    seq: i64,
    /// 现在的总览（JSON 文字）。
    state: Arc<String>,
    clients: Vec<(u64, Sender<Msg>)>,
    next_client: u64,
    /// 有事件敲门（`poke`）还没被拿数据线程刷掉：有页面连着时叫醒它刷，0 个页面连着时留给
    /// 下次页面连上来或查 `/api/state` 时补刷。
    dirty: bool,
    /// 有 HTTP/SSE 请求在等一次按需刷新。
    demand: bool,
    round_gen: u64,
    refreshed_at: Instant,
    stopped: bool,
}

pub struct Hub {
    source: Source,
    refresh: Option<Duration>,
    inner: Mutex<Inner>,
    wake: Condvar,
    done: Condvar,
}

struct ClientGuard<'a> {
    hub: &'a Hub,
    id: u64,
}

impl Drop for ClientGuard<'_> {
    fn drop(&mut self) {
        let mut inner = self.hub.lock();
        inner.clients.retain(|(id, _)| *id != self.id);
    }
}

impl Hub {
    /// 从中心现在的最后一个事件起看，先整理一遍总览。
    pub fn new(source: Source, refresh: u64) -> crate::Result<(Arc<Self>, Cache)> {
        let (env, _) = AigitEnv::load_lenient(&source.git);
        let listed = aigit_json(&source.cwd, &["plugin", "ls"], source.timeout, &env)
            .map_err(|e| crate::Error::new("aigit", e))?;
        let seq = listed["last_event"].as_i64().unwrap_or(0);
        let mut cache = Cache::default();
        let state = Self::snapshot(&source, &mut cache, seq, vec![]);
        cache.comparable = Some(strip_time(&state));
        let hub = Arc::new(Self {
            source,
            refresh: (refresh > 0).then(|| Duration::from_secs(refresh)),
            inner: Mutex::new(Inner {
                seq,
                state: Arc::new(state.to_string()),
                clients: vec![],
                next_client: 1,
                dirty: false,
                demand: false,
                round_gen: 0,
                refreshed_at: Instant::now(),
                stopped: false,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
        });
        Ok((hub, cache))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn snapshot(source: &Source, cache: &mut Cache, seq: i64, errors: Vec<Value>) -> Value {
        let raw = source.fetch(cache);
        let mut state = view::build(&raw, crate::now());
        state["seq"] = json!(seq);
        state["repo"] = json!(source.cwd.to_string_lossy());
        if let Some(list) = state["errors"].as_array_mut() {
            list.extend(errors);
        }
        state
    }

    /// 在哪里、怎么跑命令：动手的接口也用它。
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// 如果 0 客户端期间跳过了事件或超过了刷新间隔，先按需刷一遍，再给调用者看。
    fn ensure_fresh(&self) {
        let mut checked_unseen = false;
        let mut inner = self.lock();
        loop {
            if inner.stopped {
                return;
            }
            let stale = inner.dirty
                || (inner.clients.is_empty()
                    && self
                        .refresh
                        .is_some_and(|d| inner.refreshed_at.elapsed() >= d));
            if !stale {
                if !checked_unseen && inner.clients.is_empty() {
                    checked_unseen = true;
                    let seq = inner.seq;
                    drop(inner);
                    let unseen = has_unseen_events(&self.source, seq);
                    inner = self.lock();
                    if unseen {
                        inner.dirty = true;
                        continue;
                    }
                }
                return;
            }
            let target = inner.round_gen + 1;
            inner.demand = true;
            self.wake.notify_all();
            while !inner.stopped && inner.round_gen < target {
                inner = self.done.wait(inner).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// 现在的总览（0 客户端期间有未刷变化时先按需刷一次）。
    pub fn state(&self) -> Arc<String> {
        self.ensure_fresh();
        self.lock().state.clone()
    }

    /// 推出去的最后一个事件的序号和连着的页面数。
    pub fn health(&self) -> (i64, usize) {
        let inner = self.lock();
        (inner.seq, inner.clients.len())
    }

    /// 有新事件了（`on-event` 敲门）：统一记脏；有页面连着就叫醒拿数据的线程，0 个页面连着时
    /// 等有页面连上来或查 `/api/state` 时再按需刷。
    pub fn poke(&self) {
        let mut inner = self.lock();
        if inner.stopped {
            return;
        }
        inner.dirty = true;
        if !inner.clients.is_empty() {
            self.wake.notify_all();
        }
    }

    /// 叫停服务：断开所有 SSE 连接并叫醒拿数据的线程让它自然退出。
    pub fn stop(&self) {
        let mut inner = self.lock();
        inner.stopped = true;
        inner.clients.clear();
        self.wake.notify_all();
        self.done.notify_all();
    }

    /// 拿数据的线程：一直跑到被叫停。
    pub fn run(self: &Arc<Self>, mut cache: Cache) {
        while self.wait_for_round() {
            self.round(&mut cache);
            self.finish_round();
        }
    }

    fn finish_round(&self) {
        let mut inner = self.lock();
        inner.refreshed_at = Instant::now();
        inner.round_gen += 1;
        self.done.notify_all();
    }

    /// 等到该刷一轮时清掉标记并返回 `true`；服务被叫停时返回 `false`。
    fn wait_for_round(&self) -> bool {
        let immediate = {
            let mut inner = self.lock();
            loop {
                if inner.stopped {
                    return false;
                }
                if inner.demand {
                    break true;
                }
                if inner.dirty && !inner.clients.is_empty() {
                    break false;
                }
                if inner.clients.is_empty() {
                    inner = self.wake.wait(inner).unwrap_or_else(|e| e.into_inner());
                } else if let Some(d) = self.refresh {
                    let (guard, timeout) = self
                        .wake
                        .wait_timeout(inner, d)
                        .unwrap_or_else(|e| e.into_inner());
                    inner = guard;
                    if timeout.timed_out() && !inner.clients.is_empty() && !inner.stopped {
                        break true;
                    }
                } else {
                    inner = self.wake.wait(inner).unwrap_or_else(|e| e.into_inner());
                }
            }
        };
        if !immediate {
            let mut inner = self.lock();
            let deadline = Instant::now() + SETTLE;
            while !inner.stopped && !inner.demand {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                let (guard, _) = self
                    .wake
                    .wait_timeout(inner, left)
                    .unwrap_or_else(|e| e.into_inner());
                inner = guard;
            }
            if inner.stopped {
                return false;
            }
        }
        let mut inner = self.lock();
        if inner.stopped {
            return false;
        }
        inner.dirty = false;
        inner.demand = false;
        true
    }

    /// 读新事件、推出去，再重新整理总览。
    fn round(&self, cache: &mut Cache) {
        let from = self.lock().seq;
        let (events, error) = read_events(&self.source, from, None);
        let mut seq = from;
        for e in &events {
            for key in [&e["change"], &e["data"]["with"]] {
                if let Some(c) = key.as_str() {
                    cache.forget(c);
                }
            }
            seq = e["seq"].as_i64().unwrap_or(seq);
            self.broadcast(Msg::Event(seq, Arc::new(e.to_string())), Some(seq));
        }
        if error.is_some() {
            cache.clear_shows();
        }
        let errors = error
            .map(|e| json!({"what": "events", "message": e}))
            .into_iter()
            .collect();
        let state = Self::snapshot(&self.source, cache, seq, errors);
        let next_cmp = strip_time(&state);
        let changed = cache.comparable.as_ref() != Some(&next_cmp);
        if changed {
            cache.comparable = Some(next_cmp);
            let text = Arc::new(state.to_string());
            self.lock().state = text.clone();
            self.broadcast(Msg::State(text), None);
        }
    }

    fn broadcast(&self, msg: Msg, seq: Option<i64>) {
        let mut inner = self.lock();
        if let Some(seq) = seq {
            inner.seq = inner.seq.max(seq);
        }
        inner.clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
    }

    fn register_client(&self) -> Option<(ClientGuard<'_>, Receiver<Msg>, i64, Arc<String>)> {
        let (tx, rx) = channel();
        let (id, seq, state) = {
            let mut inner = self.lock();
            if inner.stopped {
                return None;
            }
            let id = inner.next_client;
            inner.next_client += 1;
            let was_empty = inner.clients.is_empty();
            inner.clients.push((id, tx));
            if was_empty {
                self.wake.notify_all();
            }
            (id, inner.seq, inner.state.clone())
        };
        Some((ClientGuard { hub: self, id }, rx, seq, state))
    }

    /// 一个页面连上来推送：先补上 `since` 之后的事件，再给现在的总览，然后有什么推什么。
    pub fn stream(&self, stream: &mut TcpStream, since: Option<i64>) -> io::Result<()> {
        self.ensure_fresh();
        let Some((_guard, rx, seq, state)) = self.register_client() else {
            return Ok(());
        };
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\
                    Cache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: keep-alive\r\n\r\n";
        stream.write_all(head.as_bytes())?;
        stream.write_all(b"retry: 2000\n\n")?;
        // 浏览器记住的序号：没给就从现在起。比服务知道的还大（中心丢了还没交出去的最后
        // 几个事件，见 docs/plugins/on-event.md）就从服务知道的起。
        let mut sent = since.map_or(seq, |s| s.min(seq));
        let (missed, error) = read_events(&self.source, sent, Some(seq));
        for e in &missed {
            let s = e["seq"].as_i64().unwrap_or(sent);
            write_event(stream, s, &e.to_string())?;
            sent = sent.max(s);
        }
        if let Some(e) = error {
            let gap = json!({"since": sent, "message": e});
            write!(stream, "event: gap\ndata: {gap}\n\n")?;
        }
        write!(
            stream,
            "id: {sent}\nevent: hello\ndata: {{\"seq\":{sent}}}\n\n"
        )?;
        write!(stream, "event: state\ndata: {state}\n\n")?;
        stream.flush()?;
        pump(stream, &rx, sent)
    }
}

/// 检测 SSE 对端是否已关闭连接（非阻塞 peek：EOF 或错误即已断开）。
fn peer_closed(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let closed = match stream.peek(&mut [0u8; 1]) {
        Ok(0) => true,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
        Err(_) => true,
        Ok(_) => false,
    };
    let _ = stream.set_nonblocking(false);
    closed
}

/// 把通道里来的推给页面，直到连接断了。
fn pump(stream: &mut TcpStream, rx: &Receiver<Msg>, mut sent: i64) -> io::Result<()> {
    let mut last_write = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(Msg::Event(seq, text)) if seq > sent => {
                write_event(stream, seq, &text)?;
                sent = seq;
                last_write = Instant::now();
            }
            Ok(Msg::Event(..)) => continue,
            Ok(Msg::State(text)) => {
                write!(stream, "event: state\ndata: {text}\n\n")?;
                last_write = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) => {
                if peer_closed(stream) {
                    return Ok(());
                }
                if last_write.elapsed() >= KEEPALIVE {
                    stream.write_all(b": ping\n\n")?;
                    last_write = Instant::now();
                } else {
                    continue;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        stream.flush()?;
    }
}

fn write_event(stream: &mut TcpStream, seq: i64, text: &str) -> io::Result<()> {
    write!(stream, "id: {seq}\nevent: aigit\ndata: {text}\n\n")
}

/// 读序号在 `since` 之后（到 `upto` 为止）的事件，一页页读完。读到一半出错，给出已经读到的
/// 和那句话。
fn read_events(source: &Source, since: i64, upto: Option<i64>) -> (Vec<Value>, Option<String>) {
    let (env, _) = AigitEnv::load_lenient(&source.git);
    let mut out = vec![];
    let mut from = since;
    loop {
        if upto.is_some_and(|u| from >= u) {
            return (out, None);
        }
        let (s, limit) = (from.to_string(), PAGE.to_string());
        let args = ["events", "--since", &s, "--limit", &limit];
        let page = match aigit_json(&source.cwd, &args, source.timeout, &env) {
            Ok(page) => page,
            Err(e) => return (out, Some(e)),
        };
        let list = page["events"].as_array().cloned().unwrap_or_default();
        let n = list.len();
        for e in list {
            let seq = e["seq"].as_i64().unwrap_or(from);
            if upto.is_some_and(|u| seq > u) {
                return (out, None);
            }
            from = from.max(seq);
            out.push(e);
        }
        if n < PAGE {
            return (out, None);
        }
    }
}

/// 快速查一次中心有没有序号大于 `since` 的新事件（供 0 客户端按需刷新兜底，避免等 `events --wait` 轮询间隔）。
fn has_unseen_events(source: &Source, since: i64) -> bool {
    if source.cwd.as_os_str().is_empty() {
        return false;
    }
    let (env, _) = AigitEnv::load_lenient(&source.git);
    let s = since.to_string();
    let Ok(page) = aigit_json(
        &source.cwd,
        &["events", "--since", &s, "--limit", "1"],
        source.timeout,
        &env,
    ) else {
        return false;
    };
    page["events"]
        .as_array()
        .is_some_and(|list| !list.is_empty())
}

/// 比较两份总览时不看生成的时间。
fn strip_time(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(obj) = v.as_object_mut() {
        obj.remove("time");
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_plugin_kit::git::Git;
    use std::path::PathBuf;

    fn test_hub(refresh: Option<Duration>) -> Arc<Hub> {
        let source = Source {
            cwd: PathBuf::new(),
            git: Git {
                common_dir: PathBuf::new(),
                data_dir: PathBuf::new(),
                config_error: None,
            },
            timeout: Duration::from_secs(1),
            landings: 1,
        };
        Arc::new(Hub {
            source,
            refresh,
            inner: Mutex::new(Inner {
                seq: 0,
                state: Arc::new("{}".to_string()),
                clients: vec![],
                next_client: 1,
                dirty: false,
                demand: false,
                round_gen: 0,
                refreshed_at: Instant::now(),
                stopped: false,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
        })
    }

    /// 回归 #35：0 客户端时 `stream()` 刚过 `ensure_fresh()`、`poke()` 进来只记了脏，
    /// 随后客户端注册进来并唤醒拿数据线程；即使 `refresh = 0`（无周期轮询）也不能永久卡住。
    #[test]
    fn poke_between_ensure_fresh_and_stream_register_wakes_runner() {
        let hub = test_hub(None);
        let (done_tx, done_rx) = channel();
        let runner = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                let ran = hub.wait_for_round();
                let _ = done_tx.send(ran);
            })
        };
        // 让拿数据线程先睡在 wait 上，再复现 ensure_fresh 返回 -> poke -> register_client 的交错。
        std::thread::sleep(Duration::from_millis(30));
        hub.ensure_fresh();
        hub.poke();
        let _client = hub.register_client().expect("client registered");
        let woke = done_rx.recv_timeout(Duration::from_secs(2));
        hub.stop();
        runner.join().unwrap();
        assert_eq!(
            woke,
            Ok(true),
            "poke 之后连上来的客户端应唤醒拿数据线程刷新"
        );
    }

    /// 有客户端时来了 `poke()`、最后一个客户端在刷新开始前断开，之后的 `ensure_fresh()`
    /// 仍须看到未刷的变化并按需刷新。
    #[test]
    fn poke_before_last_client_leaves_triggers_ensure_fresh() {
        let hub = test_hub(None);
        {
            let _client = hub.register_client().expect("client registered");
            hub.poke();
        }
        let (done_tx, done_rx) = channel();
        let runner = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                let ran = hub.wait_for_round();
                if ran {
                    hub.finish_round();
                }
                let _ = done_tx.send(ran);
            })
        };
        let fresh = {
            let hub = hub.clone();
            std::thread::spawn(move || hub.ensure_fresh())
        };
        let woke = done_rx.recv_timeout(Duration::from_secs(2));
        hub.stop();
        runner.join().unwrap();
        fresh.join().unwrap();
        assert_eq!(woke, Ok(true), "客户端断开后遗留的 poke 应触发按需刷新");
    }
}
