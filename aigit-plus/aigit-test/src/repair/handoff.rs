use super::{PREFIX, Repair, author, directory, load, save, wake};
use crate::config::Config;
use crate::git::Repo;
use crate::state::{StateDb, WorkerLock};
use crate::{Result, err, now};
use aigit_plugin_kit::center;
use aigit_plugin_kit::tell::{
    TellAction, TellOutcome, TellRecipient, TellReq, TellTarget, send_tell,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Handoff {
    pub key: String,
    pub text: String,
    pub paths: Vec<String>,
    #[serde(default)]
    pub verifying: bool,
    #[serde(default)]
    pub joined: BTreeSet<String>,
    #[serde(default)]
    pub waiting: BTreeSet<String>,
    pub checked: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after: Option<String>,
}

impl Handoff {
    pub(super) fn active(&self, repo: &Repo, main: &str) -> Result<bool> {
        match &self.after {
            Some(commit) => repo.is_ancestor(commit, main),
            None => Ok(true),
        }
    }
}

#[derive(Deserialize)]
struct Open {
    version: u32,
    origin: String,
    #[serde(flatten)]
    handoff: Handoff,
}

#[derive(Deserialize)]
struct Close {
    version: u32,
    key: String,
    #[serde(default)]
    abandoned: bool,
}

fn validate(version: u32, key: &str) -> Result<()> {
    if version != 1 {
        return err("protocol", "修复交接需要 version 1");
    }
    if key.trim().is_empty() {
        return err("repair_key", "修复交接缺少编号");
    }
    Ok(())
}

pub fn open(repo: &Repo, request: Value) -> Result<Value> {
    let Open {
        version,
        origin,
        handoff,
    } = serde_json::from_value(request)?;
    validate(version, &handoff.key)?;
    for commit in std::iter::once(&origin).chain(handoff.after.iter()) {
        if repo.commit(commit)?.as_ref() != Some(commit) {
            return err("repair_commit", "修复交接需要本地完整提交号");
        }
    }
    let lock = WorkerLock::acquire_blocking(&directory(repo))?;
    let mut jobs = load(repo)?;
    if jobs.iter().any(|(id, job)| {
        id != &origin
            && job
                .handoff
                .as_ref()
                .is_some_and(|old| old.key == handoff.key)
    }) {
        return err("repair_key", "同一修复编号已用于另一个来源");
    }
    let job = jobs
        .entry(origin.clone())
        .or_insert_with(|| Repair::new(origin, false, now()));
    if let Some(old) = &job.handoff {
        if old.key != handoff.key {
            return err("repair_owned", "同一来源已有交接中的修复");
        }
        if job.resolved {
            return Ok(json!({"ok":true,"dirs":[]}));
        }
    }
    let mut dirs: BTreeSet<_> = author::destination(repo, &job.origin)
        .map(|(dir, _)| dir)
        .into_iter()
        .collect();
    dirs.extend(job.tell_dir.iter().cloned());
    if let Some(card) = &job.card
        && let Some(dir) = read_card(repo, card)?["dir"]
            .as_str()
            .filter(|dir| !dir.is_empty())
    {
        dirs.insert(dir.to_owned());
    }
    let active = match repo.main_commit()? {
        Some(main) => handoff.active(repo, &main)?,
        None => false,
    };
    if job.handoff.as_ref() != Some(&handoff) || job.resolved {
        job.handoff = Some(handoff);
        job.resolved = false;
        job.abandoned = false;
        save(repo, &jobs)?;
    }
    drop(lock);
    if active {
        wake(repo, &Config::load(repo)?)?;
    }
    Ok(json!({"ok":true,"dirs":dirs}))
}

pub fn close(repo: &Repo, request: Value) -> Result<Value> {
    let Close {
        version,
        key,
        abandoned,
    } = serde_json::from_value(request)?;
    validate(version, &key)?;
    let lock = WorkerLock::acquire_blocking(&directory(repo))?;
    let mut jobs = load(repo)?;
    let Some((id, job)) = jobs.iter_mut().find(|(_, job)| {
        !job.resolved
            && job
                .handoff
                .as_ref()
                .is_some_and(|handoff| handoff.key == key)
    }) else {
        return Ok(json!({"ok":true}));
    };
    let handoff = job.handoff.as_ref().unwrap();
    let active = match repo.main_commit()? {
        Some(main) => handoff.active(repo, &main)?,
        None => false,
    };
    if active {
        author::withdraw(repo, job, &format!("{PREFIX}{id}"))?;
        job.resolved = true;
        job.abandoned = abandoned;
    } else {
        // Advance lost the race. The existing main repair still owns the failure.
        job.handoff = None;
    }
    save(repo, &jobs)?;
    drop(lock);
    if !active {
        wake(repo, &Config::load(repo)?)?;
    }
    Ok(json!({"ok":true}))
}

pub(crate) fn owns_failure(repo: &Repo, main: &str) -> Result<BTreeSet<String>> {
    let mut owned = BTreeSet::new();
    for job in load(repo)?.into_values() {
        if !job.resolved
            && let Some(handoff) = &job.handoff
            && handoff.active(repo, main)?
        {
            owned.insert(job.origin);
        }
    }
    Ok(owned)
}

fn read_card(repo: &Repo, id: &str) -> Result<Value> {
    let mut answer = center::command_json(&repo.common_dir, &["card", "show", id])?;
    Ok(answer["card"].take())
}

pub(super) fn update_card(repo: &Repo, job: &mut Repair, key: &str) -> Result<()> {
    let handoff = job.handoff.as_ref().unwrap();
    let id = job.card.as_deref().unwrap();
    let card = read_card(repo, id)?;
    if !matches!(
        card["state"].as_str(),
        Some("active" | "waiting" | "paused")
    ) {
        return Ok(());
    }
    if card["goal"].as_str() != Some(&handoff.text) {
        center::command_json(
            &repo.common_dir,
            &["card", "edit", id, "--goal", &handoff.text],
        )?;
    }
    if card["state"] == "active"
        && job.told_handoff.as_ref() != Some(&handoff.text)
        && let Some(dir) = card["dir"].as_str()
        && let Some((host, session)) = worker(repo, &card, dir)?
        && send(
            repo,
            dir,
            key,
            TellRecipient::NextTool {
                host: &host,
                session: &session,
            },
            &handoff.text,
            &[],
            None,
        )?
        .is_some()
    {
        job.tell_dir = Some(dir.to_owned());
        job.told_handoff = Some(handoff.text.clone());
    }
    Ok(())
}

fn worker(repo: &Repo, card: &Value, dir: &str) -> Result<Option<(String, String)>> {
    if let Some((host, session)) = card["agent"]
        .as_str()
        .and_then(|agent| agent.split_once('/'))
    {
        return Ok(Some((host.to_owned(), session.to_owned())));
    }
    let since = card["start"].as_u64().unwrap_or_default().to_string();
    let turns = center::command_json(
        &repo.common_dir,
        &["agent", "turns", "--dir", dir, "--since", &since],
    )?;
    Ok(turns["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|turn| {
            turn["dir"] == dir
                && turn["agent"] == card["to"]
                && turn["start"].as_i64() >= card["start"].as_i64()
        })
        .and_then(|turn| {
            Some((
                turn["agent"].as_str()?.to_owned(),
                turn["session"].as_str()?.to_owned(),
            ))
        }))
}

pub(super) fn tell_author(repo: &Repo, job: &mut Repair, key: &str) -> Result<()> {
    let handoff = job.handoff.as_ref().unwrap();
    if job.told_handoff.as_ref() == Some(&handoff.text) {
        return Ok(());
    }
    let Some((dir, address)) = author::destination(repo, &job.origin) else {
        return Ok(());
    };
    if let Some(db) = StateDb::open_if_exists(&repo.data_dir.join("test"))? {
        let _lock = db.lock_tells()?;
        for note in db
            .list_tells()?
            .into_iter()
            .filter(|note| note.culprit_commit == job.origin)
        {
            author::clear(repo, &note.target_dir, &note.tell_key)?;
        }
    }
    let recipient = address
        .as_deref()
        .and_then(|addr| addr.split_once('/'))
        .map_or(TellRecipient::Responsible, |(_, session)| {
            TellRecipient::Id(session)
        });
    if send(
        repo,
        &dir,
        key,
        recipient,
        &handoff.text,
        &handoff.paths,
        None,
    )?
    .is_some()
    {
        job.tell_dir = Some(dir);
        job.told_handoff = Some(handoff.text.clone());
    }
    Ok(())
}

pub(super) fn send(
    repo: &Repo,
    dir: &str,
    key: &str,
    to: TellRecipient<'_>,
    text: &str,
    paths: &[String],
    main: Option<&str>,
) -> Result<Option<Value>> {
    if !Path::new(dir).is_dir() {
        return Ok(None);
    }
    let report = send_tell(
        &repo.common_dir,
        &TellReq {
            target: TellTarget::LocalDir(dir),
            key,
            action: TellAction::Say {
                to,
                text,
                todo: true,
                paths,
                version: None,
                main,
            },
        },
    );
    match report.outcome {
        TellOutcome::Delivered { .. } => Ok(Some(report.answer)),
        TellOutcome::NoAgent | TellOutcome::DirGone => Ok(None),
        TellOutcome::Failed { code, .. }
            if matches!(code.as_str(), "not_active" | "no_recipient") =>
        {
            Ok(None)
        }
        outcome => err(
            outcome.held_reason().unwrap_or("tell_failed"),
            "交接修复待办失败",
        ),
    }
}
