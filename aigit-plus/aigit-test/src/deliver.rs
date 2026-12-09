//! Durable `pending_tells` queue and `aigit-agent` / mailbox notification sync.
//!
//! Round commits persist `block_state`, `gone_alarms`, `last_tested`, and
//! `pending_tells` in one SQLite transaction before calling external commands.
//! `flush_pending_tells` then drains `pending_tells` (both right after commit
//! and on worker/run startup after a crash) so no `--todo` or `--clear` is lost.

use crate::Result;
use crate::config::Config;
use crate::git::{Repo, trailers};
use crate::gone_store::{GoneHeld, mark_gone_alarm_held_tx};
use crate::notify::{self, ConfirmOutcome, MailRef, Target};
use crate::state::{BlockRecord, StateDb, upsert_block_tx};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Newly attributed (or retried-held) block inside a `"sync"` pending tell:
/// if delivery fails, only these blocks revert to `held`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingBlock {
    pub block_key: String,
    pub prev_held_since: Option<i64>,
}

/// Payload carried by a `"gone_send"` pending tell so a crashed worker can
/// finish delivering a `tests_gone` note or move the alarm to `held` on error.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingGoneSend {
    pub alarm_id: i64,
    pub text: String,
    pub paths: Vec<String>,
    pub display_dir: String,
    pub change: String,
}

/// Durable agent-notification sync item persisted atomically with round state.
#[derive(Debug, Clone)]
pub struct PendingTell {
    pub target_dir: String,
    pub tell_key: String,
    pub target_change: Option<String>,
    /// `"sync"`, `"confirm"`, `"gone_send"`, or `"gone_clear"`.
    pub action: String,
    pub main_commit: String,
    pub new_blocks: Vec<PendingBlock>,
    pub payload: Option<String>,
}

/// Human-readable directory path for `target` (stripping `<machine>:` for remote targets).
pub fn display_dir(target: &Target) -> String {
    match &target.via {
        Some(_) => target.dir.split_once(':').map_or("", |(_, p)| p),
        None => &target.dir,
    }
    .to_string()
}

/// Who was told about the block's failure, if anyone.
pub fn told_to(b: &BlockRecord) -> Option<Target> {
    let dir = b.told_dir.clone()?;
    Some(Target {
        dir,
        via: b.told_change.clone(),
    })
}

/// Whether `rec` is holding a failure whose delivery error is retryable.
pub fn is_retryable_held(rec: &BlockRecord) -> bool {
    rec.culprit_commit.is_some()
        && matches!(
            rec.held_reason.as_deref(),
            Some("no_agent" | "tell_failed" | "dir_remote")
        )
}

/// Resolve the author target of `culprit` and stage `rec`'s culprit/told/held
/// fields in memory without executing `aigit agent tell` yet.
/// Returns `Some((target, PendingBlock))` when `flush_pending_tells` must send.
pub fn stage_failure_delivery(
    repo: &Repo,
    config: &Config,
    rec: &mut BlockRecord,
    culprit: &str,
) -> Option<(Target, PendingBlock)> {
    let prev_held_since = rec.held_since;
    let msg = repo.commit_message(culprit).unwrap_or_default();
    let change = trailers(&msg, "Aigit-Change").pop();
    rec.culprit_external = change.is_none();
    rec.culprit_dir = None;
    let target = match &change {
        None => Err("external_commit"),
        Some(ch) => notify::target_of(repo, ch),
    };
    rec.culprit_change = change;
    match target {
        Ok(target) => {
            rec.culprit_dir = Some(display_dir(&target));
            rec.told_dir = Some(target.dir.clone());
            rec.told_change = target.via.clone();
            rec.told_mail_id = None;
            rec.told_mail_box = None;
            rec.clear_held();
            Some((
                target,
                PendingBlock {
                    block_key: rec.block_key.clone(),
                    prev_held_since,
                },
            ))
        }
        Err(reason) => {
            revert_block_to_held(repo, config, rec, reason, prev_held_since);
            None
        }
    }
}

/// Drain every persisted `pending_tells` row against `aigit-agent` / mailbox.
pub fn flush_pending_tells(repo: &Repo, db: &StateDb, config: &Config) -> Result<()> {
    for p in list_pending_tells(db)? {
        let target = Target {
            dir: p.target_dir.clone(),
            via: p.target_change.clone(),
        };
        match p.action.as_str() {
            "confirm" => {
                let prev_mail = target
                    .via
                    .as_ref()
                    .and_then(|_| target_mail_ref(db, &target.dir).ok().flatten());
                match notify::confirm_tell(repo, &target, &p.main_commit, prev_mail.as_ref()) {
                    ConfirmOutcome::Confirmed(mail) => {
                        if let Some(mref) = mail {
                            set_target_mail_ref(db, &target.dir, Some(&mref))?;
                        }
                        delete_pending_tell(db, &p.target_dir, &p.tell_key)?;
                    }
                    ConfirmOutcome::DirGone => {
                        revert_target_to_held(repo, db, config, &target.dir, "dir_gone", &p)?;
                    }
                    ConfirmOutcome::NeedsResend => {
                        flush_sync(repo, db, config, &target, &p)?;
                    }
                }
            }
            "sync" => flush_sync(repo, db, config, &target, &p)?,
            "gone_send" => flush_gone_send(repo, db, &target, &p)?,
            "gone_clear" => {
                notify::clear_key(repo, &target, &p.tell_key);
                delete_pending_tell(db, &p.target_dir, &p.tell_key)?;
            }
            _ => delete_pending_tell(db, &p.target_dir, &p.tell_key)?,
        }
    }
    Ok(())
}

fn flush_sync(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    target: &Target,
    p: &PendingTell,
) -> Result<()> {
    let (texts, paths) = dir_failures(repo, db, config, &target.dir, None)?;
    if texts.is_empty() {
        notify::clear_tell(repo, target);
        return delete_pending_tell(db, &p.target_dir, &p.tell_key);
    }
    let joined = texts.join("\n\n---\n\n");
    match notify::send_tell(repo, target, &joined, &paths, &p.main_commit) {
        Ok(mail) => {
            if target.via.is_some() {
                set_target_mail_ref(db, &target.dir, mail.as_ref())?;
            }
            delete_pending_tell(db, &p.target_dir, &p.tell_key)
        }
        Err(reason) if !p.new_blocks.is_empty() => {
            let tx = db.immediate_tx()?;
            for nb in &p.new_blocks {
                if let Some(mut rec) = db.get_block(&nb.block_key)?
                    && rec.state == "failing"
                    && rec.told_dir.as_deref() == Some(target.dir.as_str())
                {
                    revert_block_to_held(repo, config, &mut rec, reason, nb.prev_held_since);
                    upsert_block_tx(&tx, &rec)?;
                }
            }
            delete_pending_tell_tx(&tx, &p.target_dir, &p.tell_key)?;
            tx.commit()?;
            Ok(())
        }
        Err(_) => delete_pending_tell(db, &p.target_dir, &p.tell_key),
    }
}

fn flush_gone_send(repo: &Repo, db: &StateDb, target: &Target, p: &PendingTell) -> Result<()> {
    let Some(raw) = p.payload.as_deref() else {
        return delete_pending_tell(db, &p.target_dir, &p.tell_key);
    };
    let Ok(g) = serde_json::from_str::<PendingGoneSend>(raw) else {
        return delete_pending_tell(db, &p.target_dir, &p.tell_key);
    };
    match notify::send_gone_note_key(repo, target, &p.tell_key, &g.text, &g.paths) {
        Ok(()) => delete_pending_tell(db, &p.target_dir, &p.tell_key),
        Err(reason) => {
            let tx = db.immediate_tx()?;
            mark_gone_alarm_held_tx(
                &tx,
                g.alarm_id,
                &GoneHeld {
                    dir: Some(g.display_dir),
                    change: Some(g.change),
                    paths: g.paths,
                    text: g.text,
                    reason: reason.to_string(),
                },
            )?;
            delete_pending_tell_tx(&tx, &p.target_dir, &p.tell_key)?;
            tx.commit()?;
            Ok(())
        }
    }
}

fn revert_block_to_held(
    repo: &Repo,
    config: &Config,
    rec: &mut BlockRecord,
    reason: &str,
    prev_held_since: Option<i64>,
) {
    let culprit = rec.culprit_commit.as_deref().unwrap_or("");
    let mut paths = if culprit.is_empty() {
        Vec::new()
    } else {
        repo.commit_paths(culprit).unwrap_or_default()
    };
    paths.extend(rec.failed_files.iter().cloned());
    paths.sort();
    paths.dedup();
    let text = notify::format_failure_text(
        &rec.display_name,
        culprit,
        rec.timed_out,
        config.timeout_secs,
        &rec.failed_tests,
        &rec.output_tail,
    );
    rec.told_dir = None;
    rec.told_change = None;
    rec.told_mail_id = None;
    rec.told_mail_box = None;
    rec.held_text = Some(text);
    rec.held_reason = Some(reason.to_string());
    rec.held_paths = paths;
    rec.held_since = prev_held_since.or_else(|| Some(crate::now()));
}

fn revert_target_to_held(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    target_dir: &str,
    reason: &str,
    p: &PendingTell,
) -> Result<()> {
    let blocks = db.list_blocks()?;
    let tx = db.immediate_tx()?;
    for mut rec in blocks {
        if rec.state == "failing" && rec.told_dir.as_deref() == Some(target_dir) {
            let prev_held = rec.held_since;
            revert_block_to_held(repo, config, &mut rec, reason, prev_held);
            upsert_block_tx(&tx, &rec)?;
        }
    }
    delete_pending_tell_tx(&tx, &p.target_dir, &p.tell_key)?;
    tx.commit()?;
    Ok(())
}

/// Last mailbox letter reference `(id, box_id)` recorded across all failing blocks told to
/// `target_dir`. Returns `None` if any failing block on `target_dir` lacks a recorded letter ID.
pub fn target_mail_ref(db: &StateDb, target_dir: &str) -> Result<Option<MailRef>> {
    let mut stmt = db.conn().prepare(
        "SELECT told_mail_id, told_mail_box FROM block_state WHERE state='failing' AND told_dir=?1",
    )?;
    let rows: Vec<(Option<i64>, Option<String>)> = stmt
        .query_map([target_dir], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if rows.is_empty() || rows.iter().any(|(id, _)| id.is_none()) {
        return Ok(None);
    }
    Ok(rows
        .into_iter()
        .filter_map(|(id, box_id)| id.map(|id| MailRef { id, box_id }))
        .max_by_key(|m| m.id))
}

fn set_target_mail_ref(db: &StateDb, target_dir: &str, mail: Option<&MailRef>) -> Result<()> {
    let id = mail.map(|m| m.id);
    let box_id = mail.and_then(|m| m.box_id.as_deref());
    db.conn().execute(
        "UPDATE block_state SET told_mail_id=?1, told_mail_box=?2 WHERE state='failing' AND told_dir=?3",
        params![id, box_id, target_dir],
    )?;
    Ok(())
}

/// Clear any `--checking` markers sent before `run_units` failed so agent todos
/// do not stay frozen for up to `checkWait` (30 minutes). Because `block_state`
/// is untouched until the round succeeds, confirming `prev_main` stays exact.
pub fn release_checking_on_error(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    told: &BTreeSet<Target>,
    prev_main: Option<&str>,
) {
    for target in told {
        let rem = dir_failures(repo, db, config, &target.dir, None).ok();
        if rem.as_ref().is_some_and(|(t, _)| t.is_empty()) {
            notify::clear_tell(repo, target);
            continue;
        }
        let prev_mail = target
            .via
            .as_ref()
            .and_then(|_| target_mail_ref(db, &target.dir).ok().flatten());
        let outcome = match prev_main {
            Some(prev) => notify::confirm_tell(repo, target, prev, prev_mail.as_ref()),
            None => ConfirmOutcome::NeedsResend,
        };
        match outcome {
            ConfirmOutcome::Confirmed(Some(mref)) => {
                let _ = set_target_mail_ref(db, &target.dir, Some(&mref));
            }
            ConfirmOutcome::Confirmed(None) | ConfirmOutcome::DirGone => {}
            ConfirmOutcome::NeedsResend => {
                if let Some((texts, paths)) = rem
                    && let Some(mref) = notify::release_checking(repo, target, &texts, &paths)
                {
                    let _ = set_target_mail_ref(db, &target.dir, Some(&mref));
                }
            }
        }
    }
}

/// Failures currently told to `dir` (except `exclude_key`): texts and changed paths.
pub fn dir_failures(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    dir: &str,
    exclude_key: Option<&str>,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut texts = Vec::new();
    let mut paths = BTreeSet::new();
    for b in db.list_blocks()? {
        if exclude_key == Some(b.block_key.as_str())
            || b.state != "failing"
            || b.told_dir.as_deref() != Some(dir)
        {
            continue;
        }
        let commit = b.culprit_commit.as_deref().unwrap_or("");
        texts.push(notify::format_failure_text(
            &b.display_name,
            commit,
            b.timed_out,
            config.timeout_secs,
            &b.failed_tests,
            &b.output_tail,
        ));
        if !commit.is_empty()
            && let Ok(changed) = repo.commit_paths(commit)
        {
            paths.extend(changed);
        }
        paths.extend(b.failed_files.iter().cloned());
    }
    Ok((texts, paths.into_iter().collect()))
}

pub fn list_pending_tells(db: &StateDb) -> Result<Vec<PendingTell>> {
    let mut stmt = db.conn().prepare(
        "SELECT target_dir, tell_key, target_change, action, main_commit, new_blocks, payload
         FROM pending_tells ORDER BY target_dir, tell_key",
    )?;
    let rows = stmt.query_map([], |r| {
        let raw_blocks: String = r.get(5)?;
        Ok(PendingTell {
            target_dir: r.get(0)?,
            tell_key: r.get(1)?,
            target_change: r.get(2)?,
            action: r.get(3)?,
            main_commit: r.get(4)?,
            new_blocks: serde_json::from_str(&raw_blocks).unwrap_or_default(),
            payload: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn has_pending_tells(db: &StateDb) -> Result<bool> {
    let found: Option<i64> = db
        .conn()
        .query_row("SELECT 1 FROM pending_tells LIMIT 1", [], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

pub fn delete_pending_tell(db: &StateDb, target_dir: &str, tell_key: &str) -> Result<()> {
    db.conn().execute(
        "DELETE FROM pending_tells WHERE target_dir=?1 AND tell_key=?2",
        params![target_dir, tell_key],
    )?;
    Ok(())
}

pub(crate) fn upsert_pending_tell_tx(tx: &Transaction<'_>, p: &PendingTell) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO pending_tells(
            target_dir, tell_key, target_change, action, main_commit, new_blocks, payload
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            p.target_dir,
            p.tell_key,
            p.target_change,
            p.action,
            p.main_commit,
            serde_json::to_string(&p.new_blocks)?,
            p.payload,
        ],
    )?;
    Ok(())
}

pub(crate) fn delete_pending_tell_tx(
    tx: &Transaction<'_>,
    target_dir: &str,
    tell_key: &str,
) -> Result<()> {
    tx.execute(
        "DELETE FROM pending_tells WHERE target_dir=?1 AND tell_key=?2",
        params![target_dir, tell_key],
    )?;
    Ok(())
}
