//! 只交换尝试号和传输进度。运行机按需发布日志，发起机按测试记录验证原始字节。
use super::{Inbox, current, register, update};
use crate::git::Repo;
use crate::records::{self, Attempt, valid_id};
use crate::state::WorkerLock;
use crate::{Result, err, shared};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Request {
    from: String,
    on: String,
    attempt: String,
    published: bool,
    downloaded: bool,
    error: Option<String>,
}

impl Request {
    pub(super) fn ready(&self, me: &str) -> bool {
        self.error.is_none()
            && !self.downloaded
            && (self.on == me && !self.published || self.from == me && self.published)
    }
}

pub(crate) fn find_attempt(repo: &Repo, id: &str) -> Result<Option<(Attempt, String)>> {
    for job in current(repo)?.jobs.into_values() {
        if let Some(attempt) = job.attempts.into_iter().find(|a| a.id == id) {
            return Ok(Some((attempt, job.on)));
        }
    }
    Ok(None)
}

pub(crate) fn request_log(repo: &Repo, runner: &str, id: &str) -> Result<Value> {
    register(repo, true)?;
    if repo.config_local(super::POINT)?.as_deref() != Some(super::ROUTE) {
        return err(
            "log_unavailable",
            "请在运行机执行 aigit test log <尝试号> --publish",
        );
    }
    let from = shared::own_machine(repo)?;
    let key = format!("{from}/{id}");
    let error = update(repo, |data| {
        let row = data.logs.entry(key).or_insert_with(|| Request {
            from,
            on: runner.into(),
            attempt: id.into(),
            published: false,
            downloaded: false,
            error: None,
        });
        row.downloaded = false;
        Ok(row.error.clone())
    })?;
    if let Some(message) = error {
        return err("log_unavailable", message);
    }
    err(
        "log_pending",
        format!("已请求运行机发布日志，同步后会自动下载，再运行 aigit test log {id} 可查看路径"),
    )
}

pub(super) fn merge(data: &mut Inbox, me: &str, from: &str, incoming: BTreeMap<String, Request>) {
    for (key, request) in incoming {
        if !valid_id(&request.attempt) || key != format!("{}/{}", request.from, request.attempt) {
            continue;
        }
        if request.from == from && request.on == me {
            data.logs.entry(key).or_insert(request);
        } else if request.from == me
            && request.on == from
            && let Some(row) = data.logs.get_mut(&key)
            && row.on == from
            && !row.published
        {
            row.published = request.published;
            row.error = request.error;
        }
    }
}

pub fn transfer(repo: &Repo) -> Result<()> {
    let me = shared::own_machine(repo)?;
    let root = repo.state_dir.join("remote/logs");
    let Some(_lock) = WorkerLock::try_acquire(&root)? else {
        return Ok(());
    };
    let mut handled = std::collections::BTreeSet::new();
    loop {
        let next = current(repo)?
            .logs
            .into_iter()
            .find(|(key, r)| !handled.contains(key) && r.ready(&me));
        let Some((key, request)) = next else { break };
        let publish = request.on == me;
        let action = records::log(repo, &request.attempt, publish);
        update(repo, |data| {
            let row = data.logs.get_mut(&key).unwrap();
            match action {
                Ok(_) if publish => row.published = true,
                Ok(_) => row.downloaded = true,
                Err(error) if matches!(error.code.as_ref(), "unknown_attempt" | "log_mismatch") => {
                    row.error = Some(error.message)
                }
                Err(error) => aigit_plugin_kit::warn!(code = error.code, "aigit-test: {error}"),
            }
            Ok(())
        })?;
        handled.insert(key);
    }
    Ok(())
}
