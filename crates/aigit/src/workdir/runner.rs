//! Starting and tracking the queue runner (`runner.lock`, `spawn_runner`, `kick_runner`).
use super::spread::{needs_spread, spread};
use super::{lock_at, try_take};
use crate::mirror::AlignResult;
use aigit_core::error::Result;
use aigit_core::store::{MAIN, Store, now};
use aigit_core::{overdue, platform, queue};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::fs::File;
use std::path::{Path, PathBuf};

/// Held, shared, by every runner while it lives: one that dies lets go of
/// it with everything else it held.
const RUNNER_LOCK: &str = "runner.lock";

/// Said by a runner when it starts, for as long as it keeps the file.
pub fn runner_lives(data_dir: &Path) -> Result<File> {
    let lock = lock_at(&data_dir.join(RUNNER_LOCK))?;
    lock.lock_shared()?;
    Ok(lock)
}

/// Whether some runner lives. Cannot tell: taken for yes, and nothing is
/// started on that account.
fn runner_alive(data_dir: &Path) -> bool {
    lock_at(&data_dir.join(RUNNER_LOCK)).map_or(true, |lock| lock.try_lock().is_err())
}

/// Start the program that works through the queue, unless one is running.
fn spawn_runner(common: &Path, data_dir: &Path) {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return; // tests drive the queue themselves
    }
    let ready = || try_take(&lock_at(&data_dir.join("queue.lock"))?);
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

/// At command exit, resume work left queued or interrupted by a dead runner,
/// or main not yet taken to the work directories; ask again the requests
/// told to wait that nobody came back for, and say those in line too long
/// (`overdue.rs`). Reuses the command's open center connection.
///
/// An empty queue costs one query and nothing else: the configuration is
/// read only when something waits or is in line, the database written only
/// when an alarm is due.
pub fn kick_runner(store: &Store) {
    let look = overdue::look(store).unwrap_or_default();
    let reask = look.maybe_due() && overdue_now(store, look);
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    let need_spread = || needs_spread(store).unwrap_or(false) && !runner_alive(&store.dir);
    if !look.work && !reask && !need_spread() {
        return;
    }
    spawn_runner(&store.git.common, &store.dir);
}

/// `aigit queue run`: process the queue, run `after_batch` once a batch ends
/// (to align the main branch), then spread new main to idle work directories.
/// Preserves any enlisted main checkout brought forward by `center()` or `after_batch`
/// (even when another runner held `queue.lock`), and passes directories whose `align`
/// already failed to `spread` so `followCommand` runs at most once per round.
pub fn run_queue(
    store: &Store,
    alive: Option<File>,
    initial: AlignResult,
    after_batch: &dyn Fn(&Store) -> AlignResult,
) -> Result<(Value, String)> {
    let _alive = match alive {
        Some(lock) => lock,
        None => runner_lives(&store.dir)?,
    };
    fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
        if !list.contains(&item) {
            list.push(item);
        }
    }
    let aligned = RefCell::new(Vec::<String>::new());
    let failed = RefCell::new(Vec::<PathBuf>::new());
    let record = |res: AlignResult| {
        if let Some(dir) = res.caught_up {
            push_unique(
                &mut aligned.borrow_mut(),
                dir.to_string_lossy().into_owned(),
            );
        }
        if let Some(dir) = res.failed {
            push_unique(&mut failed.borrow_mut(), dir);
        }
    };
    record(initial);
    let after = |s: &Store| record(after_batch(s));
    let mut r = queue::run(store, &after)?;
    let mut all = aligned.into_inner();
    let skip = failed.into_inner();
    // With the queue worked through and let go of, main goes
    // to the work directories nobody is at work in. If main advances while
    // `spread` runs, `spread_seen` only records the starting main, so
    // `needs_spread` stays true and we loop for another round (M2).
    if r["running"] == false {
        for _ in 0..8 {
            let outcome = match spread(store, &skip) {
                Ok(outcome) => outcome,
                Err(e) => {
                    eprintln!("aigit: 没能把主干带到各个工作目录：{}", e.message);
                    break;
                }
            };
            for dir in outcome.brought {
                push_unique(&mut all, dir);
            }
            // When `spread_seen` was held back only because a directory lock was
            // busy (and main itself did not advance during the pass), exit now
            // instead of spinning 8 passes on the same lock; the next command
            // exit (`kick_runner`) will try again.
            if outcome.skipped_busy
                && store.git.ref_commit(MAIN).ok().flatten() == outcome.start_main
            {
                break;
            }
            if !needs_spread(store).unwrap_or(false) {
                break;
            }
            if let Some(dir) = after_batch(store).caught_up {
                push_unique(&mut all, dir.to_string_lossy().into_owned());
            }
        }
        if r["processed"].as_u64().unwrap_or(0) > 0 {
            run_maintenance(store);
        }
    }
    r["brought"] = json!(all);
    let text = if r["running"] == true {
        "已经有一个处理程序在跑".to_string()
    } else {
        let dirs = r["brought"].as_array().map_or(0, Vec::len);
        let more = match dirs {
            0 => String::new(),
            n => format!("，把主干并进了 {n} 个工作目录"),
        };
        format!("处理了 {} 个请求{more}", r["processed"])
    };
    Ok((r, text))
}

/// Run `git maintenance run --auto` once after a batch of landings has finished
/// and all write/branch/spread locks have been released. Any output or ref-lock
/// race is appended to `queue.log` instead of printing to a terminal or failing
/// the runner.
fn run_maintenance(store: &Store) {
    store.git.rest();
    let mut lines = Vec::new();
    match store.git.exec(&["maintenance", "run", "--auto"], &[], None) {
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
    let log = store.dir.join("queue.log");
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

/// Say the requests in line too long, now, without waiting for a runner
/// (one may be held up by a hook for long). Returns whether a request told
/// to wait is due to be asked again: that is for a runner.
fn overdue_now(store: &Store, look: overdue::Look) -> bool {
    let limits = overdue::Limits::of(store);
    let at = now();
    if look.alarm_due(limits, at)
        && let Err(e) = overdue::raise(store, limits)
    {
        eprintln!("aigit: 没能记下排得太久的落地请求：{}", e.message);
    }
    look.reask_due(limits, at)
}
