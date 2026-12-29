//! 跨机测试请求与回执走独立的双向事实。发起机写请求和停止标记，
//! 运行机写进度和结论，双方只合并对方负责的部分。
mod execute;
mod transfer;

use crate::git::{Repo, short_id};
use crate::records::{Attempt, valid_id};
use crate::{Error, Result, err, now, shared, worker};
use aigit_plugin_kit::{aigit, fsutil, machines};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs};

pub use execute::work;
pub(crate) use execute::{cancelled, check_stop, isolated};
pub use transfer::transfer;
pub(crate) use transfer::{find_attempt, request_log};

const POINT: &str = "aigit-multi.fact.test-jobs";
const ROUTE: &str = "v1:both:test";
const REF: &str = "refs/aigit/facts/test-jobs";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Pending,
    Queued,
    Running,
    Passed,
    Failed,
    NotTested,
    Stopped,
    Interrupted,
}

impl State {
    fn done(self) -> bool {
        !matches!(self, Self::Pending | Self::Queued | Self::Running)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Pending => "待接收",
            Self::Queued => "排队中",
            Self::Running => "运行中",
            Self::Passed => "通过",
            Self::Failed => "失败",
            Self::NotTested => "未测成",
            Self::Stopped => "已停止",
            Self::Interrupted => "运行中断",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    id: String,
    from: String,
    on: String,
    commit: String,
    created: i64,
    all: bool,
    fresh: bool,
    stop_requested: bool,
    state: State,
    started: Option<i64>,
    ended: Option<i64>,
    result: Option<Value>,
    attempts: Vec<Attempt>,
}

impl Job {
    fn text(&self) -> String {
        let state = if self.stop_requested && !self.state.done() {
            "正在请求停止"
        } else {
            self.state.label()
        };
        let mut line = format!(
            "测试 {} 在 {} 测 {}，{state}",
            short_id(&self.id),
            short_id(&self.on),
            short_id(&self.commit)
        );
        if let Some(result) = &self.result {
            if let Some(message) = result["message"].as_str().or(result["notice"].as_str()) {
                line.push_str(&format!("，{message}"));
            }
        }
        line
    }

    fn show(&self) -> Result<(Value, String)> {
        let mut data = serde_json::to_value(self)?;
        data["ok"] = json!(true);
        let mut text = self.text();
        for attempt in &self.attempts {
            text.push_str(&format!(
                "\n  {}  {}  {}",
                attempt.id, attempt.state, attempt.command
            ));
        }
        Ok((data, text))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Inbox {
    jobs: BTreeMap<String, Job>,
    logs: BTreeMap<String, transfer::Request>,
}

fn read(repo: &Repo, oid: &str) -> Result<Inbox> {
    let data = repo.checked(&["cat-file", "blob", oid])?;
    Ok(serde_json::from_slice(&data.stdout)?)
}

fn current(repo: &Repo) -> Result<Inbox> {
    match repo.read_ref(REF)? {
        Some(oid) => read(repo, &oid),
        None => Ok(Inbox::default()),
    }
}

// CLI、同步和后台同时改同一份本机记录。只在读改写期间互斥，锁外执行测试和网络操作。
fn update<T>(repo: &Repo, edit: impl FnOnce(&mut Inbox) -> Result<T>) -> Result<T> {
    let root = repo.state_dir.join("remote");
    fs::create_dir_all(&root)?;
    let _lock = fsutil::lock_exclusive(&root.join("state.lock"))?;
    let previous = repo.read_ref(REF)?;
    let mut data = match previous.as_deref() {
        Some(oid) => read(repo, oid)?,
        None => Inbox::default(),
    };
    let result = edit(&mut data)?;
    let oid = repo
        .run_input(
            &["hash-object", "-w", "--stdin"],
            Some(&serde_json::to_vec(&data)?),
        )?
        .checked(|| "写跨机测试记录".into())?
        .text();
    if previous.as_deref() != Some(&oid) {
        repo.update_ref(REF, &oid)?;
    }
    Ok(result)
}

fn multi(repo: &Repo) -> Result<Value> {
    let Some((true, status)) = aigit::json(&repo.common_dir, &["multi", "machines", "--json"])
    else {
        return err("no_multi", "跨机测试需要多机同步");
    };
    Ok(status)
}

pub fn register(repo: &Repo, enabled: bool) -> Result<bool> {
    if !enabled {
        return repo.unset_local_config(POINT);
    }
    if repo.config_local(POINT)?.as_deref() == Some(ROUTE)
        || repo.config("aigit-multi.remote")?.is_none()
        || !multi(repo).is_ok_and(|s| s["fact_aliases"] == true)
    {
        return Ok(false);
    }
    repo.set_local_config(POINT, ROUTE)?;
    Ok(true)
}

fn target(repo: &Repo, name: &str) -> Result<String> {
    let status = multi(repo)?;
    if status["versions"] != true {
        return err("no_multi", "跨机测试需要启用多机现状单");
    }
    let rows = status["machines"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let selected = machines::resolve(rows, name)?;
    Ok(selected["machine"].as_str().unwrap_or_default().to_owned())
}

pub fn submit(repo: &Repo, name: &str, all: bool, fresh: bool) -> Result<(Value, String)> {
    let on = target(repo, name)?;
    let from = shared::own_machine(repo)?;
    register(repo, true)?;
    if repo.config_local(POINT)?.as_deref() != Some(ROUTE) {
        return err("unsupported", "请更新多机同步程序并运行 aigit test install");
    }
    let commit = repo
        .main_commit()?
        .ok_or_else(|| Error::new("no_main", "主干不存在"))?;
    let root = repo.state_dir.join("remote");
    fs::create_dir_all(&root)?;
    let token = tempfile::Builder::new()
        .prefix("")
        .rand_bytes(32)
        .tempfile_in(root)?;
    let id = token
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let here = from == on;
    let job = Job {
        id,
        from,
        on,
        commit,
        created: now(),
        all,
        fresh,
        stop_requested: false,
        state: if here { State::Queued } else { State::Pending },
        started: None,
        ended: None,
        result: None,
        attempts: Vec::new(),
    };
    update(repo, |data| {
        data.jobs.insert(job.id.clone(), job.clone());
        Ok(())
    })?;
    if here {
        wake(repo, &job.on)?;
    }
    job.show()
}

fn lookup<'a>(data: &'a Inbox, id: &str) -> Result<&'a Job> {
    let mut matches = data.jobs.values().filter(|job| job.id.starts_with(id));
    let Some(job) = matches.next() else {
        return err("unknown_job", "没有这项跨机测试");
    };
    if id.is_empty() || matches.next().is_some() {
        return err("ambiguous_job", "请多写几位测试号");
    }
    Ok(job)
}

pub fn status(repo: &Repo, id: Option<&str>, on: Option<&str>) -> Result<(Value, String)> {
    let data = current(repo)?;
    if let Some(id) = id {
        return lookup(&data, id)?.show();
    }
    let machine = on.map(|name| target(repo, name)).transpose()?;
    let mut jobs: Vec<_> = data
        .jobs
        .values()
        .filter(|j| machine.as_ref().is_none_or(|m| m == &j.on))
        .collect();
    jobs.sort_by_key(|j| std::cmp::Reverse(j.created));
    let text = jobs.iter().map(|j| j.text()).collect::<Vec<_>>().join("\n");
    Ok((json!({"ok":true,"jobs":jobs}), text))
}

pub fn stop(repo: &Repo, id: &str) -> Result<(Value, String)> {
    let me = shared::own_machine(repo)?;
    let job = update(repo, |data| {
        let id = lookup(data, id)?.id.clone();
        let job = data.jobs.get_mut(&id).unwrap();
        if job.from != me {
            return err("not_requester", "请从发起这项测试的机器停止它");
        }
        if !job.state.done() {
            job.stop_requested = true;
        }
        Ok(job.clone())
    })?;
    if job.on == me {
        wake(repo, &me)?;
    }
    job.show()
}

fn merge(data: &mut Inbox, me: &str, from: &str, incoming: Inbox) {
    for (id, mut job) in incoming.jobs {
        if id != job.id || !valid_id(&id) {
            continue;
        }
        if job.from == from && job.on == me {
            if let Some(existing) = data.jobs.get_mut(&id) {
                if existing.from == from {
                    existing.stop_requested |= job.stop_requested;
                }
            } else if !job.state.done() {
                job.state = State::Queued;
                data.jobs.insert(id, job);
            }
        } else if job.from == me
            && job.on == from
            && let Some(existing) = data.jobs.get_mut(&id)
            && existing.on == from
            && !existing.state.done()
            && (existing.state != State::Running || job.state != State::Queued)
        {
            job.stop_requested |= existing.stop_requested;
            *existing = job;
        }
    }
    transfer::merge(data, me, from, incoming.logs);
}

pub fn receive(repo: &Repo, request: &Value) -> Result<Value> {
    if request["protocol"] != 1 || request["op"] != "receive" {
        return err("protocol", "需要 multi-facts v1 receive");
    }
    let me = shared::own_machine(repo)?;
    let mut incoming = Vec::new();
    for (from, oid) in request["sources"].as_object().into_iter().flatten() {
        if let Some(oid) = oid.as_str() {
            incoming.push((from, read(repo, oid)?));
        }
    }
    if !incoming.is_empty() {
        update(repo, |data| {
            for (from, entries) in incoming {
                merge(data, &me, from, entries);
            }
            Ok(())
        })?;
    }
    wake(repo, &me)?;
    Ok(json!({"ok":true,"protocol":1,"op":"receive","result":{}}))
}

pub fn tick(repo: &Repo) -> Result<()> {
    if aigit_plugin_kit::daemon::is_registered(repo, crate::NAME)? {
        register(repo, true)?;
        if repo.read_ref(REF)?.is_some() {
            wake(repo, &shared::own_machine(repo)?)?;
        }
    }
    Ok(())
}

fn wake(repo: &Repo, me: &str) -> Result<()> {
    let data = current(repo)?;
    let mut run = false;
    for job in data.jobs.values().filter(|j| j.on == me && !j.state.done()) {
        if job.stop_requested {
            execute::signal(repo, job)?;
        }
        run = true;
    }
    let root = repo.state_dir.join("remote");
    if run && !crate::state::is_worker_locked(&root)? {
        worker::spawn_background(repo, &root, "_remote-tests")?;
    }
    let logs = root.join("logs");
    if data.logs.values().any(|r| r.ready(me)) && !crate::state::is_worker_locked(&logs)? {
        worker::spawn_background(repo, &logs, "_remote-logs")?;
    }
    Ok(())
}
