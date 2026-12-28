//! Durable `pending_tells` queue and `aigit-agent` notification sync.
//!
//! Round commits persist `block_state`, `gone_alarms`, `last_tested`, and
//! `pending_tells` in one SQLite transaction before calling external commands.
//! `flush_pending_tells` then drains `pending_tells` (both right after commit
//! and on worker/run startup after a crash) so no `--todo` or `--clear` is lost.

use crate::Result;
use crate::config::Config;
use crate::git::{Repo, trailers};
use crate::gone_store::{GoneHeld, mark_gone_alarm_held_tx};
use crate::notify::{self, DirMiss};
use crate::state::{BlockRecord, StateDb, upsert_block_tx};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The affected block and its original held timestamp for a retry.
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
    pub dir: String,
    pub change: String,
}

/// Durable agent-notification sync item persisted atomically with round state.
#[derive(Debug, Clone)]
pub struct PendingTell {
    pub target_dir: String,
    pub tell_key: String,
    /// `"clear"`, `"sync"`, `"confirm"`, `"gone_send"`, or `"gone_clear"`.
    pub action: String,
    pub main_commit: String,
    pub new_blocks: Vec<PendingBlock>,
    pub payload: Option<String>,
}

/// A directory may host several authors. Keep each block and landing separate
/// through checking, confirmation, retry and withdrawal.
pub(crate) fn target(b: &BlockRecord) -> Option<(String, String)> {
    if b.state != "failing" {
        return None;
    }
    Some((
        b.told_dir.clone()?,
        notify::failure_key(&b.block_key, b.culprit_commit.as_deref()?),
    ))
}

/// Compare the complete old and new sets. This also handles a changed culprit,
/// a deleted block and shared conclusions where a block disappears on pass.
pub(crate) fn plan_failures<'a>(
    previous: impl IntoIterator<Item = &'a BlockRecord>,
    current: impl IntoIterator<Item = &'a BlockRecord>,
    main: &str,
    unverified: &BTreeSet<String>,
    reconfirm: impl Fn(&BlockRecord) -> bool,
) -> Vec<PendingTell> {
    let old: BTreeMap<_, _> = previous.into_iter().map(|b| (&b.block_key, b)).collect();
    let mut removed: BTreeSet<_> = old.values().filter_map(|b| target(b)).collect();
    let mut pending = Vec::new();
    for b in current {
        let Some(address) = target(b) else { continue };
        let existing = removed.remove(&address);
        let prev = old.get(&b.block_key);
        let changed = !existing
            || prev.is_some_and(|before| {
                before.failed_files != b.failed_files || before.failed_tests != b.failed_tests
            });
        if !changed && !reconfirm(b) {
            continue;
        }
        let anchor = if unverified.contains(&b.block_key) {
            b.last_tested_commit.as_deref().unwrap_or(main)
        } else {
            main
        };
        let (target_dir, tell_key) = address;
        pending.push(PendingTell {
            target_dir,
            tell_key,
            action: if changed { "sync" } else { "confirm" }.into(),
            main_commit: anchor.into(),
            new_blocks: vec![PendingBlock {
                block_key: b.block_key.clone(),
                prev_held_since: prev.and_then(|before| before.held_since),
            }],
            payload: None,
        });
    }
    for (target_dir, tell_key) in removed {
        pending.push(PendingTell {
            target_dir,
            tell_key,
            action: "clear".into(),
            main_commit: main.into(),
            new_blocks: Vec::new(),
            payload: None,
        });
    }
    pending
}

/// Whether `rec` is holding a failure whose delivery error is retryable.
pub fn is_retryable_held(rec: &BlockRecord) -> bool {
    rec.culprit_commit.is_some()
        && matches!(rec.held_reason.as_deref(), Some("no_agent" | "tell_failed"))
}

/// Resolve the author target of `culprit` and stage `rec`'s culprit/told/held
/// fields in memory without executing `aigit agent tell` yet.
pub fn stage_failure_delivery(repo: &Repo, config: &Config, rec: &mut BlockRecord, culprit: &str) {
    let prev_held_since = rec.held_since;
    let msg = repo.commit_message(culprit).unwrap_or_default();
    let change = trailers(&msg, "Aigit-Change").pop();
    rec.culprit_external = change.is_none();
    rec.culprit_dir = None;
    let lookup = match &change {
        None => Err(DirMiss {
            reason: "external_commit",
            unseen: false,
            path: None,
        }),
        Some(ch) => notify::dir_of(repo, ch),
    };
    rec.culprit_change = change;
    match lookup {
        Ok(dir) => {
            rec.culprit_dir = Some(dir.clone());
            rec.told_dir = Some(dir);
            rec.clear_held();
        }
        Err(miss) => {
            let remote = miss.belongs_elsewhere(config);
            rec.culprit_dir = miss.path;
            if remote {
                rec.told_dir = None;
                rec.clear_held();
            } else {
                revert_block_to_held(repo, config, rec, miss.reason, prev_held_since);
            }
        }
    }
}

/// Re-stage held failures using their existing test evidence. The address and
/// outbox entry must be saved together before calling the agent.
pub(crate) fn retry_held(repo: &Repo, db: &StateDb, config: &Config, main: &str) -> Result<()> {
    let previous: Vec<_> = db
        .list_blocks()?
        .into_iter()
        .filter(|b| is_retryable_held(b) && config.has_unit_key(&b.block_key))
        .collect();
    if previous.is_empty() {
        return Ok(());
    }
    let mut current = previous.clone();
    for rec in &mut current {
        if let Some(culprit) = rec.culprit_commit.clone() {
            stage_failure_delivery(repo, config, rec, &culprit);
        }
    }
    let pending = plan_failures(
        &previous,
        &current,
        main,
        &crate::evidence::unverified(db)?,
        |_| false,
    );
    let tx = db.immediate_tx()?;
    for rec in &current {
        upsert_block_tx(&tx, rec)?;
    }
    for item in &pending {
        upsert_pending_tell_tx(&tx, item)?;
    }
    tx.commit()?;
    flush_pending_tells(repo, db, config)
}

/// Drain every persisted `pending_tells` row against `aigit-agent`.
pub fn flush_pending_tells(repo: &Repo, db: &StateDb, config: &Config) -> Result<()> {
    for p in list_pending_tells(db)? {
        match p.action.as_str() {
            "confirm" | "sync" => flush_failure(repo, db, config, &p)?,
            "gone_send" => flush_gone_send(repo, db, &p.target_dir, &p)?,
            "gone_clear" | "clear" => {
                notify::clear_key(repo, &p.target_dir, &p.tell_key);
                delete_pending_tell(db, &p.target_dir, &p.tell_key)?;
            }
            _ => return crate::err("format", "测试待办的操作类型不受支持"),
        }
    }
    Ok(())
}

fn flush_failure(repo: &Repo, db: &StateDb, config: &Config, p: &PendingTell) -> Result<()> {
    let [block] = p.new_blocks.as_slice() else {
        return crate::err("format", "测试待办需要指定一个失败块");
    };
    let Some(mut rec) = db.get_block(&block.block_key)? else {
        return crate::err("format", "测试待办引用的失败块不存在");
    };
    let (dir, key) = (&p.target_dir, &p.tell_key);
    if !target(&rec).is_some_and(|(d, k)| &d == dir && &k == key) {
        return crate::err("format", "测试待办与失败归属不一致");
    }
    let sent = if p.action == "confirm" && notify::confirm_tell(repo, dir, key, &p.main_commit) {
        Ok(())
    } else {
        let (text, paths) = failure_message(repo, config, &rec);
        notify::send_tell(repo, dir, key, &text, &paths, &p.main_commit)
    };
    // A failed reconfirmation must retain the previous destination for later
    // withdrawal. Its old delivery is not an acknowledgement of this main.
    if p.action == "sync"
        && let Err(reason) = sent
    {
        revert_block_to_held(repo, config, &mut rec, reason, block.prev_held_since);
    }
    // The acknowledgement and removal of the pending action are one commit.
    let tx = db.immediate_tx()?;
    if sent.is_ok() {
        crate::state::set_meta_tx(&tx, key, &p.main_commit)?;
    } else if p.action == "sync" {
        upsert_block_tx(&tx, &rec)?;
    }
    delete_pending_tell_tx(&tx, dir, key)?;
    tx.commit()?;
    Ok(())
}

fn flush_gone_send(repo: &Repo, db: &StateDb, dir: &str, p: &PendingTell) -> Result<()> {
    let Some(raw) = p.payload.as_deref() else {
        return delete_pending_tell(db, &p.target_dir, &p.tell_key);
    };
    let Ok(g) = serde_json::from_str::<PendingGoneSend>(raw) else {
        return delete_pending_tell(db, &p.target_dir, &p.tell_key);
    };
    match notify::send_gone_note_key(repo, dir, &p.tell_key, &g.text, &g.paths) {
        Ok(()) => delete_pending_tell(db, &p.target_dir, &p.tell_key),
        Err(reason) => {
            let tx = db.immediate_tx()?;
            mark_gone_alarm_held_tx(
                &tx,
                g.alarm_id,
                &GoneHeld {
                    dir: Some(g.dir),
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
    let (text, paths) = failure_message(repo, config, rec);
    rec.told_dir = None;
    rec.held_text = Some(text);
    rec.held_reason = Some(reason.to_string());
    rec.held_paths = paths;
    rec.held_since = prev_held_since.or_else(|| Some(crate::now()));
}

pub(crate) fn narrow_to_block(config: &Config, block_key: &str, paths: &mut Vec<String>) {
    // A single commit may contain edits by several actors. Prefer changed
    // files explicitly associated with this block when they exist.
    if let Some(name) = block_key.strip_prefix("block:")
        && let Some(block) = config.blocks.get(name)
    {
        let belongs = |path: &String| crate::glob::matches_any(&block.paths, path);
        if paths.iter().any(belongs) {
            paths.retain(belongs);
        }
    }
}

fn failure_message(repo: &Repo, config: &Config, rec: &BlockRecord) -> (String, Vec<String>) {
    let culprit = rec.culprit_commit.as_deref().unwrap_or("");
    let mut paths = if culprit.is_empty() {
        Vec::new()
    } else {
        repo.commit_paths(culprit).unwrap_or_default()
    };
    narrow_to_block(config, &rec.block_key, &mut paths);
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
    (text, paths)
}

pub(crate) fn mark_checking<'a>(repo: &Repo, blocks: impl Iterator<Item = &'a BlockRecord>) {
    for (dir, key) in blocks.filter_map(target) {
        notify::mark_checking(repo, &dir, &key);
    }
}

/// On error restore each issue on the exact main the agent had before the round.
pub(crate) fn release_checking_on_error<'a>(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    blocks: impl Iterator<Item = &'a BlockRecord>,
) {
    for b in blocks {
        let Some((dir, key)) = target(b) else {
            continue;
        };
        let Ok(Some(anchor)) = db.get_meta(&key) else {
            continue;
        };
        if !notify::confirm_tell(repo, &dir, &key, &anchor) {
            let (text, paths) = failure_message(repo, config, b);
            let _ = notify::send_tell(repo, &dir, &key, &text, &paths, &anchor);
        }
    }
}

pub fn list_pending_tells(db: &StateDb) -> Result<Vec<PendingTell>> {
    let mut stmt = db.conn().prepare(
        "SELECT target_dir, tell_key, action, main_commit, new_blocks, payload
         FROM pending_tells ORDER BY target_dir, tell_key",
    )?;
    let rows = stmt.query_map([], |r| {
        let raw_blocks: String = r.get(4)?;
        Ok(PendingTell {
            target_dir: r.get(0)?,
            tell_key: r.get(1)?,
            action: r.get(2)?,
            main_commit: r.get(3)?,
            new_blocks: serde_json::from_str(&raw_blocks).unwrap_or_default(),
            payload: r.get(5)?,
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
    // Never expose an earlier acknowledgement as evidence for a new send.
    tx.execute("DELETE FROM meta WHERE key=?1", [&p.tell_key])?;
    tx.execute(
        "INSERT OR REPLACE INTO pending_tells(
            target_dir, tell_key, action, main_commit, new_blocks, payload
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            p.target_dir,
            p.tell_key,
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
