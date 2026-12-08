//! 服务的中间：记着看到第几个事件、现在的总览，把变化推给连着的页面。
//!
//! 一个线程负责拿数据：被叫醒（`on-event` 敲门）或到了 `aigit-web.refresh` 秒，就按序号
//! 读新事件、一个个推出去，再重新整理总览，变了就推。页面用 SSE 连着：事件带 `id`（aigit
//! 的事件序号），断线重连时浏览器带上最后一个，服务从中心补上中间的事件，不丢不重；
//! 服务重启过也一样，因为事件存在中心里，不在服务里。

use crate::fetch::{Cache, Source, aigit_json};
use crate::view;
use serde_json::{Value, json};
use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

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
    clients: Vec<Sender<Msg>>,
    poked: bool,
}

pub struct Hub {
    source: Source,
    refresh: Option<Duration>,
    inner: Mutex<Inner>,
    wake: Condvar,
}

impl Hub {
    /// 从中心现在的最后一个事件起看，先整理一遍总览。
    pub fn new(source: Source, refresh: u64) -> crate::Result<(Arc<Self>, Cache)> {
        let listed = aigit_json(&source.cwd, &["plugin", "ls"], source.timeout)
            .map_err(|e| crate::Error::new("aigit", e))?;
        let seq = listed["last_event"].as_i64().unwrap_or(0);
        let mut cache = Cache::default();
        let state = Self::snapshot(&source, &mut cache, seq, vec![]);
        let hub = Arc::new(Self {
            source,
            refresh: (refresh > 0).then(|| Duration::from_secs(refresh)),
            inner: Mutex::new(Inner {
                seq,
                state: Arc::new(state.to_string()),
                clients: vec![],
                poked: false,
            }),
            wake: Condvar::new(),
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

    /// 现在的总览。
    pub fn state(&self) -> Arc<String> {
        self.lock().state.clone()
    }

    /// 推出去的最后一个事件的序号和连着的页面数。
    pub fn health(&self) -> (i64, usize) {
        let inner = self.lock();
        (inner.seq, inner.clients.len())
    }

    /// 有新事件了（`on-event` 敲门）：叫醒拿数据的线程。
    pub fn poke(&self) {
        self.lock().poked = true;
        self.wake.notify_all();
    }

    /// 拿数据的线程：一直跑到进程结束。
    pub fn run(self: &Arc<Self>, mut cache: Cache) {
        loop {
            {
                let mut inner = self.lock();
                while !inner.poked {
                    match self.refresh {
                        Some(d) => {
                            let (guard, timeout) = self
                                .wake
                                .wait_timeout(inner, d)
                                .unwrap_or_else(|e| e.into_inner());
                            inner = guard;
                            if timeout.timed_out() {
                                break;
                            }
                        }
                        None => inner = self.wake.wait(inner).unwrap_or_else(|e| e.into_inner()),
                    }
                }
            }
            std::thread::sleep(SETTLE);
            self.lock().poked = false;
            self.round(&mut cache);
        }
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
        let errors = error
            .map(|e| json!({"what": "events", "message": e}))
            .into_iter()
            .collect();
        let state = Self::snapshot(&self.source, cache, seq, errors);
        let text = state.to_string();
        let changed = {
            let old: Value = serde_json::from_str(&self.lock().state).unwrap_or(Value::Null);
            strip_time(&old) != strip_time(&state)
        };
        if changed {
            let text = Arc::new(text);
            self.lock().state = text.clone();
            self.broadcast(Msg::State(text), None);
        }
    }

    fn broadcast(&self, msg: Msg, seq: Option<i64>) {
        let mut inner = self.lock();
        if let Some(seq) = seq {
            inner.seq = inner.seq.max(seq);
        }
        inner.clients.retain(|tx| tx.send(msg.clone()).is_ok());
    }

    /// 一个页面连上来推送：先补上 `since` 之后的事件，再给现在的总览，然后有什么推什么。
    pub fn stream(&self, stream: &mut TcpStream, since: Option<i64>) -> io::Result<()> {
        let (tx, rx) = channel();
        let (seq, state) = {
            let mut inner = self.lock();
            inner.clients.push(tx);
            (inner.seq, inner.state.clone())
        };
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\
                    Cache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: keep-alive\r\n\r\n";
        stream.write_all(head.as_bytes())?;
        stream.write_all(b"retry: 2000\n\n")?;
        // 浏览器记住的序号：没给就从现在起。比服务知道的还大（中心丢了还没交出去的最后
        // 几个事件，见 docs/plugins/README.md）就从服务知道的起。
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

/// 把通道里来的推给页面，直到连接断了。
fn pump(stream: &mut TcpStream, rx: &Receiver<Msg>, mut sent: i64) -> io::Result<()> {
    loop {
        match rx.recv_timeout(KEEPALIVE) {
            Ok(Msg::Event(seq, text)) if seq > sent => {
                write_event(stream, seq, &text)?;
                sent = seq;
            }
            Ok(Msg::Event(..)) => continue,
            Ok(Msg::State(text)) => write!(stream, "event: state\ndata: {text}\n\n")?,
            Err(RecvTimeoutError::Timeout) => stream.write_all(b": ping\n\n")?,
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
    let mut out = vec![];
    let mut from = since;
    loop {
        if upto.is_some_and(|u| from >= u) {
            return (out, None);
        }
        let (s, limit) = (from.to_string(), PAGE.to_string());
        let args = ["events", "--since", &s, "--limit", &limit];
        let page = match aigit_json(&source.cwd, &args, source.timeout) {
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

/// 比较两份总览时不看生成的时间。
fn strip_time(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(obj) = v.as_object_mut() {
        obj.remove("time");
    }
    v
}
