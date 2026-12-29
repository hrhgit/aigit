//! Unified failure-todo reconciliation (`failures` vs `tells` + `held_tells`)
//! and durable `pending_tells` queue (now used only for `tests_gone` notes).
//!
//! Failure todos are computed from `failures` grouped by `(block_key, culprit_commit)`
//! across both `fast` and `full` sources under the single key `notify::failure_key`.
//! External `aigit agent tell` commands never run inside a SQLite transaction;
//! concurrent fast and full workers serialize reconciliation through `tells.lock`.
//! Withdrawn keys (`--clear`) are deleted from `tells` (and `pending_tells` for
//! `gone_clear`) only after `clear_key` succeeds (or the target dir is gone).

use crate::Result;
use crate::config::Config;
use crate::git::{Repo, trailers};
use crate::gone_store::{GoneHeld, mark_gone_alarm_held_tx};
use crate::hash::{push_field, sha256_hex};
use crate::item::Item;
use crate::notify::{self, DirMiss};
use crate::state::{BlockRecord, FailureRow, HeldTellRow, StateDb, TellRow};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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

/// Durable `tests_gone` notification item persisted in `pending_tells`.
#[derive(Debug, Clone)]
pub struct PendingTell {
    pub target_dir: String,
    pub tell_key: String,
    /// `"gone_send"` or `"gone_clear"`.
    pub action: String,
    pub main_commit: String,
    pub payload: Option<String>,
}

/// Resolved local owner metadata for a culprit commit.
#[derive(Debug, Clone)]
pub(crate) struct CulpritOwner {
    pub change: Option<String>,
    pub dir: Option<String>,
    pub external: bool,
    pub local_dir: Option<String>,
}

/// Inspect `culprit`'s `Aigit-Change` trailer and look up its local worktree.
pub(crate) fn resolve_culprit_owner(repo: &Repo, culprit: &str) -> CulpritOwner {
    let msg = repo.commit_message(culprit).unwrap_or_default();
    let change = trailers(&msg, "Aigit-Change").pop();
    let external = change.is_none();
    let (dir, local_dir) = match &change {
        None => (None, None),
        Some(ch) => match notify::dir_of(repo, ch) {
            Ok(d) => (Some(d.clone()), Some(d)),
            Err(miss) => (miss.path, None),
        },
    };
    CulpritOwner {
        change,
        dir,
        external,
        local_dir,
    }
}

enum TellTarget {
    Local(String),
    Remote,
    Held {
        reason: &'static str,
        dir: Option<String>,
        change: Option<String>,
    },
}

struct DesiredTell {
    tell_key: String,
    block_key: String,
    display_name: String,
    culprit_commit: String,
    text: String,
    paths: Vec<String>,
    content_hash: String,
    anchor_main: String,
    target: TellTarget,
}

/// Reconcile desired failure todos (computed from `failures` across both `fast`
/// and `full`) against delivered `tells`, persisting `tells` and `held_tells`.
/// Serializes fast and full workers using `<db_dir>/tells.lock` without holding
/// any SQLite transaction across external commands.
pub(crate) fn reconcile_tells(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    main: &str,
    unverified: &BTreeSet<String>,
) -> Result<()> {
    let _lock = db.lock_tells()?;
    let blocks: BTreeMap<String, BlockRecord> = db
        .list_blocks()?
        .into_iter()
        .map(|b| (b.block_key.clone(), b))
        .collect();
    let failures = db.list_failures()?;
    let delivered = db.list_tells()?;

    let repairs = crate::repair::enabled(repo, config)?;
    let desired = if repairs {
        // The repair worker waits for the exact author session. The old
        // responsible-directory note could interrupt that turn or go to a successor.
        BTreeMap::new()
    } else {
        let owned = crate::repair::owns_failure(repo, main)?;
        let mut desired = compute_desired_tells(repo, config, &blocks, &failures, main, unverified);
        desired.retain(|_, note| !owned.contains(&note.culprit_commit));
        desired
    };
    let mut delivered_map: BTreeMap<(String, String), TellRow> = delivered
        .into_iter()
        .map(|t| ((t.target_dir.clone(), t.tell_key.clone()), t))
        .collect();
    let mut next_held = Vec::new();
    let now = crate::now();

    for want in desired.into_values() {
        match want.target {
            TellTarget::Remote => {}
            TellTarget::Held {
                reason,
                dir,
                change,
            } => {
                next_held.push(HeldTellRow {
                    tell_key: want.tell_key,
                    block_key: want.block_key,
                    display_name: want.display_name,
                    culprit_commit: want.culprit_commit,
                    culprit_change: change,
                    dir,
                    paths: want.paths,
                    text: want.text,
                    reason: reason.to_string(),
                    since: now,
                });
            }
            TellTarget::Local(dir) => {
                let map_key = (dir.clone(), want.tell_key.clone());
                if let Some(existing) = delivered_map.remove(&map_key)
                    && existing.content_hash == want.content_hash
                {
                    if existing.confirmed_main == want.anchor_main {
                        continue;
                    }
                    let confirmed =
                        notify::confirm_tell(repo, &dir, &want.tell_key, &want.anchor_main)
                            || notify::send_tell(
                                repo,
                                &dir,
                                &want.tell_key,
                                &want.text,
                                &want.paths,
                                &want.anchor_main,
                            )
                            .is_ok();
                    if confirmed {
                        db.upsert_tell(&TellRow {
                            target_dir: dir,
                            tell_key: want.tell_key,
                            content_hash: want.content_hash,
                            confirmed_main: want.anchor_main,
                            block_key: want.block_key,
                            culprit_commit: want.culprit_commit,
                        })?;
                    }
                    // If reconfirmation fails, keep the old `tells` row with its
                    // earlier `confirmed_main` (not moved into `held_tells`) so
                    // it can still be withdrawn later and is not shown as confirmed.
                    continue;
                }
                match notify::send_tell(
                    repo,
                    &dir,
                    &want.tell_key,
                    &want.text,
                    &want.paths,
                    &want.anchor_main,
                ) {
                    Ok(()) => {
                        db.upsert_tell(&TellRow {
                            target_dir: dir,
                            tell_key: want.tell_key,
                            content_hash: want.content_hash,
                            confirmed_main: want.anchor_main,
                            block_key: want.block_key,
                            culprit_commit: want.culprit_commit,
                        })?;
                    }
                    Err(reason) => {
                        let change = trailers(
                            &repo
                                .commit_message(&want.culprit_commit)
                                .unwrap_or_default(),
                            "Aigit-Change",
                        )
                        .pop();
                        next_held.push(HeldTellRow {
                            tell_key: want.tell_key,
                            block_key: want.block_key,
                            display_name: want.display_name,
                            culprit_commit: want.culprit_commit,
                            culprit_change: change,
                            dir: Some(dir),
                            paths: want.paths,
                            text: want.text,
                            reason: reason.to_string(),
                            since: now,
                        });
                    }
                }
            }
        }
    }

    // Withdraw delivered tells that are no longer desired. Delete from `tells`
    // ONLY when `clear_key` succeeds (or the directory no longer exists).
    for ((dir, key), _) in delivered_map {
        match notify::clear_key(repo, &dir, &key) {
            Ok(()) | Err("dir_gone") => {
                db.delete_tell(&dir, &key)?;
            }
            Err(_) => {}
        }
    }

    db.replace_held_tells(&next_held)?;
    drop(_lock);
    if repairs {
        crate::repair::wake(repo, config)?;
    }
    Ok(())
}

fn compute_desired_tells(
    repo: &Repo,
    config: &Config,
    blocks: &BTreeMap<String, BlockRecord>,
    failures: &[FailureRow],
    main: &str,
    unverified: &BTreeSet<String>,
) -> BTreeMap<String, DesiredTell> {
    let mut grouped: BTreeMap<(String, String), Vec<&FailureRow>> = BTreeMap::new();
    for row in failures {
        if !config.has_any_unit_key(&row.block_key) || row.state != "failing" {
            continue;
        }
        let Some(culprit) = &row.culprit_commit else {
            continue;
        };
        grouped
            .entry((row.block_key.clone(), culprit.clone()))
            .or_default()
            .push(row);
    }

    let mut desired = BTreeMap::new();
    for ((block_key, culprit), rows) in grouped {
        let tell_key = notify::failure_key(&block_key, &culprit);
        let block = blocks.get(&block_key);
        let display_name = block
            .map(|b| b.display_name.clone())
            .unwrap_or_else(|| block_display_name(&block_key));
        let items: Vec<&Item> = rows.iter().map(|r| &r.item).collect();
        let timed_out = block.is_some_and(|b| b.timed_out);
        let output_tail = block.map(|b| b.output_tail.as_str()).unwrap_or("");
        let text = notify::format_grouped_failure_text(
            &display_name,
            &culprit,
            &items,
            timed_out,
            config.timeout_secs,
            output_tail,
        );
        let paths = build_tell_paths(repo, config, &block_key, &culprit, &items);
        let content_hash = hash_tell_content(&text, &paths);
        let anchor_main = if unverified.contains(&block_key) {
            block
                .and_then(|b| b.last_tested_commit.as_deref())
                .unwrap_or(main)
                .to_string()
        } else {
            main.to_string()
        };
        let target = resolve_tell_target(repo, config, &culprit);
        desired.insert(
            tell_key.clone(),
            DesiredTell {
                tell_key,
                block_key,
                display_name,
                culprit_commit: culprit,
                text,
                paths,
                content_hash,
                anchor_main,
                target,
            },
        );
    }
    desired
}

fn block_display_name(block_key: &str) -> String {
    block_key
        .strip_prefix("block:")
        .unwrap_or(if block_key == "@all" {
            "all"
        } else {
            block_key
        })
        .to_string()
}

fn build_tell_paths(
    repo: &Repo,
    config: &Config,
    block_key: &str,
    culprit: &str,
    items: &[&Item],
) -> Vec<String> {
    let mut paths = repo.commit_paths(culprit).unwrap_or_default();
    narrow_to_block(config, block_key, &mut paths);
    for item in items {
        if let Some(p) = item.path()
            && !p.is_empty()
        {
            paths.push(p.to_string());
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

fn hash_tell_content(text: &str, paths: &[String]) -> String {
    let mut buf = Vec::new();
    push_field(&mut buf, text);
    for path in paths {
        push_field(&mut buf, path);
    }
    sha256_hex(&buf)
}

fn resolve_tell_target(repo: &Repo, config: &Config, culprit: &str) -> TellTarget {
    let msg = repo.commit_message(culprit).unwrap_or_default();
    let change = trailers(&msg, "Aigit-Change").pop();
    let lookup = match &change {
        None => Err(DirMiss {
            reason: "external_commit",
            unseen: false,
            path: None,
        }),
        Some(ch) => notify::dir_of(repo, ch),
    };
    match lookup {
        Ok(dir) => TellTarget::Local(dir),
        Err(miss) if miss.belongs_elsewhere(config) => TellTarget::Remote,
        Err(miss) => TellTarget::Held {
            reason: miss.reason,
            dir: miss.path,
            change,
        },
    }
}

/// Whether `db` has stale delivered `tells` needing `--clear`, unconfirmed
/// tells, or retryable `held_tells` that `_tick` / next round should retry.
pub(crate) fn has_tells_work(
    db: &StateDb,
    config: &Config,
    main: &str,
    retry_held: bool,
) -> Result<bool> {
    if retry_held && db.has_retryable_held_tells()? {
        return Ok(true);
    }
    let desired_keys: BTreeSet<String> = db
        .list_failures()?
        .into_iter()
        .filter(|r| config.has_any_unit_key(&r.block_key) && r.state == "failing")
        .filter_map(|r| {
            r.culprit_commit
                .map(|c| notify::failure_key(&r.block_key, &c))
        })
        .collect();
    let unverified = crate::evidence::unverified(db)?;
    for tell in db.list_tells()? {
        if !desired_keys.contains(&tell.tell_key) {
            return Ok(true);
        }
        if retry_held && !unverified.contains(&tell.block_key) && tell.confirmed_main != main {
            return Ok(true);
        }
    }
    Ok(false)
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

pub(crate) fn mark_checking(repo: &Repo, db: &StateDb) -> Result<()> {
    for tell in db.list_tells()? {
        let _ = notify::mark_checking(repo, &tell.target_dir, &tell.tell_key);
    }
    Ok(())
}

/// On error restore each delivered issue on the exact main the agent had before the round.
pub(crate) fn release_checking_on_error(repo: &Repo, db: &StateDb, config: &Config) -> Result<()> {
    let _lock = db.lock_tells()?;
    let blocks: BTreeMap<String, BlockRecord> = db
        .list_blocks()?
        .into_iter()
        .map(|b| (b.block_key.clone(), b))
        .collect();
    let failures = db.list_failures()?;
    let empty = BTreeSet::new();
    for tell in db.list_tells()? {
        if notify::confirm_tell(repo, &tell.target_dir, &tell.tell_key, &tell.confirmed_main) {
            continue;
        }
        let desired = compute_desired_tells(
            repo,
            config,
            &blocks,
            &failures,
            &tell.confirmed_main,
            &empty,
        );
        if let Some(want) = desired.get(&tell.tell_key) {
            let _ = notify::send_tell(
                repo,
                &tell.target_dir,
                &tell.tell_key,
                &want.text,
                &want.paths,
                &tell.confirmed_main,
            );
        }
    }
    Ok(())
}

/// Drain every persisted `tests_gone` row in `pending_tells`.
/// `gone_clear` deletes its row ONLY when `clear_key` succeeds (or `dir_gone`).
pub fn flush_pending_tells(repo: &Repo, db: &StateDb, _config: &Config) -> Result<()> {
    for p in list_pending_tells(db)? {
        match p.action.as_str() {
            "gone_send" => flush_gone_send(repo, db, &p.target_dir, &p)?,
            "gone_clear" => match notify::clear_key(repo, &p.target_dir, &p.tell_key) {
                Ok(()) | Err("dir_gone") => {
                    delete_pending_tell(db, &p.target_dir, &p.tell_key)?;
                }
                Err(_) => {}
            },
            _ => return crate::err("format", "测试待办的操作类型不受支持"),
        }
    }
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

pub fn list_pending_tells(db: &StateDb) -> Result<Vec<PendingTell>> {
    let mut stmt = db.conn().prepare(
        "SELECT target_dir, tell_key, action, main_commit, payload
         FROM pending_tells ORDER BY target_dir, tell_key",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(PendingTell {
            target_dir: r.get(0)?,
            tell_key: r.get(1)?,
            action: r.get(2)?,
            main_commit: r.get(3)?,
            payload: r.get(4)?,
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
            target_dir, tell_key, action, main_commit, new_blocks, payload
         ) VALUES(?1, ?2, ?3, ?4, '[]', ?5)",
        params![p.target_dir, p.tell_key, p.action, p.main_commit, p.payload],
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
