//! CLI-side queue runner (`aigit queue run`) and background runner kickoff (`kick_runner`).
//!
//! Only one runner runs at a time, serialized by an exclusive lock on
//! `runner.lock`. During the `pre-land` check-asking loop, `runner.lock` is
//! exported in `AIGIT_LOCKS` so nested `land`/`revert`/`queue wait` fail fast
//! with `nested`. Before `after_batch` / `spread`, `runner.lock` is unexported
//! from `AIGIT_LOCKS` while staying OS-locked so `followCommand` can still run
//! `queue wait` and `runner_alive` remains true for the runner's full lifetime.
use super::ask;
use super::spread::{
    BusyLock, SPREAD_SEEN, enlisted_gitdirs, needs_spread, needs_spread_at, spread,
};
use crate::center::{Center, MainInfo};
use crate::mirror::{self, AlignResult};
use crate::plugin::{exec, pre_land};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{self, LockGuard, lock_at, now, try_take};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Exclusive runner lock file inside `<data-dir>`.
pub const RUNNER_LOCK: &str = "runner.lock";

/// Default `aigit.reaskAfter` seconds (10 minutes; 0 disables re-asking).
const DEFAULT_REASK_SECS: u64 = 600;
/// Cap on consecutive zero-progress post-unlock re-loops triggered solely by
/// transient locks freeing.
const MAX_BUSY_RELOOPS: u8 = 4;

/// Try to take the exclusive runner lock (`runner.lock`) without blocking.
pub fn try_runner_lock(data_dir: &Path) -> Result<Option<LockGuard>> {
    LockGuard::try_take(&data_dir.join(RUNNER_LOCK))
}

/// Start `aigit queue run` in the background unless `AIGIT_NO_RUNNER` is set or
/// a runner already holds `runner.lock`.
///
/// Wakeups are never lost without a separate `.kick` file: every caller finishes
/// its state mutation (queue write, main ref move, `spread_seen` delete, or
/// releasing `aigit-work.lock`) BEFORE testing `runner.lock`, and the active
/// runner re-checks real state (queue work, `spread_seen`/newly enlisted
/// worktrees/freed busy locks, and `main` branch alignment) AFTER dropping
/// `runner.lock` (the exact same lock-drop + real-state recheck used by
/// `aigit plugin run`).
/// Returns `true` if a runner is now active (either already holding `runner.lock`
/// or freshly spawned), `false` otherwise.
fn spawn_runner(common: &Path, data_dir: &Path) -> bool {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return false;
    }
    let ready = || try_take(&lock_at(&data_dir.join(RUNNER_LOCK))?);
    match ready() {
        Ok(true) => {}
        Ok(false) => return true,
        Err(error) => {
            eprintln!("aigit: 没能检查队列处理程序的锁：{error}");
            return false;
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let common_text = common.to_string_lossy().into_owned();
    let log = data_dir.join("queue.log");
    if let Err(e) =
        platform::spawn_detached(&exe, &["-C", &common_text, "queue", "run"], common, &log)
    {
        eprintln!("aigit: 没能启动队列处理程序：{e}");
        return false;
    }
    true
}

/// Next check to invoke for an active queue entry (`pre-land` check `by`).
/// Kernel `op: "queue"` runs `pass` before returning, so candidate building,
/// fail rejections, and all-passed landings happen automatically on read.
struct AskWork {
    entry: Value,
    by: String,
    is_reask: bool,
}

fn find_next_work(
    entries: &[Value],
    reask_after: i64,
    ts: i64,
    reasked: &HashSet<(i64, String, String)>,
) -> Option<AskWork> {
    for entry in entries {
        let Some(cand) = entry["candidate"].as_str().filter(|c| !c.is_empty()) else {
            continue;
        };
        let entry_id = entry["entry"].as_i64().unwrap_or(0);
        let checks = entry["checks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        for c in checks {
            let Some(by) = c["by"].as_str() else {
                continue;
            };
            match c["decision"].as_str() {
                Some("pass") => continue,
                None => {
                    return Some(AskWork {
                        entry: entry.clone(),
                        by: by.to_string(),
                        is_reask: false,
                    });
                }
                Some("pending") => {
                    let key = (entry_id, cand.to_string(), by.to_string());
                    let due = reask_after > 0
                        && !reasked.contains(&key)
                        && c["time"].as_i64().is_some_and(|t| ts - t >= reask_after);
                    if due {
                        return Some(AskWork {
                            entry: entry.clone(),
                            by: by.to_string(),
                            is_reask: true,
                        });
                    }
                    // Stop asking later checks on this entry while this one is pending.
                    break;
                }
                _ => break,
            }
        }
    }
    None
}

/// Whether the queue currently has askable or due-reask work (used by
/// `kick_runner` and `mirror::align`).
pub fn has_queue_work(center: &Center) -> Result<bool> {
    let empty = HashSet::new();
    has_queue_work_with(center, &empty)
}

fn has_queue_work_with(center: &Center, reasked: &HashSet<(i64, String, String)>) -> Result<bool> {
    let info = center.main_info(true)?;
    if info.wanted == 0 {
        return Ok(false);
    }
    has_queue_work_when_wanted(center, reasked)
}

fn has_queue_work_when_wanted(
    center: &Center,
    reasked: &HashSet<(i64, String, String)>,
) -> Result<bool> {
    let q = ask(center, json!({"op": "queue", "all": false}))?;
    let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if entries.is_empty() {
        return Ok(false);
    }
    let reask_after = center
        .git
        .config_secs("aigit.reaskAfter", DEFAULT_REASK_SECS)
        .as_secs() as i64;
    Ok(find_next_work(entries, reask_after, now(), reasked).is_some())
}

/// When entries are waiting (`info.wanted > 0`), read `op: "queue"` so the
/// kernel runs a `queue::pass` and report whether any check needs asking.
pub fn probe_queue_work(center: &Center, info: &MainInfo) -> bool {
    if info.wanted <= 0 {
        return false;
    }
    let empty = HashSet::new();
    has_queue_work_when_wanted(center, &empty).unwrap_or(false)
}

/// Using a fresh `info` (read AFTER any `probe_queue_work` and `close_gone`),
/// start `aigit queue run` in the background if queue checks need asking,
/// idle work directories need `spread`, or `aigit.main` needs aligning.
///
/// Returns `true` when the queue is empty (`info.wanted == 0`) and an
/// active/freshly-started runner is only catching up idle work directories
/// (`spread`), so `CenterSession::finish` can defer `plugin::kick` to that
/// runner's exit instead of racing `on-event` plugins against `spread`.
pub fn kick_runner_with(center: &Center, info: &MainInfo, queue_work: bool) -> bool {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return false;
    }
    let need_spread = !queue_work && needs_spread_at(center, Some(&info.main)).unwrap_or(false);
    let need_align = !queue_work
        && !need_spread
        && mirror::needs_align(center, Some(&info.main)).unwrap_or(false);
    if !queue_work && !need_spread && !need_align {
        return false;
    }
    let active = spawn_runner(&center.git.common, &center.dir);
    active && info.wanted == 0 && need_spread
}

/// Probe queue work (if any), re-read fresh main if a queue pass ran, and
/// start `aigit queue run` in the background when work remains.
pub fn kick_runner(center: &Center, known_main: Option<&MainInfo>) -> bool {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return false;
    }
    let first = match known_main {
        Some(info) => info.clone(),
        None => match center.main_info(true) {
            Ok(info) => info,
            Err(_) => return false,
        },
    };
    let queue_work = probe_queue_work(center, &first);
    let fresh = if first.wanted > 0 {
        center.main_info(true).unwrap_or(first)
    } else {
        first
    };
    kick_runner_with(center, &fresh, queue_work)
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn record_align(
    res: AlignResult,
    all: &mut Vec<String>,
    skip: &mut Vec<PathBuf>,
) -> Option<BusyLock> {
    if let Some(dir) = res.caught_up {
        push_unique(all, dir.to_string_lossy().into_owned());
    }
    if let Some(dir) = res.failed {
        push_unique(skip, dir);
    }
    res.busy
}

fn finish_run_reply(processed: u64, all: Vec<String>) -> (Value, String) {
    let more = match all.len() {
        0 => String::new(),
        n => format!("，把主干并进了 {n} 个工作目录"),
    };
    let r = json!({"running": false, "processed": processed, "brought": all});
    (r, format!("处理了 {processed} 个请求{more}"))
}

struct DrainResult {
    processed: u64,
    aligned_main: Option<String>,
    aligned_branch: Option<String>,
    align_busy: Option<BusyLock>,
}

/// Read the queue afresh, then close changes a landing just detached.
/// Reading it can land entries that need no `pre-land` check, and an entry
/// asked before may have landed by any verdict, so every entry `queue run`
/// handles is followed by this before the next check, `spread` or
/// `followCommand` sees the directories.
fn read_queue(center: &Center) -> Result<Value> {
    center.done();
    let q = ask(center, json!({"op": "queue", "all": false}))?;
    super::close_gone(center);
    Ok(q)
}

/// Drain askable / due-reask queue entries while `runner.lock` is exported in
/// `AIGIT_LOCKS`, then unexport and align `aigit.main`.
fn drain_queue_loop(
    center: &Center,
    lock: &mut LockGuard,
    lock_path: &Path,
    reasked: &mut HashSet<(i64, String, String)>,
    after_batch: &dyn Fn(&Center) -> AlignResult,
    all: &mut Vec<String>,
    skip: &mut Vec<PathBuf>,
) -> Result<DrainResult> {
    let mut batch_processed = 0u64;
    let mut aligned_main;
    let mut aligned_branch;
    let mut align_busy;
    loop {
        lock.reexport(lock_path);
        loop {
            let q = read_queue(center)?;
            let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let reask_after = center
                .git
                .config_secs("aigit.reaskAfter", DEFAULT_REASK_SECS)
                .as_secs() as i64;
            let Some(AskWork {
                entry,
                by,
                is_reask,
            }) = find_next_work(entries, reask_after, now(), reasked)
            else {
                break;
            };
            if is_reask {
                let id = entry["entry"].as_i64().unwrap_or(0);
                let cand = entry["candidate"].as_str().unwrap_or("").to_string();
                reasked.insert((id, cand, by.clone()));
            }
            // Whatever the outcome, the next `read_queue` closes what this
            // entry detached before anything else runs.
            if pre_land::ask_and_submit(center, &entry, &by)? {
                batch_processed += 1;
            }
        }
        // Unexport `runner.lock` from `AIGIT_LOCKS` before `after_batch` / `spread`
        // so `followCommand` can safely run `queue wait` while the OS lock keeps
        // other runners out for the runner's full lifetime.
        lock.unexport();
        aligned_main = center.git.ref_commit(MAIN).ok().flatten();
        align_busy = record_align(after_batch(center), all, skip);
        aligned_branch = mirror::state::branch_at(center).ok().flatten();

        let q = read_queue(center)?;
        let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let reask_after = center
            .git
            .config_secs("aigit.reaskAfter", DEFAULT_REASK_SECS)
            .as_secs() as i64;
        if find_next_work(entries, reask_after, now(), reasked).is_none() {
            break;
        }
    }
    Ok(DrainResult {
        processed: batch_processed,
        aligned_main,
        aligned_branch,
        align_busy,
    })
}

struct SpreadPass {
    start_main: Option<String>,
    brought_any: bool,
    skipped_busy: bool,
    errored: bool,
    busy_locks: Vec<BusyLock>,
    enlisted: Vec<PathBuf>,
    aligned_main: Option<String>,
    aligned_branch: Option<String>,
    align_busy: Option<BusyLock>,
}

/// Run up to 8 `spread` rounds while main advances, keeping `aigit.main` aligned
/// if main moved after `drain_queue_loop`.
fn spread_loop(
    center: &Center,
    mut aligned_main: Option<String>,
    mut aligned_branch: Option<String>,
    mut align_busy: Option<BusyLock>,
    after_batch: &dyn Fn(&Center) -> AlignResult,
    all: &mut Vec<String>,
    skip: &mut Vec<PathBuf>,
) -> SpreadPass {
    let mut start_main = None;
    let mut brought_any = false;
    let mut skipped_busy = false;
    let mut errored = false;
    let mut busy_locks = Vec::new();
    let mut enlisted = Vec::new();
    for _ in 0..8 {
        let outcome = match spread(center, skip) {
            Ok(outcome) => outcome,
            Err(e) => {
                eprintln!("aigit: 没能把主干带到各个工作目录：{}", e.message);
                errored = true;
                break;
            }
        };
        if !outcome.brought.is_empty() {
            brought_any = true;
        }
        for dir in outcome.brought {
            push_unique(all, dir);
        }
        if outcome.start_main.is_some() {
            start_main = outcome.start_main.clone();
            skipped_busy = outcome.skipped_busy;
            busy_locks = outcome.busy_locks;
            enlisted = outcome.enlisted;
        }
        let cur_main = center.git.ref_commit(MAIN).ok().flatten();
        if cur_main != aligned_main {
            aligned_main = cur_main.clone();
            align_busy = record_align(after_batch(center), all, skip);
            aligned_branch = mirror::state::branch_at(center).ok().flatten();
        }
        if outcome.skipped_busy && cur_main == outcome.start_main {
            break;
        }
        if !needs_spread(center).unwrap_or(false) {
            break;
        }
    }
    SpreadPass {
        start_main,
        brought_any,
        skipped_busy,
        errored,
        busy_locks,
        enlisted,
        aligned_main,
        aligned_branch,
        align_busy,
    }
}

enum Recheck {
    Done,
    Work,
    BusyFreed,
}

/// Post-unlock real-state recheck shared with `plugin run`'s design:
/// re-runs only if queue work, `spread` (main moved, `spread_seen` cleared,
/// newly enlisted worktree, or a skipped busy lock freed), or `main` branch
/// alignment (target moved or busy lock freed) is now due.
fn post_unlock_recheck(
    center: &Center,
    reasked: &HashSet<(i64, String, String)>,
    pass: &SpreadPass,
    close_busy: &[BusyLock],
    busy_reloops: u8,
) -> Result<Recheck> {
    if has_queue_work_with(center, reasked)? {
        return Ok(Recheck::Work);
    }
    let cur_main = center.git.ref_commit(MAIN).ok().flatten();
    if !pass.errored && mirror::branch::follows(center) {
        if pass.start_main.is_some()
            && enlisted_gitdirs(center)
                .ok()
                .is_some_and(|now_dirs| now_dirs.iter().any(|d| !pass.enlisted.contains(d)))
        {
            let _ = center.cli.delete(SPREAD_SEEN);
            return Ok(Recheck::Work);
        }
        if needs_spread_at(center, cur_main.as_deref()).unwrap_or(false) {
            if !pass.skipped_busy || cur_main != pass.start_main {
                return Ok(Recheck::Work);
            }
            if busy_reloops < MAX_BUSY_RELOOPS && pass.busy_locks.iter().any(BusyLock::is_free) {
                return Ok(Recheck::BusyFreed);
            }
        }
    }
    if mirror::needs_align(center, cur_main.as_deref()).unwrap_or(false) {
        let cur_branch = mirror::state::branch_at(center).ok().flatten();
        if cur_main != pass.aligned_main || cur_branch != pass.aligned_branch {
            return Ok(Recheck::Work);
        }
        if busy_reloops < MAX_BUSY_RELOOPS
            && pass.align_busy.as_ref().is_some_and(BusyLock::is_free)
        {
            return Ok(Recheck::BusyFreed);
        }
    }
    if busy_reloops < MAX_BUSY_RELOOPS && close_busy.iter().any(BusyLock::is_free) {
        return Ok(Recheck::BusyFreed);
    }
    Ok(Recheck::Done)
}

/// `aigit queue run`: hold exclusive `runner.lock`, ask `pre-land` checks and
/// submit verdicts until no checks remain to ask, align `aigit.main`, spread
/// new main to idle work directories, and run auto git maintenance.
///
/// After dropping `runner.lock`, re-checks real state (queue work, `spread`,
/// and `main` branch alignment) and loops in-process so a concurrent landing,
/// enqueue, `connect`, or workdir unlock never loses its wakeup.
pub fn run_queue(
    center: &Center,
    mut initial_lock: Option<LockGuard>,
    initial: AlignResult,
    after_batch: &dyn Fn(&Center) -> AlignResult,
) -> Result<(Value, String)> {
    let lock_path = center.lock_path(RUNNER_LOCK);
    let (mut all, mut skip) = (Vec::<String>::new(), Vec::<PathBuf>::new());
    let mut initial_busy = record_align(initial, &mut all, &mut skip);
    let mut processed = 0u64;
    let mut reasked: HashSet<(i64, String, String)> = HashSet::new();
    let mut first_pass = true;
    let mut busy_reloops = 0u8;

    loop {
        let mut lock = match initial_lock.take() {
            Some(g) => g,
            None => match try_runner_lock(&center.dir)? {
                Some(mut g) => {
                    g.unexport();
                    g
                }
                None => {
                    if first_pass {
                        let r = json!({"running": true, "processed": 0, "brought": []});
                        return Ok((r, "已经有一个处理程序在跑".to_string()));
                    }
                    break;
                }
            },
        };
        if !first_pass {
            skip.clear();
        }
        first_pass = false;
        exec::sweep(&center.dir, "hook-", Duration::ZERO);

        let drained = drain_queue_loop(
            center,
            &mut lock,
            &lock_path,
            &mut reasked,
            after_batch,
            &mut all,
            &mut skip,
        )?;
        processed += drained.processed;
        let align_busy = drained.align_busy.or_else(|| initial_busy.take());

        let pass = spread_loop(
            center,
            drained.aligned_main,
            drained.aligned_branch,
            align_busy,
            after_batch,
            &mut all,
            &mut skip,
        );
        let close_busy = super::close_done_at_main(center, true).unwrap_or_default();
        if drained.processed > 0 {
            run_maintenance(center);
        }
        if drained.processed > 0 || pass.brought_any {
            busy_reloops = 0;
        }
        drop(lock);
        center.done();

        match post_unlock_recheck(center, &reasked, &pass, &close_busy, busy_reloops)? {
            Recheck::Done => break,
            Recheck::Work => busy_reloops = 0,
            Recheck::BusyFreed => busy_reloops += 1,
        }
    }
    Ok(finish_run_reply(processed, all))
}

/// Run `git maintenance run --auto` once after a batch of work has finished.
fn run_maintenance(center: &Center) {
    center.done();
    let mut lines = Vec::new();
    match center
        .git
        .exec(&["maintenance", "run", "--auto"], &[], None)
    {
        Ok(out) => {
            if out.code != 0 {
                lines.push(format!(
                    "aigit: git maintenance run --auto 退出码 {}",
                    out.code
                ));
            }
            for text in [out.stdout.trim(), out.stderr.trim()] {
                if !text.is_empty() {
                    lines.push(text.to_string());
                }
            }
        }
        Err(e) => {
            lines.push(format!(
                "aigit: 没能运行 git maintenance run --auto：{}",
                e.message
            ));
        }
    }
    if lines.is_empty() {
        return;
    }
    let log = center.dir.join("queue.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        use std::io::Write;
        for line in lines {
            let _ = writeln!(f, "{line}");
        }
    }
}
