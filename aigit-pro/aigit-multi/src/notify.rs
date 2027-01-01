//! 每个来源一条订阅。读线程交出验过的快照，常驻程序只在同步轮边界切换快照。
#[cfg(all(test, unix))]
mod backlog;
mod receive;
mod slot;
mod transport;

use crate::daemon_support::log_daemon;
use crate::{CenterConn, Repo, Result, config::Config, refs, remote::RemoteRefs};
pub use aigit_multi_kit::notify::serve;
use aigit_multi_kit::notify::{PROTOCOL, RefWatch, Selection, Subscribe, Tips};
use aigit_plugin_kit::log::Level;
use aigit_plugin_kit::platform::ProcessGroupChild;
use receive::Message;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use transport::Transport;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Poll,
    Connecting,
    Listening,
    Unavailable,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionStatus {
    pub mode: Mode,
    pub incompatible_protocol: Option<u64>,
    pub invalid_batch: bool,
    /// 核对没通过的具体原因。
    pub error: Option<String>,
    /// 正在收的一批从什么时候开始。收得久了才写。
    pub receiving_since: Option<i64>,
}

fn sources(cfg: &Config) -> impl Iterator<Item = &String> {
    cfg.remote
        .iter()
        .chain(cfg.also.iter().filter(|_| cfg.versions))
}

pub(crate) fn report(
    cfg: &Config,
    running: bool,
    state: Option<&crate::state::State>,
) -> (Mode, BTreeMap<String, ConnectionStatus>) {
    if !running || !cfg.notify {
        return (Mode::Poll, BTreeMap::new());
    }
    if let Some(state) = state.filter(|s| !s.subscriptions.is_empty()) {
        return (state.notification, state.subscriptions.clone());
    }
    let starting = ConnectionStatus {
        mode: Mode::Connecting,
        ..Default::default()
    };
    (
        Mode::Connecting,
        sources(cfg)
            .map(|s| (s.clone(), starting.clone()))
            .collect(),
    )
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Delivery {
    pub status: ConnectionStatus,
    pub refs: Option<RemoteRefs>,
    pub drafts: Option<Vec<String>>,
    pub socket: Option<PathBuf>,
}

pub(crate) struct Notifications {
    streams: Vec<Stream>,
    publishing: Option<RefWatch>,
    machine: String,
}

impl Notifications {
    pub fn open(repo: &Repo, cfg: &Config, center: &mut CenterConn) -> Self {
        let mut streams = Vec::new();
        let mut machine = String::new();
        if cfg.notify
            && let Ok(info) = center.main_info(true)
        {
            machine = info.machine.clone();
            for name in sources(cfg) {
                let primary = Some(name) == cfg.remote.as_ref();
                let want = Selection {
                    branch: info.branch.clone(),
                    candidate: (primary && cfg.check.is_some())
                        .then(|| crate::check::branch(&info.machine)),
                    machines: cfg.versions,
                    facts: cfg.versions
                        && cfg
                            .facts
                            .values()
                            .any(|cap| *cap != crate::facts::Capability::Publish),
                    drafts: cfg.versions && cfg.drafts.is_some(),
                };
                let mut stream = Stream {
                    name: name.clone(),
                    want,
                    connection: None,
                    tips: Tips::new(),
                    before: BTreeMap::new(),
                    pushed: BTreeMap::new(),
                    status: ConnectionStatus {
                        mode: Mode::Connecting,
                        ..Default::default()
                    },
                    tries: 0,
                    retry_at: None,
                };
                stream.connect(repo, cfg, &machine);
                streams.push(stream);
            }
        }
        let publishing = (cfg.versions
            && cfg
                .facts
                .values()
                .any(|c| *c != crate::facts::Capability::Receive))
        .then(|| RefWatch::new(&repo.common_dir, &["refs/aigit/facts"]));
        Self {
            streams,
            publishing,
            machine,
        }
    }

    pub fn close(&mut self) {
        self.streams.clear();
    }

    pub fn mode(&self) -> Mode {
        if self.streams.iter().all(|s| s.status.mode == Mode::Poll) {
            return Mode::Poll;
        }
        if self
            .streams
            .iter()
            .any(|s| matches!(s.status.mode, Mode::Unavailable | Mode::Poll))
        {
            return Mode::Unavailable;
        }
        if self
            .streams
            .iter()
            .any(|s| s.status.mode == Mode::Connecting)
        {
            return Mode::Connecting;
        }
        Mode::Listening
    }

    pub fn changed(&mut self, repo: &Repo) -> bool {
        let mut changed = self.publishing.as_mut().is_some_and(RefWatch::changed);
        for stream in &mut self.streams {
            changed |= stream.changed(repo);
        }
        changed
    }

    /// 有一批收了很久、状态里还没写时，返回要写进状态的内容。
    pub fn slow(&mut self) -> Option<(Mode, BTreeMap<String, ConnectionStatus>)> {
        let mut found = false;
        for stream in &mut self.streams {
            found |= stream.note_slow();
        }
        found.then(|| {
            let streams = self.streams.iter();
            let status = streams.map(|s| (s.name.clone(), s.status.clone()));
            (self.mode(), status.collect())
        })
    }

    pub fn on_poll(&mut self, repo: &Repo, cfg: &Config) -> bool {
        let mut started = false;
        for stream in &mut self.streams {
            let due = stream.retry_at.is_none_or(|at| Instant::now() >= at);
            if stream.connection.is_none() && stream.status.mode != Mode::Poll && due {
                stream.connect(repo, cfg, &self.machine);
                started |= stream.connection.is_some();
            }
        }
        started
    }

    pub fn for_round(&mut self, repo: &Repo) -> Repo {
        let mut round = repo.clone();
        for (index, stream) in self.streams.iter_mut().enumerate() {
            stream.changed(repo);
            if let Some(connection) = &mut stream.connection {
                connection.staged = false;
            }
            if index == 0
                && stream.status.mode == Mode::Listening
                && !stream
                    .tracking_matches(repo, &self.machine)
                    .unwrap_or(false)
            {
                stream.reject(repo, "主干跟踪或本机回执和订阅记下的不同".into());
                stream.connection = None;
                stream.tips.clear();
            }
            stream.before.clear();
            round
                .deliveries
                .insert(stream.name.clone(), stream.delivery());
        }
        round
    }

    // 推成到订阅回送之间可能又跑一轮。以刚写下的回执为准，避免用旧值再推一次。
    pub fn pushed(&mut self, repo: &Repo, outcome: &crate::round::RoundOutcome) {
        let Some(primary) = self.streams.first_mut() else {
            return;
        };
        if primary.connection.is_none() {
            return;
        }
        let branch = &primary.want.branch;
        if outcome.pushed_main
            && let Ok(Some(oid)) =
                repo.read_ref(&refs::local_shared_main_ref(&primary.name, branch))
        {
            primary
                .pushed
                .entry(refs::remote_main_ref(branch))
                .or_default()
                .push(oid);
        }
        if outcome.pushed_manifest
            && let Ok(Some(oid)) =
                repo.read_ref(&refs::local_seen_machine_ref(&primary.name, &self.machine))
        {
            primary
                .pushed
                .entry(refs::machine_ref(&self.machine))
                .or_default()
                .push(oid);
        }
    }

    pub fn interval(&self, cfg: &Config, poll_only: bool, deferred: bool) -> Duration {
        let poll = Duration::from_secs(cfg.poll_interval);
        if poll_only {
            return poll;
        }
        if deferred {
            return poll.min(Duration::from_secs(cfg.push_interval.max(1)));
        }
        if self.mode() == Mode::Listening {
            Duration::from_secs(60)
        } else {
            poll
        }
    }
}

struct Stream {
    name: String,
    want: Selection,
    connection: Option<Connection>,
    tips: Tips,
    before: BTreeMap<String, Option<String>>,
    // 每个引用已推成、尚未在订阅中看到的提交，按推送顺序排列。
    pushed: BTreeMap<String, Vec<String>>,
    status: ConnectionStatus,
    // 上次听到远端以后连了几次，最早什么时候再连。
    tries: u32,
    retry_at: Option<Instant>,
}

struct Connection {
    child: ProcessGroupChild,
    transport: Transport,
    events: Receiver<Message>,
    // 等待循环和拿到轮锁后都会检查。每轮每个来源只交一批，含空的首批。
    staged: bool,
    receiving: Arc<AtomicI64>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.child.kill_tree();
    }
}

impl Connection {
    fn open(
        repo: &Repo,
        cfg: &Config,
        name: &str,
        machine: &str,
        request: Subscribe,
    ) -> Result<Self> {
        let mut transport = Transport::new(repo, cfg, name)?;
        let cmd = transport
            .command
            .current_dir(&repo.common_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = ProcessGroupChild::spawn(cmd)?;
        let input = child.take_stdin().expect("subscription input");
        let output = child.take_stdout().expect("subscription output");
        // 每来源一格，无法合并的下一批要等到取件后才能入格、回执。
        let machine = machine.to_owned();
        let (sender, events) = mpsc::sync_channel(1);
        let receiving = Arc::new(AtomicI64::new(0));
        let since = receiving.clone();
        let repo = repo.clone();
        std::thread::spawn(move || {
            let _ = receive::read(repo, input, output, request, sender, since, &machine);
        });
        Ok(Self {
            child,
            transport,
            events,
            staged: false,
            receiving,
        })
    }
}

impl Stream {
    fn connect(&mut self, repo: &Repo, cfg: &Config, machine: &str) {
        self.pushed.clear();
        // 默认就试着订阅，不少远端没有这个入口。照常轮询，连接的间隔逐次加倍。
        let wait = cfg.poll_interval.saturating_mul(1 << self.tries.min(10));
        self.retry_at =
            (self.tries > 0).then(|| Instant::now() + Duration::from_secs(wait.min(300)));
        self.tries += 1;
        let opened =
            receive::baseline(repo, &self.name, &self.want, self.tips.clone()).and_then(|have| {
                self.tips = have.clone();
                Connection::open(
                    repo,
                    cfg,
                    &self.name,
                    machine,
                    Subscribe {
                        protocol: PROTOCOL,
                        want: self.want.clone(),
                        have,
                    },
                )
            });
        match opened {
            Ok(connection) => {
                self.connection = Some(connection);
                self.status.mode = Mode::Connecting;
            }
            Err(e) if e.code == "notify_unsupported" => self.status.mode = Mode::Poll,
            Err(_) => self.status.mode = Mode::Unavailable,
        }
    }

    fn reject(&mut self, repo: &Repo, reason: String) {
        let text = format!(
            "来源 {} 的订阅核对没通过，改用普通拉取：{reason}",
            self.name
        );
        log_daemon(repo, Level::Warn, Some("invalid_batch"), &text);
        self.status = ConnectionStatus {
            mode: Mode::Unavailable,
            invalid_batch: true,
            error: Some(reason),
            ..Default::default()
        };
    }

    fn note_slow(&mut self) -> bool {
        let since = self
            .connection
            .as_ref()
            .map_or(0, |c| c.receiving.load(Ordering::Relaxed));
        let slow = since != 0 && crate::now() - since >= receive::SLOW.as_secs() as i64;
        if !slow || self.status.receiving_since == Some(since) {
            return false;
        }
        self.status.receiving_since = Some(since);
        true
    }

    fn changed(&mut self, repo: &Repo) -> bool {
        let Some(connection) = &mut self.connection else {
            return false;
        };
        if connection.staged {
            return false;
        }
        match connection.events.try_recv() {
            Ok(Message::Update(batch)) => {
                connection.staged = true;
                for (name, change) in batch.take().changes {
                    self.observe(&name, change.old, change.new.as_ref());
                    if let Some(oid) = change.new {
                        self.tips.insert(name, oid);
                    } else {
                        self.tips.remove(&name);
                    }
                }
                self.status = ConnectionStatus {
                    mode: Mode::Listening,
                    ..Default::default()
                };
                (self.tries, self.retry_at) = (0, None);
                true
            }
            Err(TryRecvError::Empty) => false,
            result => {
                let previous = self.status.clone();
                self.status.mode = Mode::Unavailable;
                self.status.receiving_since = None;
                match result {
                    Ok(Message::Incompatible(version)) => {
                        self.status.incompatible_protocol = Some(version)
                    }
                    Ok(Message::Invalid(reason)) => self.reject(repo, reason),
                    _ => {}
                }
                self.connection = None;
                previous != self.status
            }
        }
    }

    fn observe(&mut self, name: &str, old: Option<String>, new: Option<&String>) {
        let mut previous = old;
        if let Some(pending) = self.pushed.get_mut(name) {
            if let Some(index) = pending.iter().position(|oid| Some(oid) == new) {
                // 服务器可能合并多次推送。旧回信只推进连接上的基线，不能覆盖新回执。
                pending.drain(..=index);
                if !pending.is_empty() {
                    return;
                }
                previous = new.cloned();
            }
            self.pushed.remove(name);
        }
        self.before.entry(name.to_owned()).or_insert(previous);
    }

    // 拿到轮锁后再查一次。手动同步可能已经改了主干跟踪或本机回执；
    // 其它机器的 seen 可能来自不同来源，由原有的选单和序号检查处理。
    fn tracking_matches(&self, repo: &Repo, machine: &str) -> Result<bool> {
        let branch = &self.want.branch;
        let main = refs::local_shared_main_ref(&self.name, branch);
        let own = refs::local_seen_machine_ref(&self.name, machine);
        let local = repo.list_refs_many(&[&main, &own])?;
        let matches = |name: String, path: &str| {
            let current = local.get(path);
            let next = self
                .pushed
                .get(&name)
                .and_then(|pending| pending.last())
                .or_else(|| self.tips.get(&name));
            current == next
                || self
                    .before
                    .get(&name)
                    .is_some_and(|old| current == old.as_ref())
        };
        Ok(matches(refs::remote_main_ref(branch), &main)
            && (!self.want.machines || matches(refs::machine_ref(machine), &own)))
    }

    fn delivery(&self) -> Delivery {
        let mut delivery = Delivery {
            status: self.status.clone(),
            ..Default::default()
        };
        if self.status.mode != Mode::Listening {
            return delivery;
        }
        let mut remote = RemoteRefs::default();
        let mut drafts = Vec::new();
        let pushed = self
            .pushed
            .iter()
            .filter_map(|(name, pending)| Some((name, pending.last()?)));
        for (name, oid) in self.tips.iter().chain(pushed) {
            if let Some(branch) = refs::parse_head_ref(name) {
                remote.heads.insert(branch.into(), oid.clone());
            } else if let Some(machine) = refs::parse_machine_ref(name) {
                remote.machines.insert(machine.into(), oid.clone());
            } else if refs::parse_version_ref(name).is_some() {
                drafts.push(name.clone());
            }
        }
        remote.main = remote.heads.get(&self.want.branch).cloned();
        delivery.refs = Some(remote);
        delivery.drafts = self.want.drafts.then_some(drafts);
        delivery.socket = self
            .connection
            .as_ref()
            .and_then(|c| c.transport.socket.clone());
        delivery
    }
}
