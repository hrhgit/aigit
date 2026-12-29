use super::{Attempt, local_attempts, valid_id};
use crate::config::Config;
use crate::git::Repo;
use crate::shared::{self, Conclusion};
use crate::state::StateDb;
use crate::{Error, Result, err};
use aigit_plugin_kit::hash::Sha256;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::path::Path;
use std::process::Stdio;

pub(crate) fn rounds(
    repo: &Repo,
    config: &Config,
    commit: Option<&str>,
) -> Result<Vec<Conclusion>> {
    let Some(db) = StateDb::open_if_exists(&shared::db_dir(repo, config))? else {
        return Ok(Vec::new());
    };
    let source = config.runner.as_deref().unwrap_or("self");
    let prefix = format!("history/{source}/{}", commit.unwrap_or_default());
    let mut stmt = db
        .conn()
        .prepare("SELECT value FROM meta WHERE key >= ?1 AND key < ?2 ORDER BY key")?;
    let end = format!("{prefix}~");
    let mut rows = stmt.query([&prefix, &end])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        result.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
    }
    Ok(result)
}

pub fn history(repo: &Repo, commit: Option<&str>) -> Result<Value> {
    let config = Config::load(repo)?;
    let main = repo.main_commit()?;
    let commit = match commit {
        Some(name) => repo.commit(name)?,
        None => main.clone(),
    }
    .ok_or_else(|| Error::new("commit", "找不到指定的测试提交"))?;
    let rounds = rounds(repo, &config, Some(&commit))?;
    let db = StateDb::open_if_exists(&shared::db_dir(repo, &config))?;
    let shared = shared::status(db.as_ref(), &config, main.as_deref())?;
    let attempts = if config.receives() {
        Vec::new()
    } else {
        local_attempts(repo, Some(&commit))?
    };
    Ok(
        json!({"ok":true, "main":main, "commit":commit, "runner":config.runner.as_deref().unwrap_or("self"),
        "rounds":rounds, "local_attempts":attempts, "shared":shared}),
    )
}

fn verify(path: &Path, attempt: &Attempt) -> Result<()> {
    let file = File::open(path)?;
    if Some(file.metadata()?.len()) != attempt.log_bytes
        || Some(Sha256::digest_reader(file)?) != attempt.log_sha256
    {
        return err("log_mismatch", "日志与该次测试的长度或校验值不符");
    }
    Ok(())
}

fn remote(repo: &Repo) -> Result<String> {
    repo.config("aigit-multi.remote")?
        .ok_or_else(|| Error::new("remote", "没有配置多机远端"))
}

/// Only a requested log is transferred. Verify the saved evidence before use.
pub fn log(repo: &Repo, id: &str, publish: bool) -> Result<Value> {
    if !valid_id(id) {
        return err("usage", "需要完整的尝试号");
    }
    let config = Config::load(repo)?;
    let dir = repo.state_dir.join("attempts").join(id);
    let path = dir.join("output.log");
    let record = dir.join("record.json");
    let (attempt, runner): (Attempt, Option<String>) = if record.is_file() {
        (serde_json::from_slice(&fs::read(record)?)?, None)
    } else if publish {
        return err("unknown_attempt", "运行机没有这次测试的记录");
    } else if let Some((attempt, runner)) = crate::remote::find_attempt(repo, id)? {
        (attempt, Some(runner))
    } else if config.receives() {
        let attempt = rounds(repo, &config, None)?
            .into_iter()
            .flat_map(|r| r.attempts)
            .find(|a| a.id == id)
            .ok_or_else(|| Error::new("unknown_attempt", "没有收到这次测试的记录"))?;
        (attempt, config.runner)
    } else {
        return err("unknown_attempt", "本机没有这次测试的记录");
    };
    let Some(hash) = &attempt.log_sha256 else {
        if publish {
            return err("unfinished", "日志尚无校验值");
        }
        return Ok(json!({"ok":true, "path":path, "attempt":attempt, "verified":false}));
    };
    let reference = format!("refs/aigit/test-logs/{hash}");
    if let Some(runner) = runner.filter(|_| !path.is_file()) {
        let remote = remote(repo)?;
        // Fetch the exact object from the advertised ref, without changing
        // the receiver's main or FETCH_HEAD.
        let object = repo.ok(&["ls-remote", "--refs", "--", &remote, &reference]);
        let Some(oid) = object
            .as_ref()
            .ok()
            .and_then(|s| s.split_whitespace().next())
        else {
            return crate::remote::request_log(repo, &runner, id);
        };
        repo.checked(&[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            &remote,
            oid,
        ])?;
        fs::create_dir_all(&dir)?;
        let tmp = tempfile::NamedTempFile::new_in(&dir)?;
        let status = repo
            .command()
            .args(["cat-file", "blob", oid])
            .stdout(Stdio::from(tmp.reopen()?))
            .status()?;
        if !status.success() {
            return err("log_unavailable", "无法读取远端日志对象");
        }
        verify(tmp.path(), &attempt)?;
        tmp.persist(&path).map_err(|e| e.error)?;
    }
    verify(&path, &attempt)?;
    if publish {
        let remote = remote(repo)?;
        let file = File::open(&path)?;
        let out = repo
            .command()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(file)
            .output()?;
        if !out.status.success() {
            return err("git", "无法写入日志对象");
        }
        let oid = String::from_utf8_lossy(&out.stdout);
        repo.checked(&[
            "push",
            "--",
            &remote,
            &format!("{}:{reference}", oid.trim()),
        ])?;
    }
    Ok(json!({"ok":true, "path":path, "attempt":attempt, "verified":true, "published":publish}))
}
