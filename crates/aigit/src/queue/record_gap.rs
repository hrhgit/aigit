//! Check due worktrees after the queue and follow phases.
use super::record_db::{Directory, Observation};
use crate::center::Center;
use crate::workdir::{Record, TryOpen, WorkDir, tracked_identity, worktree};
use aigit_core::error::{Error, Result};
use aigit_core::platform::{LockContext, now, os_str_from_bytes, path_bytes};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// Reason of a directory that another command is using.
const BUSY: &str = "command_busy";
/// How long a due backfill waits for the directory.
const BUSY_WAIT: Duration = Duration::from_secs(2);

fn is_due_gap(old: &Observation, cutoff: i64) -> bool {
    matches!(old.record, Record::Gap { .. }) && old.since.is_some_and(|first| first <= cutoff)
}

fn interval(center: &Center) -> i64 {
    i64::try_from(center.git.config_secs("aigit.recordAfter", 600).as_secs()).unwrap_or(i64::MAX)
}

pub(super) fn pending(center: &Center) -> Result<Option<i64>> {
    if !center.cli.record_inventory_ready()? {
        // The first inventory registers all previously unknown dirs at zero.
        return Ok(Some(0));
    }
    center
        .cli
        .latest_record_due(now().saturating_sub(interval(center)).max(0))
}

pub(crate) fn connected(center: &Center, wd: &WorkDir) -> Result<()> {
    if let Some(id) = tracked_identity(&wd.gitdir) {
        center.cli.register_record_dirs(
            &[Directory {
                id: id.0,
                gitdir: path_bytes(wd.gitdir.as_os_str())?,
                dir: wd.root.to_string_lossy().into_owned(),
            }],
            false,
            now(),
        )?;
    }
    Ok(())
}

pub(super) fn run(center: &Center) -> Result<()> {
    if !center.cli.record_inventory_ready()? {
        let dirs = worktree::record_candidates(center)
            .into_iter()
            .map(|(root, gitdir, id)| {
                Ok(Directory {
                    id: id.0,
                    gitdir: path_bytes(gitdir.as_os_str())?,
                    dir: root.to_string_lossy().into_owned(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        center.cli.register_record_dirs(&dirs, true, 0)?;
    }
    let cutoff = now().saturating_sub(interval(center)).max(0);
    let dirs = center.cli.due_record_dirs(cutoff)?;
    aigit_core::platform::test_pause("record_selected");
    let workers = dirs.len().min(crate::follow::WORKERS);
    if workers <= 1 {
        return dirs
            .into_iter()
            .try_for_each(|dir| process(center, dir, cutoff));
    }
    let common = &center.git.common;
    let jobs = Mutex::new(dirs.into_iter());
    let context = LockContext::capture();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| -> Result<()> {
                    let _frame = context.enter();
                    let center = Center::open(common)?;
                    loop {
                        let job = jobs.lock().expect("record check jobs").next();
                        let Some(dir) = job else { return Ok(()) };
                        process(&center, dir, cutoff)?;
                    }
                })
            })
            .collect();
        for handle in handles {
            handle
                .join()
                .map_err(|_| Error::new("workdir", "核对工作线程异常退出"))??;
        }
        Ok(())
    })
}

fn process(center: &Center, mut dir: Directory, cutoff: i64) -> Result<()> {
    let old = center.cli.record_observation(&dir.id)?;
    if old.as_ref().is_some_and(|obs| obs.checked > cutoff) {
        return Ok(());
    }
    let Some(gitdir) = os_str_from_bytes(&dir.gitdir).map(PathBuf::from) else {
        return save_unknown(
            center,
            &dir,
            old.as_ref(),
            Record::unknown("unsupported_path", "无法解码目录的 Git 元数据路径"),
        );
    };
    let root = match worktree::locate_gitdir_path(center, &gitdir, Some(&dir.id)) {
        worktree::Location::Live { root } => root,
        worktree::Location::Gone => return center.cli.remove_record_dir(&dir),
        worktree::Location::Unreachable { why } => {
            return save_unknown(
                center,
                &dir,
                old.as_ref(),
                Record::unknown("worktree_missing", why),
            );
        }
    };
    dir.dir = root.to_string_lossy().into_owned();
    // Another runner bringing the directory up to main holds it only briefly;
    // giving up would put the backfill off by a whole interval.
    let wait = match &old {
        Some(obs) if is_due_gap(obs, cutoff) => BUSY_WAIT,
        _ => Duration::ZERO,
    };
    let mut wd = match WorkDir::try_open_readonly_at(center, root, gitdir, wait) {
        Ok(TryOpen::Free(wd)) => wd,
        Err(error) => return save_unknown(center, &dir, old.as_ref(), Record::failed(error)),
        _ => {
            return save_unknown(
                center,
                &dir,
                old.as_ref(),
                Record::unknown(BUSY, "有命令正在使用工作目录"),
            );
        }
    };
    if tracked_identity(&wd.gitdir)
        .as_ref()
        .map(|id| id.0.as_str())
        != Some(dir.id.as_str())
    {
        return center.cli.remove_record_dir(&dir);
    }
    // A runner that finds the directory busy while we hold it saw us: its note
    // is no check, and what was known before we took the directory still stands.
    let old = match center.cli.record_observation(&dir.id)? {
        Some(Observation {
            record: Record::Unknown { reason, .. },
            ..
        }) if reason == BUSY => old,
        latest => latest,
    };
    if old.as_ref().is_some_and(|obs| obs.checked > cutoff) {
        return Ok(());
    }
    center.done();
    let main = match center.main_info(true) {
        Ok(info) => info.main,
        Err(error) => return save_unknown(center, &dir, old.as_ref(), Record::failed(error)),
    };
    let check = wd.check_record(center, &main);
    let checked = now();
    let mut observation = Observation {
        since: since(
            old.as_ref(),
            &check.record,
            check.last_version.as_deref(),
            checked,
        ),
        record: check.record.clone(),
        version: check.last_version.clone(),
        checked,
        revision: 0,
    };
    if matches!(check.record, Record::Gap { .. })
        && old
            .as_ref()
            .is_some_and(|old| is_due_gap(old, cutoff) && old.version == check.last_version)
    {
        match check.backfill(center, &mut wd) {
            Ok(true) => {
                observation.record = Record::Clean;
                observation.version = wd.state.last_version.clone();
                observation.since = None;
            }
            Ok(false) => {}
            Err(error) => {
                let record = Record::failed(error);
                observation.record = match record {
                    Record::Unknown { reason, message } if reason == "sample_failed" => {
                        Record::unknown("backfill_failed", message)
                    }
                    _ => record,
                };
            }
        }
    }
    center.cli.save_record(&dir, None, &observation)
}

fn save_unknown(
    center: &Center,
    dir: &Directory,
    old: Option<&Observation>,
    record: Record,
) -> Result<()> {
    let checked = now();
    let version = old.and_then(|old| old.version.clone());
    let since = since(old, &record, version.as_deref(), checked);
    center.cli.save_record(
        dir,
        Some(old.map_or(0, |old| old.revision)),
        &Observation {
            record,
            since,
            version,
            checked,
            revision: 0,
        },
    )
}

fn since(
    old: Option<&Observation>,
    record: &Record,
    version: Option<&str>,
    checked: i64,
) -> Option<i64> {
    if matches!(record, Record::Clean) {
        return None;
    }
    let old_since = old
        .filter(|old| {
            old.version.as_deref() == version
                && !matches!(old.record, Record::Clean)
                && (matches!(record, Record::Unknown { .. })
                    || matches!(old.record, Record::Gap { .. }))
        })
        .and_then(|old| old.since);
    old_since.or(Some(checked))
}

pub(crate) fn add_status(center: &Center, report: &mut Value) -> Result<()> {
    let id = report["dir_id"].as_str();
    let cutoff = now().saturating_sub(interval(center)).max(0);
    let prior = id
        .map(|id| center.cli.record_observation(id))
        .transpose()?
        .flatten();
    let other = center.cli.other_record_dirs(id, cutoff)?;
    if report["record"].is_object() {
        let current = &mut report["record"];
        let since = prior
            .filter(|old| {
                old.record.report()["state"] == current["state"]
                    && old.version.as_deref() == current["last_version"].as_str()
            })
            .and_then(|old| old.since);
        current["since"] = json!(since);
        current["alarm"] = json!(since.is_some_and(|first| first <= cutoff));
    }
    report["record_dirs"] = json!(other);
    Ok(())
}
