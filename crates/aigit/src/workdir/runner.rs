//! Starting and tracking the queue runner (`runner.lock`, `spawn_runner`, `kick_runner`).
use super::spread::spread_owed;
use super::{lock_at, try_take};
use aigit_core::error::Result;
use aigit_core::store::{Store, now};
use aigit_core::{overdue, platform};
use std::fs::File;
use std::path::Path;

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
pub fn spawn_runner(common: &Path, data_dir: &Path) {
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
pub fn kick_runner(store: &Store, spread: bool) {
    let look = overdue::look(store).unwrap_or_default();
    let reask = look.maybe_due() && overdue_now(store, look);
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    // A runner that died after it moved main owes the work directories main.
    let owed = || spread_owed(store) && !runner_alive(&store.dir);
    if !spread && !look.work && !reask && !owed() {
        return;
    }
    spawn_runner(&store.git.common, &store.dir);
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
