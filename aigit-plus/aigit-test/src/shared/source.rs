//! 由哪台机器跑主干测试，以及换了以后本机的收发登记怎么跟上。

use super::{PENDING_FACT, REF};
use crate::config::Config;
use crate::deliver;
use crate::git::Repo;
use crate::state::{StateDb, WorkerLock};
use crate::{Result, err, notify};
use aigit_plugin_kit::{center, fsutil, settings};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::PathBuf;

const RECEIVE: &str = "v1:receive";
const PUBLISH: &str = "v1:publish";
const POINT: &str = "aigit-multi.fact.test";
const ENVIRONMENT: &str = "aigit-test.environment";
const RUNNER: &str = "aigit-test.runner";
pub(crate) fn parse_runner(value: &str) -> Result<Option<String>> {
    match value {
        "local" => Ok(None),
        "self" => Ok(Some(value.into())),
        id if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Ok(Some(id.to_ascii_lowercase()))
        }
        _ => err(
            "config",
            "aigit-test.runner 需要 self、local 或运行机的完整 32 位机器号",
        ),
    }
}

pub(crate) fn own_machine(repo: &Repo) -> Result<String> {
    let said = center::request(&repo.common_dir, &json!({"op": "main"}))?;
    Ok(said["machine"].as_str().unwrap_or_default().into())
}

/// `aigit test install --runner`。仓库统一管设置时改仓库里的，对所有机器生效。
pub fn configure(repo: &Repo, runner: &str, environment: Option<&str>) -> Result<bool> {
    let selected = parse_runner(runner)?;
    if environment.is_some_and(|env| env.trim().is_empty() || selected.is_none()) {
        return err("config", "--environment 需要非空标签，且只用于共享主干测试");
    }
    if selected.is_some() && !repo.config_bool("aigit-multi.versions", true)? {
        return err(
            "config",
            "本仓库只共用主干。共享测试需要能收发现状单，请先核对 aigit multi status",
        );
    }
    let wanted = [
        (RUNNER, selected.as_deref()),
        (ENVIRONMENT, selected.as_ref().and(environment)),
    ];
    if settings::managed(repo)? {
        let mut changed = false;
        for (key, value) in wanted {
            let said = settings::change(&repo.common_dir, key, value.as_slice())?;
            changed |= said["changed"] == true;
        }
        return Ok(refresh(repo)? || changed);
    }
    // 沿用前台结算锁，避免旧轮次在切换后又投递。
    let _lock = WorkerLock::acquire_blocking(&repo.state_dir)?;
    let mut changed = false;
    for (key, value) in wanted {
        changed |= set_local(repo, key, value)?;
    }
    Ok(follow(repo, &Config::load(repo)?)? || changed)
}

fn set_local(repo: &Repo, key: &str, wanted: Option<&str>) -> Result<bool> {
    if repo.config_local(key)?.as_deref() == wanted {
        return Ok(false);
    }
    match wanted {
        Some(value) => repo.set_local_config(key, value)?,
        None => {
            repo.unset_local_config(key)?;
        }
    }
    Ok(true)
}

/// 本机的收发登记是照哪台运行机、哪个环境做的。
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Source {
    runner: Option<String>,
    environment: String,
}

impl Source {
    fn wanted(config: &Config) -> Self {
        Self {
            runner: config.runner.clone(),
            // 各测各的时，环境不影响收发。
            environment: match config.runner {
                Some(_) => config.environment.clone(),
                None => String::new(),
            },
        }
    }

    fn path(repo: &Repo) -> PathBuf {
        repo.state_dir.join("shared.json")
    }

    fn applied(repo: &Repo) -> Self {
        let bytes = std::fs::read(Self::path(repo)).unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// 登记到多机的能力：运行机只发，别的机器只收。
    fn capability(&self) -> Option<&'static str> {
        self.runner.as_deref().map(|id| match id {
            "self" => PUBLISH,
            _ => RECEIVE,
        })
    }
}

/// 设置里的运行机换了，本机的收发登记还没跟上。
pub(crate) fn behind(repo: &Repo, config: &Config) -> Result<bool> {
    let wanted = Source::wanted(config);
    Ok(Source::applied(repo) != wanted
        || repo.config_local(POINT)?.as_deref() != wanted.capability())
}

/// 让收发登记跟上设置，先撤掉上一来源送出的话。要拿着 [`WorkerLock`] 调。
pub(crate) fn follow(repo: &Repo, config: &Config) -> Result<bool> {
    if !behind(repo, config)? {
        return Ok(false);
    }
    switch(repo, &Source::wanted(config))
}

/// 同 [`follow`]，自己拿锁。
pub fn refresh(repo: &Repo) -> Result<bool> {
    if !behind(repo, &Config::load(repo)?)? {
        return Ok(false);
    }
    let _lock = WorkerLock::acquire_blocking(&repo.state_dir)?;
    follow(repo, &Config::load(repo)?)
}

/// 卸载：撤掉本机的收发登记，本机写过的运行机也去掉。仓库里定的不动。
pub fn leave(repo: &Repo) -> Result<bool> {
    let _lock = WorkerLock::acquire_blocking(&repo.state_dir)?;
    let mut changed = switch(repo, &Source::default())?;
    for key in [RUNNER, ENVIRONMENT] {
        changed |= set_local(repo, key, None)?;
    }
    Ok(changed)
}

fn switch(repo: &Repo, wanted: &Source) -> Result<bool> {
    let changed_source = Source::applied(repo) != *wanted;
    let was_receiver = repo.config_local(POINT)?.as_deref() == Some(RECEIVE);
    if changed_source && was_receiver {
        let dir = repo.state_dir.join("received");
        if dir.join("state.db").is_file() {
            discard_received(repo, &StateDb::open(&dir)?)?;
        }
    } else if wanted.capability() == Some(RECEIVE)
        && !was_receiver
        && let Some(db) = StateDb::open_if_exists(&repo.state_dir)?
    {
        clear_notifications(repo, &db)?;
    }
    // 一份还没有状态库的目录里没有要撤的。
    if changed_source && StateDb::open_if_exists(&repo.state_dir)?.is_some() {
        StateDb::open(&repo.state_dir)?
            .conn()
            .execute("DELETE FROM meta WHERE key=?1", [PENDING_FACT])?;
    }
    let mut changed = set_local(repo, POINT, wanted.capability())?;
    if (changed_source || wanted.capability() != Some(PUBLISH)) && repo.read_ref(REF)?.is_some() {
        repo.delete_ref(REF)?;
        changed = true;
    }
    // 最后才记下：中途停了，下次从头再做一遍。
    if changed_source {
        let bytes = serde_json::to_vec_pretty(wanted)?;
        fsutil::write_atomic(&Source::path(repo), &bytes, false, false)?;
        changed = true;
    }
    Ok(changed)
}

fn clear_notifications(repo: &Repo, db: &StateDb) -> Result<()> {
    let mut keys = BTreeSet::new();
    for tell in db.list_tells()? {
        keys.insert((tell.target_dir, tell.tell_key));
    }
    for alarm in db.list_gone_alarms(0)? {
        if let Some(dir) = alarm.told_dir {
            keys.insert((dir, notify::gone_key(&alarm.display_name)));
        }
    }
    for pending in deliver::list_pending_tells(db)? {
        keys.insert((pending.target_dir, pending.tell_key));
    }
    for (dir, key) in keys {
        let _ = notify::clear_key(repo, &dir, &key);
    }
    Ok(())
}

/// 仅在接收库上撤下旧快照。下次接入即使还是同一提交，也由最新的归属机单子重新结算。
pub(super) fn discard_received(repo: &Repo, db: &StateDb) -> Result<()> {
    clear_notifications(repo, db)?;
    let tx = db.immediate_tx()?;
    tx.execute_batch(
        "DELETE FROM block_state;
         DELETE FROM failures;
         DELETE FROM tells;
         DELETE FROM held_tells;
         DELETE FROM gone_alarms;
         DELETE FROM pending_tells;
         DELETE FROM meta WHERE key <> 'format' AND key NOT LIKE 'history/%' AND key NOT LIKE 'sequence/%';",
    )?;
    tx.commit()?;
    Ok(())
}
