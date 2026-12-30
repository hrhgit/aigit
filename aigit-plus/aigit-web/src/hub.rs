//! 服务的中间：记着看到第几个事件、现在的总览，把变化推给连着的页面。
//!
//! 一个线程负责拿数据：被事件监听线程（`aigit events --wait`）叫醒或到了 `aigit-web.refresh` 秒，
//! 就按序号读新事件，再重新整理总览。没有页面连着时两样都停。页面连着时，每秒还检查插件快照。页面用 SSE 连着：事件带 `id`（aigit
//! 的事件序号），断线重连时浏览器带上最后一个，服务从中心补上中间的事件，不丢不重；
//! 服务重启过也一样，因为事件存在中心里，不在服务里。

use crate::fetch::{Cache, PluginState, Source, aigit_json};
use crate::view;
use crate::work;
use aigit_web_kit::sse::{KEEPALIVE, peer_closed, start, write_work};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// 一次读多少个事件。
const PAGE: usize = 1000;
/// 被叫醒后再等一会儿，把一阵连着来的事件合成一次。
const SETTLE: Duration = Duration::from_millis(150);
const SNAPSHOT_POLL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refresh {
    Full,
    Snapshots,
}

/// 推给页面的一条。
#[derive(Clone)]
enum Msg {
    Event(i64, Arc<String>),
    State(Arc<String>),
    /// 工作记录变了：只说第几版，内容由页面来取。
    Work(u64),
}

struct Inner {
    /// 推出去的最后一个事件的序号。
    seq: i64,
    /// 现在的总览（JSON 文字）。
    state: Arc<String>,
    /// 现在的工作记录（JSON 文字）、它是第几版、本机请求的全文。
    work: Arc<String>,
    work_rev: u64,
    turns: Arc<Value>,
    clients: Vec<(u64, Sender<Msg>)>,
    next_client: u64,
    /// 有事件敲门（`poke`）还没被拿数据线程刷掉：有页面连着时叫醒它刷，0 个页面连着时留给
    /// 下次页面连上来或查 `/api/state` 时补刷。
    dirty: bool,
    /// 有 HTTP/SSE 请求要求后台刷新。
    demand: bool,
    refreshing: bool,
    refreshed_at: Instant,
    stopped: bool,
}

pub struct Hub {
    source: Source,
    refresh: Option<Duration>,
    inner: Mutex<Inner>,
    wake: Condvar,
}

struct ClientGuard<'a> {
    hub: &'a Hub,
    id: u64,
}

/// 一个页面连上来时给它的：名额、推送的口子、现在的序号、总览、工作记录是第几版。
type Joined<'a> = (ClientGuard<'a>, Receiver<Msg>, i64, Arc<String>, u64);

impl Drop for ClientGuard<'_> {
    fn drop(&mut self) {
        let mut inner = self.hub.lock();
        inner.clients.retain(|(id, _)| *id != self.id);
    }
}

impl Hub {
    /// 从中心现在的最后一个事件起看，首份总览由后台线程整理。
    pub fn new(source: Source, refresh: u64) -> crate::Result<(Arc<Self>, Cache)> {
        let seq = aigit_plugin_kit::center::last_event(&source.cwd)?;
        let loading = Arc::new(
            json!({"ok":true, "loading":true, "seq":seq, "repo":source.cwd.to_string_lossy()})
                .to_string(),
        );
        let hub = Arc::new(Self {
            source,
            refresh: (refresh > 0).then(|| Duration::from_secs(refresh)),
            inner: Mutex::new(Inner {
                seq,
                state: loading.clone(),
                work: loading,
                work_rev: 0,
                turns: Arc::new(Value::Null),
                clients: vec![],
                next_client: 1,
                dirty: false,
                demand: true,
                refreshing: false,
                refreshed_at: Instant::now(),
                stopped: false,
            }),
            wake: Condvar::new(),
        });
        Ok((hub, Cache::default()))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 在哪里、怎么跑命令：动手的接口也用它。
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// 页面先读上次的结果。需要重看时叫醒后台线程。
    fn request_refresh(&self, inner: &mut Inner) {
        // 没有页面连着时不监听事件，也就不知道有没有变：隔了一会儿再来读就重看一次。
        let fresh_for = self.refresh.unwrap_or(SNAPSHOT_POLL).min(SNAPSHOT_POLL);
        let expired = !inner.refreshing
            && inner.clients.is_empty()
            && inner.refreshed_at.elapsed() >= fresh_for;
        if !inner.stopped && (inner.dirty || expired) {
            inner.demand = true;
            self.wake.notify_all();
        }
    }

    /// 最近一次整理好的总览。
    pub fn state(&self) -> Arc<String> {
        let mut inner = self.lock();
        self.request_refresh(&mut inner);
        inner.state.clone()
    }

    /// 现在的工作记录。
    pub fn work(&self) -> Arc<String> {
        let mut inner = self.lock();
        self.request_refresh(&mut inner);
        inner.work.clone()
    }

    /// 本机一次请求的全文。
    pub fn turn(&self, agent: &str, session: &str, start: i64) -> Option<Value> {
        let turns = self.lock().turns.clone();
        let hit = |t: &&Value| {
            t["start"].as_i64() == Some(start) && t["agent"] == agent && t["session"] == session
        };
        turns.as_array()?.iter().find(hit).cloned()
    }

    /// 推出去的最后一个事件的序号和连着的页面数。
    pub fn health(&self) -> (i64, usize) {
        let inner = self.lock();
        (inner.seq, inner.clients.len())
    }

    /// 等到有页面连着。服务被叫停时返回 false。
    pub fn wait_for_viewer(&self) -> bool {
        let mut inner = self.lock();
        while !inner.stopped && inner.clients.is_empty() {
            inner = self.wake.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
        !inner.stopped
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
    }

    /// 拿数据的线程：一直跑到被叫停。
    pub fn run(self: &Arc<Self>, mut cache: Cache) {
        while let Some(refresh) = self.wait_for_round() {
            match refresh {
                Refresh::Full => self.round(&mut cache, None),
                Refresh::Snapshots => {
                    if let Some(plugins) = self.source.poll_plugins(&mut cache) {
                        self.round(&mut cache, Some(plugins));
                    }
                }
            }
            self.finish_round(refresh);
        }
    }

    fn finish_round(&self, refresh: Refresh) {
        let mut inner = self.lock();
        if refresh == Refresh::Full {
            inner.refreshed_at = Instant::now();
        }
        inner.refreshing = false;
    }

    /// 等到该刷新时返回要做的事，服务被叫停时返回 None。
    fn wait_for_round(&self) -> Option<Refresh> {
        let immediate = {
            let mut inner = self.lock();
            loop {
                if inner.stopped {
                    return None;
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
                    let remaining = d.saturating_sub(inner.refreshed_at.elapsed());
                    if remaining.is_zero() {
                        break true;
                    }
                    let (guard, timeout) = self
                        .wake
                        .wait_timeout(inner, remaining.min(SNAPSHOT_POLL))
                        .unwrap_or_else(|e| e.into_inner());
                    inner = guard;
                    if timeout.timed_out()
                        && inner.refreshed_at.elapsed() < d
                        && !inner.clients.is_empty()
                        && !inner.stopped
                        && !inner.demand
                        && !inner.dirty
                    {
                        inner.refreshing = true;
                        return Some(Refresh::Snapshots);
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
                return None;
            }
        }
        let mut inner = self.lock();
        if inner.stopped {
            return None;
        }
        inner.dirty = false;
        inner.demand = false;
        inner.refreshing = true;
        Some(Refresh::Full)
    }

    /// 读新事件、推出去，再重新整理总览。
    fn round(&self, cache: &mut Cache, plugins: Option<BTreeMap<String, PluginState>>) {
        let from = self.lock().seq;
        let (events, error) = read_events(&self.source, from, None);
        let mut seq = from;
        for e in &events {
            seq = e["seq"].as_i64().unwrap_or(seq);
            self.broadcast(Msg::Event(seq, Arc::new(e.to_string())), Some(seq));
        }
        let raw = self.source.fetch(cache, plugins);
        let now = crate::now();
        let mut state = view::build(&raw, now);
        state["seq"] = json!(seq);
        state["repo"] = json!(self.source.cwd.to_string_lossy());
        if let Some(list) = state["errors"].as_array_mut() {
            list.extend(error.map(|e| json!({"what": "events", "message": e})));
        }
        let next_cmp = strip_time(&state);
        let changed = cache.comparable.as_ref() != Some(&next_cmp);
        if changed {
            cache.comparable = Some(next_cmp);
            let text = Arc::new(state.to_string());
            self.lock().state = text.clone();
            self.broadcast(Msg::State(text), None);
        }
        let work = work::snapshot(
            &self.source,
            &mut cache.work,
            &raw,
            &state,
            now,
            from,
            &events,
        );
        let next_work = strip_time(&work.view);
        let update = (cache.work_comparable.as_ref() != Some(&next_work)).then(|| {
            cache.work_comparable = Some(next_work);
            Arc::new(work.view.to_string())
        });
        let rev = {
            let mut inner = self.lock();
            // 请求全文变了时，总表里的开头可能仍然一样。
            inner.turns = work.turns;
            update.map(|text| {
                inner.work = text;
                inner.work_rev += 1;
                inner.work_rev
            })
        };
        if let Some(rev) = rev {
            self.broadcast(Msg::Work(rev), None);
        }
    }

    fn broadcast(&self, msg: Msg, seq: Option<i64>) {
        let mut inner = self.lock();
        if let Some(seq) = seq {
            inner.seq = inner.seq.max(seq);
        }
        inner.clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
    }

    fn register_client(&self) -> Option<Joined<'_>> {
        let (tx, rx) = channel();
        let (id, seq, state, rev) = {
            let mut inner = self.lock();
            if inner.stopped {
                return None;
            }
            self.request_refresh(&mut inner);
            let id = inner.next_client;
            inner.next_client += 1;
            let was_empty = inner.clients.is_empty();
            inner.clients.push((id, tx));
            if was_empty {
                self.wake.notify_all();
            }
            (id, inner.seq, inner.state.clone(), inner.work_rev)
        };
        Some((ClientGuard { hub: self, id }, rx, seq, state, rev))
    }

    /// 一个页面连上来推送：先补上 `since` 之后的事件，再给现在的总览，然后有什么推什么。
    pub fn stream(&self, stream: &mut TcpStream, since: Option<i64>) -> io::Result<()> {
        let Some((_guard, rx, seq, state, rev)) = self.register_client() else {
            return Ok(());
        };
        start(stream)?;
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
        write_work(stream, rev)?;
        stream.flush()?;
        pump(stream, &rx, sent)
    }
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
            Ok(Msg::Work(rev)) => {
                write_work(stream, rev)?;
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
    let mut events = Vec::new();
    let error = visit_events(source, since, upto, |e| events.push(e));
    (events, error)
}

pub(crate) fn visit_events(
    source: &Source,
    since: i64,
    upto: Option<i64>,
    mut visit: impl FnMut(Value),
) -> Option<String> {
    let mut from = since;
    loop {
        if upto.is_some_and(|u| from >= u) {
            return None;
        }
        let size = upto.map_or(PAGE, |last| PAGE.min((last - from) as usize));
        let (s, limit) = (from.to_string(), size.to_string());
        let args = ["events", "--since", &s, "--limit", &limit];
        let mut page = match aigit_json(&source.cwd, &args, source.timeout) {
            Ok(page) => page,
            Err(e) => return Some(e),
        };
        let Value::Array(list) = page["events"].take() else {
            return None;
        };
        let n = list.len();
        for e in list {
            let seq = e["seq"].as_i64().unwrap_or(from);
            if upto.is_some_and(|u| seq > u) {
                return None;
            }
            from = from.max(seq);
            visit(e);
        }
        if n < size {
            return None;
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

#[cfg(test)]
mod tests;
