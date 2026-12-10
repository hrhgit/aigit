//! CLI-side queue runner (`aigit queue run`), `aigit queue retry`, on-read
//! queue alarms (`aigit status`), and background runner kickoff (`kick_runner`).
//!
//! Only one runner runs at a time, serialized by an exclusive lock on
//! `runner.lock`. During the `pre-land` check-asking loop, `runner.lock` is
//! exported in `AIGIT_LOCKS` so nested `land`/`revert`/`queue wait` fail fast
//! with `nested`. Before `after_batch` / `spread`, `runner.lock` is unexported
//! from `AIGIT_LOCKS` while staying OS-locked so `followCommand` can still run
//! `queue wait` and `runner_alive` remains true for the runner's full lifetime.
use super::spread::{needs_spread, spread};
use super::{ask, view};
use crate::center::{Center, MainInfo};
use crate::mirror::AlignResult;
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
/// Wakeup marker written by `kick_runner` BEFORE checking `runner.lock` and
/// removed by `run_queue` at the start of each pass under `runner.lock`.
/// Prevents lost wakeups when a landing, enqueue, or workdir unlock kicks while
/// the active runner is past its work loop and about to release `runner.lock`.
const RUNNER_KICK: &str = "runner.kick";

/// Default `aigit.reaskAfter` seconds (10 minutes; 0 disables re-asking).
const DEFAULT_REASK_SECS: u64 = 600;
/// Default `aigit.queueAlarm` seconds (30 minutes; 0 disables alarms).
const DEFAULT_ALARM_SECS: u64 = 1800;

/// Try to take the exclusive runner lock (`runner.lock`) without blocking.
pub fn try_runner_lock(data_dir: &Path) -> Result<Option<LockGuard>> {
    LockGuard::try_take(&data_dir.join(RUNNER_LOCK))
}

fn mark_kick(data_dir: &Path) {
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(data_dir.join(RUNNER_KICK));
}

fn clear_kick(data_dir: &Path) {
    let _ = std::fs::remove_file(data_dir.join(RUNNER_KICK));
}

fn kick_pending(data_dir: &Path) -> bool {
    data_dir.join(RUNNER_KICK).exists()
}

/// Start `aigit queue run` in the background unless `AIGIT_NO_RUNNER` is set or
/// a runner already holds `runner.lock`.
fn spawn_runner(common: &Path, data_dir: &Path) {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    // Mark kick BEFORE testing `runner.lock`: an active runner that already
    // finished its work loop will see `runner.kick` after dropping `runner.lock`
    // and loop in-process instead of dropping the wakeup.
    mark_kick(data_dir);
    let ready = || try_take(&lock_at(&data_dir.join(RUNNER_LOCK))?);
    match ready() {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            eprintln!("aigit: 没能检查队列处理程序的锁：{error}");
            return;
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let common_text = common.to_string_lossy().into_owned();
    let log = data_dir.join("queue.log");
    if let Err(e) =
        platform::spawn_detached(&exe, &["-C", &common_text, "queue", "run"], common, &log)
    {
        eprintln!("aigit: 没能启动队列处理程序：{e}");
    }
}

/// Next action needed for active queue entries:
/// - `Ask(entry, by, is_reask)`: invoke `pre-land` check `by` for `entry`;
/// - `Nudge`: at least one active entry has no candidate or already has all
///   required checks passed (e.g. after config change or crash) and needs `pass`.
enum QueueWork {
    Ask {
        entry: Value,
        by: String,
        is_reask: bool,
    },
    Nudge,
}

fn find_next_work(
    entries: &[Value],
    reask_after: i64,
    ts: i64,
    reasked: &HashSet<(i64, String, String)>,
) -> Option<QueueWork> {
    let mut needs_nudge = false;
    for entry in entries {
        let Some(cand) = entry["candidate"].as_str().filter(|c| !c.is_empty()) else {
            needs_nudge = true;
            continue;
        };
        let entry_id = entry["entry"].as_i64().unwrap_or(0);
        let checks = entry["checks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let mut all_pass = true;
        for c in checks {
            let Some(by) = c["by"].as_str() else {
                continue;
            };
            match c["decision"].as_str() {
                Some("pass") => continue,
                None => {
                    return Some(QueueWork::Ask {
                        entry: entry.clone(),
                        by: by.to_string(),
                        is_reask: false,
                    });
                }
                Some("pending") => {
                    all_pass = false;
                    let key = (entry_id, cand.to_string(), by.to_string());
                    let due = reask_after > 0
                        && !reasked.contains(&key)
                        && c["time"].as_i64().is_some_and(|t| ts - t >= reask_after);
                    if due {
                        return Some(QueueWork::Ask {
                            entry: entry.clone(),
                            by: by.to_string(),
                            is_reask: true,
                        });
                    }
                    // Stop asking later checks on this entry while this one is pending.
                    break;
                }
                Some("fail") => {
                    all_pass = false;
                    needs_nudge = true;
                    break;
                }
                _ => {
                    all_pass = false;
                    break;
                }
            }
        }
        if all_pass {
            needs_nudge = true;
        }
    }
    needs_nudge.then_some(QueueWork::Nudge)
}

/// Trigger one kernel `pass` without writing any verdict (nonexistent commit).
fn nudge_pass(center: &Center) -> Result<()> {
    ask(
        center,
        json!({
            "op": "verdict",
            "by": pre_land::POINT,
            "commit": "0000000000000000000000000000000000000000",
            "decision": Value::Null,
        }),
    )?;
    Ok(())
}

/// Whether the queue currently has askable or due-reask work (used by
/// `kick_runner` and `mirror::align`).
pub fn has_queue_work(center: &Center) -> Result<bool> {
    let info = center.main_info(true)?;
    if info.wanted == 0 {
        return Ok(false);
    }
    has_queue_work_when_wanted(center)
}

fn has_queue_work_when_wanted(center: &Center) -> Result<bool> {
    let q = ask(center, json!({"op": "queue", "all": false}))?;
    let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if entries.is_empty() {
        return Ok(false);
    }
    let reask_after = center
        .git
        .config_secs("aigit.reaskAfter", DEFAULT_REASK_SECS)
        .as_secs() as i64;
    let empty = HashSet::new();
    Ok(find_next_work(entries, reask_after, now(), &empty).is_some())
}

/// At command exit: reuse `known_main` (from `CenterSession::finish`, or fetch
/// `op: "main"` with `on_disk: true` if absent); if `wanted > 0` and checks need
/// asking or re-asking, or idle work directories need `spread`, start
/// `aigit queue run` in the background.
pub fn kick_runner(center: &Center, known_main: Option<&MainInfo>) {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    let owned;
    let info = match known_main {
        Some(info) => info,
        None => {
            let Ok(fetched) = center.main_info(true) else {
                return;
            };
            owned = fetched;
            &owned
        }
    };
    let queue_work = if info.wanted > 0 {
        has_queue_work_when_wanted(center).unwrap_or(false)
    } else {
        false
    };
    let need_spread = !queue_work && needs_spread(center).unwrap_or(false);
    if !queue_work && !need_spread {
        return;
    }
    spawn_runner(&center.git.common, &center.dir);
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn record_align(res: AlignResult, all: &mut Vec<String>, skip: &mut Vec<PathBuf>) {
    if let Some(dir) = res.caught_up {
        push_unique(all, dir.to_string_lossy().into_owned());
    }
    if let Some(dir) = res.failed {
        push_unique(skip, dir);
    }
}

fn finish_run_reply(processed: u64, all: Vec<String>) -> (Value, String) {
    let more = match all.len() {
        0 => String::new(),
        n => format!("，把主干并进了 {n} 个工作目录"),
    };
    let r = json!({"running": false, "processed": processed, "brought": all});
    (r, format!("处理了 {processed} 个请求{more}"))
}

/// Drain askable / due-reask queue entries while `runner.lock` is exported in
/// `AIGIT_LOCKS`, then unexport and align `aigit.main`. Returns `(processed, aligned_main)`.
fn drain_queue_loop(
    center: &Center,
    lock: &mut LockGuard,
    lock_path: &Path,
    reasked: &mut HashSet<(i64, String, String)>,
    after_batch: &dyn Fn(&Center) -> AlignResult,
    all: &mut Vec<String>,
    skip: &mut Vec<PathBuf>,
) -> Result<(u64, Option<String>)> {
    let mut batch_processed = 0u64;
    let mut aligned_main;
    loop {
        lock.reexport(lock_path);
        let mut nudged = false;
        loop {
            center.git.rest();
            let q = ask(center, json!({"op": "queue", "all": false}))?;
            let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let reask_after = center
                .git
                .config_secs("aigit.reaskAfter", DEFAULT_REASK_SECS)
                .as_secs() as i64;
            match find_next_work(entries, reask_after, now(), reasked) {
                Some(QueueWork::Ask {
                    entry,
                    by,
                    is_reask,
                }) => {
                    if is_reask {
                        let id = entry["entry"].as_i64().unwrap_or(0);
                        let cand = entry["candidate"].as_str().unwrap_or("").to_string();
                        reasked.insert((id, cand, by.clone()));
                    }
                    if pre_land::ask_and_submit(center, &entry, &by)? {
                        batch_processed += 1;
                    }
                    nudged = false;
                }
                Some(QueueWork::Nudge) if !nudged => {
                    nudge_pass(center)?;
                    batch_processed += 1;
                    nudged = true;
                }
                _ => break,
            }
        }
        // Unexport `runner.lock` from `AIGIT_LOCKS` before `after_batch` / `spread`
        // so `followCommand` can safely run `queue wait` while the OS lock keeps
        // other runners out for the runner's full lifetime.
        lock.unexport();
        aligned_main = center.git.ref_commit(MAIN).ok().flatten();
        record_align(after_batch(center), all, skip);

        center.git.rest();
        let q = ask(center, json!({"op": "queue", "all": false}))?;
        let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let reask_after = center
            .git
            .config_secs("aigit.reaskAfter", DEFAULT_REASK_SECS)
            .as_secs() as i64;
        if find_next_work(entries, reask_after, now(), reasked).is_none() {
            break;
        }
    }
    Ok((batch_processed, aligned_main))
}

/// Run up to 8 `spread` rounds while main advances, keeping `aigit.main` aligned
/// if main moved after `drain_queue_loop`. Returns `(last_spread_main, spread_errored)`.
fn spread_loop(
    center: &Center,
    mut aligned_main: Option<String>,
    after_batch: &dyn Fn(&Center) -> AlignResult,
    all: &mut Vec<String>,
    skip: &mut Vec<PathBuf>,
) -> (Option<String>, bool) {
    let mut last_spread_main = None;
    let mut errored = false;
    for _ in 0..8 {
        let outcome = match spread(center, skip) {
            Ok(outcome) => outcome,
            Err(e) => {
                eprintln!("aigit: 没能把主干带到各个工作目录：{}", e.message);
                errored = true;
                break;
            }
        };
        for dir in outcome.brought {
            push_unique(all, dir);
        }
        if outcome.start_main.is_some() {
            last_spread_main = outcome.start_main.clone();
        }
        let cur_main = center.git.ref_commit(MAIN).ok().flatten();
        if cur_main != aligned_main {
            aligned_main = cur_main.clone();
            record_align(after_batch(center), all, skip);
        }
        if outcome.skipped_busy && cur_main == outcome.start_main {
            break;
        }
        if !needs_spread(center).unwrap_or(false) {
            break;
        }
    }
    (last_spread_main, errored)
}

/// `aigit queue run`: hold exclusive `runner.lock`, ask `pre-land` checks and
/// submit verdicts until no checks remain to ask, align `aigit.main`, spread
/// new main to idle work directories, and run auto git maintenance.
///
/// After dropping `runner.lock`, re-checks `runner.kick` (and whether `main`
/// advanced past the last spread pass) and loops in-process so a concurrent
/// landing, enqueue, or workdir unlock never loses its wakeup.
pub fn run_queue(
    center: &Center,
    mut initial_lock: Option<LockGuard>,
    initial: AlignResult,
    after_batch: &dyn Fn(&Center) -> AlignResult,
) -> Result<(Value, String)> {
    let lock_path = center.lock_path(RUNNER_LOCK);
    let (mut all, mut skip) = (Vec::<String>::new(), Vec::<PathBuf>::new());
    record_align(initial, &mut all, &mut skip);
    let mut processed = 0u64;
    let mut reasked: HashSet<(i64, String, String)> = HashSet::new();
    let mut first_pass = true;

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
        // Clear pending kick BEFORE inspecting queue/main/workdirs so any kick
        // written after this point is observed after `drop(lock)`.
        clear_kick(&center.dir);
        if !first_pass {
            skip.clear();
        }
        first_pass = false;
        exec::sweep(&center.dir, "hook-", Duration::ZERO);

        let (batch_processed, aligned_main) = drain_queue_loop(
            center,
            &mut lock,
            &lock_path,
            &mut reasked,
            after_batch,
            &mut all,
            &mut skip,
        )?;
        processed += batch_processed;

        let (last_spread_main, spread_errored) =
            spread_loop(center, aligned_main, after_batch, &mut all, &mut skip);
        if batch_processed > 0 {
            run_maintenance(center);
        }
        drop(lock);

        let kicked = kick_pending(&center.dir);
        let main_advanced = !kicked
            && !spread_errored
            && needs_spread(center).unwrap_or(false)
            && center.git.ref_commit(MAIN).ok().flatten() != last_spread_main;
        if !kicked && !main_advanced {
            break;
        }
    }
    Ok(finish_run_reply(processed, all))
}

/// `aigit queue retry <id>`: withdraw every `pending` verdict on entry `id`'s
/// current candidate and (for `land`) version, preserving all `pass` verdicts.
/// If the entry is not `waiting`, does nothing and sets `retried: false`.
pub fn retry_entry(center: &Center, id: i64) -> Result<Value> {
    let raw = ask(center, json!({"op": "queue", "entry": id}))?;
    let entry = raw["entries"][0].clone();
    if entry["state"].as_str() != Some("waiting") {
        let mut out = view::cli_entry(&entry);
        out["retried"] = json!(false);
        return Ok(out);
    }
    let cand = entry["candidate"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let ver = (entry["kind"].as_str() == Some("land"))
        .then(|| {
            entry["version"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .flatten();
    let pending_checks: Vec<String> = entry["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["decision"] == "pending")
        .filter_map(|c| c["by"].as_str().map(str::to_string))
        .collect();
    for by in pending_checks {
        if let Some(c) = &cand {
            ask(
                center,
                json!({"op": "verdict", "by": by, "commit": c, "decision": Value::Null}),
            )?;
        }
        if let Some(v) = &ver {
            ask(
                center,
                json!({"op": "verdict", "by": by, "commit": v, "decision": Value::Null}),
            )?;
        }
    }
    let after = ask(center, json!({"op": "queue", "entry": id}))?;
    let mut out = view::cli_entry(&after["entries"][0]);
    out["retried"] = json!(true);
    Ok(out)
}

/// Compute on-read `queue_alarms` for `aigit status`: active entries waiting
/// longer than `aigit.queueAlarm` seconds (0 disables) plus `hook_infra` alarms.
/// Skips querying `op: "queue"` when `known_wanted == Some(0)` (just observed in
/// the same read-only `status` call).
pub fn queue_alarms(center: &Center, known_wanted: Option<i64>) -> Result<Vec<Value>> {
    let alarm_after = center
        .git
        .config_secs("aigit.queueAlarm", DEFAULT_ALARM_SECS)
        .as_secs() as i64;
    let mut out = Vec::new();
    if alarm_after > 0 && known_wanted != Some(0) {
        let q = ask(center, json!({"op": "queue", "all": false}))?;
        let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let ts = now();
        for (idx, entry) in entries.iter().enumerate() {
            let enqueued = entry["enqueued"].as_i64().unwrap_or(ts);
            let waited = ts - enqueued;
            if waited < alarm_after {
                continue;
            }
            let pending = entry["checks"]
                .as_array()
                .and_then(|arr| arr.iter().find(|c| c["decision"] == "pending"));
            let (by, message) = match pending {
                Some(p) => {
                    let by = p["by"]
                        .as_str()
                        .filter(|b| !b.is_empty() && *b != pre_land::POINT)
                        .map(|b| json!(b))
                        .unwrap_or(Value::Null);
                    let msg = p["message"].as_str().unwrap_or("").to_string();
                    (by, msg)
                }
                None => (Value::Null, String::new()),
            };
            out.push(json!({
                "entry": entry["entry"],
                "kind": entry["kind"],
                "change": entry["change"],
                "version": entry["version"],
                "state": entry["state"],
                "waited": waited.max(0),
                "ahead": idx as i64,
                "by": by,
                "message": message,
            }));
        }
    }
    out.extend(pre_land::infra_alarms(center)?);
    Ok(out)
}

/// Run `git maintenance run --auto` once after a batch of work has finished.
fn run_maintenance(center: &Center) {
    center.git.rest();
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
