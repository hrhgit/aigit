//! Reconciling SQLite state with `refs/aigit/main`: the single recovery path.
use super::db::{column, event, mark_stale, meta_get, meta_set, row, rows};
use super::{MAIN, Store, failpoint, now, test_pause};
use crate::error::{Error, Result, err};
use crate::git::{Git, Logged, trailers};
use crate::message::trailers as key;
use crate::queue;
use rusqlite::{Connection, params};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

/// Main as it is, next to what was recorded of it.
#[derive(Default)]
struct Seen {
    main: String,
    /// The main that was recorded last.
    last: Option<String>,
    /// Main does not continue from `last`: the ref was moved directly outside aigit.
    rewritten: bool,
    /// The commits to read: the new ones, or after a rewrite all of them.
    commits: Vec<Logged>,
}

/// The entries whose candidate `commit` is have landed, whatever their outcome
/// says. Returns their entry ids.
pub(crate) fn landed_candidate(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
) -> Result<Vec<i64>> {
    let made = column::<i64>(
        db,
        "SELECT id FROM queue WHERE candidate=?1 ORDER BY id",
        [commit],
    )?;
    for &id in &made {
        queue::settle_landed_in(db, id, commit, prev_main, false)?;
    }
    Ok(made)
}

/// Settle local rollback entries matching `(target, upto)` (plus any entry
/// whose candidate is `commit`). Every still-active rollback asking for the
/// same `(target, upto)` means the same rollback and becomes `landed`.
fn settle_rollback(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
    target: &str,
    upto: &str,
) -> Result<Option<i64>> {
    let made = landed_candidate(db, commit, prev_main)?;
    let asked = column::<i64>(
        db,
        "SELECT id FROM queue
         WHERE kind='rollback' AND target=?1 AND upto=?2 AND outcome IS NULL
         ORDER BY id",
        [target, upto],
    )?;
    let mut shifted = Vec::new();
    for &id in &asked {
        if queue::settle_landed_in(db, id, commit, prev_main, true)? {
            shifted.push(id);
        }
    }
    Ok(made.last().or_else(|| shifted.last()).copied())
}

/// Record `commit` as reverting `landing` in `reverted` and, for single-revert
/// commits (not rollbacks), settle matching active revert queue entries.
/// Returns `Ok(None)` if `landing` was already recorded in `reverted`.
fn record_reverted(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
    landing: &str,
    is_rollback: bool,
) -> Result<Option<Option<i64>>> {
    let made = if is_rollback {
        vec![]
    } else {
        landed_candidate(db, commit, prev_main)?
    };
    let added = db.execute(
        "INSERT OR IGNORE INTO reverted(landing, main_commit, created) VALUES(?1, ?2, ?3)",
        params![landing, commit, now()],
    )?;
    if added == 0 {
        return Ok(None);
    }
    if is_rollback {
        // A rollback marks reverted landings in `reverted`; separate active
        // `revert` entries end as `noop` on the next `pass` (`QueueV3/Model.lean`).
        return Ok(Some(None));
    }
    let asked = column::<i64>(
        db,
        "SELECT id FROM queue WHERE kind='revert' AND reverts=?1 AND outcome IS NULL ORDER BY id",
        [landing],
    )?;
    let mut shifted = Vec::new();
    for &id in &asked {
        if queue::settle_landed_in(db, id, commit, prev_main, true)? {
            shifted.push(id);
        }
    }
    Ok(Some(made.last().or_else(|| shifted.last()).copied()))
}

/// Inside `record`: `commit` on main takes `landing` back out. `false`: what
/// it names is not a landing here, or one taken back already, and it counts
/// as a commit from outside.
///
/// The change was done because that landing was in main; it is not any more,
/// so the change is open again. One closed for another reason stays closed.
fn taken_back(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
    landing: &str,
    undone: &HashSet<String>,
    rollback_entry: Option<i64>,
    is_rollback: bool,
) -> Result<bool> {
    let sql = "SELECT change_id, version FROM landings WHERE main_commit=?1";
    let Some((change, version)) = row::<(String, String)>(db, sql, [landing])? else {
        return Ok(false);
    };
    let Some(entry) = record_reverted(db, commit, prev_main, landing, is_rollback)? else {
        return Ok(false);
    };
    if undone.contains(landing) {
        return Ok(true);
    }
    let reopened = db.execute(
        "UPDATE changes SET state='open', closed=NULL, close_reason=NULL
         WHERE id=?1 AND state='closed' AND close_reason='landed'",
        [&change],
    )? > 0;
    let who = match crate::names::landing_who(db, landing)? {
        Some(w) => Some(w),
        None => crate::names::change_who(db, &change)?,
    };
    let data = json!({
        "entry": entry.or(rollback_entry), "landing": landing, "version": version, "main": commit,
        "reopened": reopened, "who": who.map(|w| w.to_json()),
    });
    event(db, "reverted", Some(&change), data)?;
    Ok(true)
}

/// Main was found missing: it starts where `branch` is. Git is asked to make
/// the ref only if there is none: of two programs that both find none, one
/// starts it and the other finds it started. (Made without that check, the
/// second could put main back from where a landing had just taken it.)
fn start_main(git: &Git, branch: &str) -> Result<String> {
    test_pause("start_main");
    let Some(tip) = git.ref_commit(&format!("refs/heads/{branch}"))? else {
        // Started by someone else meanwhile, and the branch gone since.
        if let Some(main) = git.ref_commit(MAIN)? {
            return Ok(main);
        }
        let text = format!("主干 {MAIN} 不存在，也没有分支 {branch} 可以让它从那里开始");
        return err("no_main", text);
    };
    match git.update_ref(MAIN, &tip, Some(""), None)? {
        crate::git::RefUpdate::Moved | crate::git::RefUpdate::AlreadyThere => Ok(tip),
        crate::git::RefUpdate::Raced { now: Some(main) } => Ok(main),
        crate::git::RefUpdate::Raced { now: None } => {
            err("no_main", format!("没能建立主干 {MAIN}"))
        }
        crate::git::RefUpdate::LockBusy { detail } => match git.ref_commit(MAIN)? {
            Some(main) => Ok(main),
            None => {
                let e = Error::new("no_main", format!("没能建立主干 {MAIN}"));
                Err(e.with(json!({"detail": detail})))
            }
        },
    }
}

/// Record one first-parent commit on main. Returns `true` if it counted as an
/// external (non-aigit) commit.
fn record_commit(
    db: &Connection,
    c: &Logged,
    known: &HashSet<(String, String)>,
    undone: &HashSet<String>,
    taken: &HashSet<String>,
) -> Result<bool> {
    // Main put back to an earlier commit (`queue/rollback.rs`): one commit
    // takes back every landing it names.
    let rollback_targets = trailers(&c.message, key::ROLLBACK);
    let rollback = !rollback_targets.is_empty();
    let prev_main = c.parent.as_deref();
    let rollback_entry = if rollback {
        let target = rollback_targets
            .last()
            .map(String::as_str)
            .filter(|s| !s.is_empty());
        let upto = trailers(&c.message, key::ROLLBACK_UPTO)
            .pop()
            .filter(|s| !s.is_empty());
        match (target, upto.as_deref()) {
            (Some(target), Some(upto)) => settle_rollback(db, &c.id, prev_main, target, upto)?,
            _ => None,
        }
    } else {
        None
    };
    let reverts = trailers(&c.message, key::REVERT);
    if rollback || !reverts.is_empty() {
        let mut any = false;
        for landing in &reverts {
            any |= taken_back(
                db,
                &c.id,
                prev_main,
                landing,
                undone,
                rollback_entry,
                rollback,
            )?;
        }
        return Ok(!any && !rollback);
    }
    let change = trailers(&c.message, key::CHANGE).pop();
    let version = trailers(&c.message, key::VERSION).pop();
    let (Some(change), Some(version)) = (change, version) else {
        return Ok(true);
    };
    let who = crate::names::from_commit(&c.author, &c.message);
    let announce =
        |change: &str, version: &str| !known.contains(&(change.to_string(), version.to_string()));
    Ok(!crate::landing::record(
        db, &c.id, prev_main, &change, &version, &who, &announce, taken,
    )?)
}

impl Store {
    /// Bring the database in line with main. This is the only recovery path:
    /// a landing commit names the version it came from, so whatever was
    /// interrupted, reading main tells us what has landed. Returns main.
    ///
    /// Main normally only grows, and only the new commits are read. If it does
    /// not continue from what was seen last (someone reset or rewrote it), all
    /// of its history is read again: a landing that is no longer in main is no
    /// longer a landing.
    pub(crate) fn reconcile(&self) -> Result<String> {
        if self.sync_merge_rules()? {
            self.reconciled_main.take();
        } else {
            let cached = self.reconciled_main.borrow().clone();
            if let Some(cached) = cached {
                if self.git.ref_commit(MAIN)?.as_deref() == Some(cached.as_str()) {
                    return Ok(cached);
                }
                self.reconciled_main.take();
            }
        }
        let (main, news) = self.record_main()?;
        if news {
            let final_main = if queue::has_active(&self.db)? {
                queue::pass_after_reconcile(self)?
            } else {
                main
            };
            return self.recorded(final_main);
        }
        crate::conflict::catch_up(self); // a refresh that was cut short
        if self.refresh_errors.borrow().is_empty() {
            *self.reconciled_main.borrow_mut() = Some(main.clone());
        }
        Ok(main)
    }

    /// Reconcile main for a write path (alias of `reconcile`).
    pub(crate) fn reconcile_for_write(&self) -> Result<String> {
        self.reconcile()
    }

    /// `reconcile` without working out the conflicts: main is recorded, and
    /// when it is newer the conflicts are left owed (the `stale` note the
    /// same write leaves), for whoever comes next. For the queue's runner,
    /// which lands one after another holding its lock and works them out
    /// once the batch is done (`queue::run`). Returns main, and whether it
    /// was newer than what was recorded.
    pub(crate) fn record_main(&self) -> Result<(String, bool)> {
        // Main is read before the database is taken, so that nobody waits
        // for git. If someone else records a newer main in between, look
        // again. If that keeps happening, read with the database held:
        // slower for the others, but nobody gets in between, so it ends.
        let tries = if std::env::var_os("AIGIT_TEST_HELD").is_some() {
            0 // test hook: read with the database held straight away
        } else {
            4
        };
        for _ in 0..tries {
            let seen = self.look()?;
            if seen.last.as_deref() == Some(seen.main.as_str()) {
                return Ok((seen.main, false));
            }
            if self.write(|db| self.record(db, &seen))? {
                self.reconciled_main.borrow_mut().take();
                failpoint("after_main");
                return Ok((seen.main, true));
            }
        }
        let (main, news) = self.write(|db| {
            let seen = self.look()?;
            let news = seen.last.as_deref() != Some(seen.main.as_str());
            if news {
                self.record(db, &seen)?;
            }
            Ok((seen.main, news))
        })?;
        if news {
            self.reconciled_main.borrow_mut().take();
            failpoint("after_main");
        }
        Ok((main, news))
    }

    fn look(&self) -> Result<Seen> {
        // What was recorded is read first and main last. The other way
        // round, a main recorded by someone else in between would be newer
        // than the main read: main would seem to have been put back, and what
        // has landed since would be read again as landing anew.
        let last = self.meta("last_main")?;
        test_pause("main_read");
        let main = match self.git.ref_commit(MAIN)? {
            Some(main) => main,
            // Start `refs/aigit/main` from `main_branch` (on `init` or manual
            // deletion recovery, `not-doing.md`).
            None => start_main(&self.git, &self.main_branch)?,
        };
        let mut seen = Seen {
            main,
            last,
            ..Seen::default()
        };
        let Some(last) = seen.last.clone().filter(|l| *l != seen.main) else {
            return Ok(seen);
        };
        // Main continues from what was seen last when that commit is on main's
        // first-parent line (not reachable only as a merge's second parent):
        // landings are the commits on the first-parent line, in that order.
        // One pass walks until `last` (incremental) or root (full rewrite).
        let (continues, commits) = self.git.log_first_parent_or_all(&last, &seen.main)?;
        seen.commits = commits;
        if !continues {
            seen.rewritten = true;
        }
        Ok(seen)
    }

    /// Inside a write transaction: record what `look` saw. `false`: someone
    /// else has recorded something since, and nothing is written.
    fn record(&self, db: &Connection, seen: &Seen) -> Result<bool> {
        if meta_get(db, "last_main")? != seen.last {
            return Ok(false);
        }
        let mut known: HashSet<(String, String)> = HashSet::new();
        let mut undone = HashSet::new();
        if seen.rewritten {
            known = rows(db, "SELECT change_id, version FROM landings", [])?
                .into_iter()
                .collect();
            undone = column(db, "SELECT landing FROM reverted", [])?
                .into_iter()
                .collect();
            db.execute("DELETE FROM landings", [])?;
            db.execute("DELETE FROM reverted", [])?;
        }
        // Landings taken back by a commit read here. One of them read again
        // (main read anew after a rewrite) is not what was asked for since by
        // a request for the same version: that is not in main.
        let taken: HashSet<String> = seen
            .commits
            .iter()
            .flat_map(|c| trailers(&c.message, key::REVERT))
            .collect();
        let mut external = 0;
        for c in &seen.commits {
            if record_commit(db, c, &known, &undone, &taken)? {
                external += 1;
            }
        }
        if seen.last.is_some() {
            // Not counted when main was read anew.
            let external = (!seen.rewritten).then_some(external);
            let data = json!({
                "from": seen.last,
                "to": seen.main,
                "external": external,
                "rewritten": seen.rewritten,
            });
            event(db, "main_advanced", None, data)?;
        }
        meta_set(db, "last_main", &seen.main)?;
        mark_stale(db, "")?;
        Ok(true)
    }

    /// Record an advisory conflict-refresh failure so the caller can report it
    /// without rolling back the committed main/version update.
    pub(crate) fn note_refresh_error(&self, error: Error) {
        self.refresh_errors.borrow_mut().push(error);
    }

    /// A newer main was recorded: the conflicts have to be worked out again.
    /// A failure is noted for the caller to report (`take_refresh_errors`).
    pub(crate) fn recorded(&self, main: String) -> Result<String> {
        if let Err(error) = crate::conflict::refresh(self, None) {
            // The transaction that recorded main already left an all-changes
            // stale note. The refresh only clears it when its results commit.
            self.note_refresh_error(error);
        } else if self.refresh_errors.borrow().is_empty() {
            *self.reconciled_main.borrow_mut() = Some(main.clone());
        }
        Ok(main)
    }
}

/// Summary returned when `landings`, `reverted`, and `meta.last_main` agree
/// with `refs/aigit/main`'s first-parent git history.
pub(super) struct MainCheck {
    pub(super) main: String,
    pub(super) commits: usize,
    pub(super) landings: usize,
    pub(super) reverted: usize,
}

/// Verify inside a transaction (or read-only inspection) that `meta.last_main`,
/// `landings`, and `reverted` match `refs/aigit/main`'s first-parent history
/// under the exact same trailer rules as `record_commit`, without writing
/// anything or emitting events.
pub(super) fn verify_main_history(git: &Git, db: &Connection) -> Result<MainCheck> {
    let Some(main) = git.ref_commit(MAIN)? else {
        return err("reconcile", format!("主干引用 {MAIN} 不存在，无法核对主干"));
    };
    let last_main = meta_get(db, "last_main")?;
    if last_main.as_deref() != Some(main.as_str()) {
        let recorded = last_main.as_deref().unwrap_or("无");
        return err(
            "reconcile",
            format!(
                "核对主干未通过：库里记的 last_main（{recorded}）和当前主干 {MAIN}（{main}）不一致"
            ),
        );
    }
    let versions: HashSet<(String, String)> =
        rows(db, "SELECT commit_sha, change_id FROM versions", [])?
            .into_iter()
            .collect();
    let commits = git.log_first_parent(None, &main)?;
    let mut exp_landings: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut exp_reverted: BTreeMap<String, String> = BTreeMap::new();
    for c in &commits {
        let rollback = !trailers(&c.message, key::ROLLBACK).is_empty();
        let reverts = trailers(&c.message, key::REVERT);
        if rollback || !reverts.is_empty() {
            for landing in reverts {
                if exp_landings.contains_key(&landing) {
                    exp_reverted.entry(landing).or_insert_with(|| c.id.clone());
                }
            }
            continue;
        }
        let change = trailers(&c.message, key::CHANGE).pop();
        let version = trailers(&c.message, key::VERSION).pop();
        if let (Some(change), Some(version)) = (change, version)
            && versions.contains(&(version.clone(), change.clone()))
        {
            exp_landings
                .entry(c.id.clone())
                .or_insert((change, version));
        }
    }
    let db_landings: BTreeMap<String, (String, String)> = rows::<(String, String, String)>(
        db,
        "SELECT main_commit, change_id, version FROM landings",
        [],
    )?
    .into_iter()
    .map(|(m, c, v)| (m, (c, v)))
    .collect();
    let db_reverted: BTreeMap<String, String> =
        rows::<(String, String)>(db, "SELECT landing, main_commit FROM reverted", [])?
            .into_iter()
            .collect();
    if let Some(msg) = diff_main_tables(&exp_landings, &db_landings, &exp_reverted, &db_reverted) {
        return err("reconcile", msg);
    }
    Ok(MainCheck {
        main,
        commits: commits.len(),
        landings: db_landings.len(),
        reverted: db_reverted.len(),
    })
}

fn diff_main_tables(
    exp_l: &BTreeMap<String, (String, String)>,
    db_l: &BTreeMap<String, (String, String)>,
    exp_r: &BTreeMap<String, String>,
    db_r: &BTreeMap<String, String>,
) -> Option<String> {
    let mut parts = Vec::new();
    let missing_l: Vec<&str> = exp_l
        .keys()
        .filter(|k| !db_l.contains_key(*k))
        .map(String::as_str)
        .collect();
    let extra_l: Vec<&str> = db_l
        .keys()
        .filter(|k| !exp_l.contains_key(*k))
        .map(String::as_str)
        .collect();
    let bad_l: Vec<&str> = exp_l
        .iter()
        .filter(|(k, v)| db_l.get(*k).is_some_and(|dv| dv != *v))
        .map(|(k, _)| k.as_str())
        .collect();
    if !missing_l.is_empty() {
        parts.push(format!(
            "主干上有 {} 条落地不在 landings 表里（如 {}）",
            missing_l.len(),
            missing_l[0]
        ));
    }
    if !extra_l.is_empty() {
        parts.push(format!(
            "landings 表里有 {} 条不在主干第一父提交线上（如 {}）",
            extra_l.len(),
            extra_l[0]
        ));
    }
    if !bad_l.is_empty() {
        parts.push(format!(
            "landings 表里有 {} 条的改动/版本与主干提交不一致（如 {}）",
            bad_l.len(),
            bad_l[0]
        ));
    }
    let missing_r: Vec<&str> = exp_r
        .keys()
        .filter(|k| !db_r.contains_key(*k))
        .map(String::as_str)
        .collect();
    let extra_r: Vec<&str> = db_r
        .keys()
        .filter(|k| !exp_r.contains_key(*k))
        .map(String::as_str)
        .collect();
    let bad_r: Vec<&str> = exp_r
        .iter()
        .filter(|(k, v)| db_r.get(*k).is_some_and(|dv| dv != *v))
        .map(|(k, _)| k.as_str())
        .collect();
    if !missing_r.is_empty() {
        parts.push(format!(
            "主干上有 {} 条撤回不在 reverted 表里（如 {}）",
            missing_r.len(),
            missing_r[0]
        ));
    }
    if !extra_r.is_empty() {
        parts.push(format!(
            "reverted 表里有 {} 条不在主干上（如 {}）",
            extra_r.len(),
            extra_r[0]
        ));
    }
    if !bad_r.is_empty() {
        parts.push(format!(
            "reverted 表里有 {} 条撤回提交号与主干不一致（如 {}）",
            bad_r.len(),
            bad_r[0]
        ));
    }
    (!parts.is_empty()).then(|| format!("核对主干未通过：{}", parts.join("；")))
}
