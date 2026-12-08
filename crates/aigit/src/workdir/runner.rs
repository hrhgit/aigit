//! Closing changes of gone work directories, and starting/tracking the queue runner.
use super::origin::open_local_origins;
use super::state::DIR_ID;
use super::{ask, lock_at, try_take};
use aigit_core::error::Result;
use aigit_core::store::{Store, now};
use aigit_core::{overdue, platform};
use serde_json::json;
use std::collections::HashMap;
use std::fs::{self, File};
use std::path::Path;

/// Close the changes of this machine's work directories that are gone: git no
/// longer has the directory (`git worktree remove`, or `git worktree prune`
/// after it was deleted), or the one there now is a later one of the same
/// name (it has another id, or none). What a directory remembers is not
/// asked: that may be lost, or put back to an older copy, while the
/// directory is the same one (`worked_here`). The side that published a
/// change ends it; a change that came from another machine (`aigit
/// request`) is not noted here and is ended there. A change with a landing
/// asked for is left to what comes of it, in the same write that would end
/// it. Nothing is asked of git: one look in the database and, for each noted
/// change, one at a file.
pub fn close_gone(store: &Store) -> Result<Vec<String>> {
    let mut closed = vec![];
    let mut checked: HashMap<(String, Option<String>), bool> = HashMap::new();
    for origin in open_local_origins(store)? {
        let key = (origin.git_dir, origin.id);
        let alive = *checked
            .entry(key)
            .or_insert_with_key(|(git_dir, id)| dir_there(store, git_dir, id.as_deref()));
        if alive {
            continue;
        }
        let close = json!({
            "op": "close",
            "change": origin.change,
            "reason": "gone",
            "unless_queued": true,
        });
        let ended = ask(store, close)?;
        if ended["change"]["state"] == "open" {
            continue; // a landing of it is asked for
        }
        if ended["change"]["close_reason"] == "gone" {
            closed.push(origin.change);
        }
    }
    Ok(closed)
}

/// Whether git still has the work directory whose git directory is
/// `git_dir` (relative to the repository's), and it is the one with `id`.
/// Cannot tell: taken for yes.
pub(super) fn dir_there(store: &Store, git_dir: &str, id: Option<&str>) -> bool {
    let gitdir = store.git.common.join(git_dir);
    let there = match fs::metadata(&gitdir) {
        Ok(found) => found.is_dir(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    };
    match (there, id) {
        (false, _) => false,
        (true, None) => true,
        (true, Some(id)) => match fs::read_to_string(gitdir.join(DIR_ID)) {
            Ok(found) => found.trim() == id,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        },
    }
}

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
/// (`overdue.rs`). Reuse the command's connection when it opened the center.
///
/// An empty queue costs one query and nothing else: the configuration is
/// read only when something waits or is in line, the database written only
/// when an alarm is due.
pub fn kick_runner(common: &Path, store: Option<&Store>, spread: bool) {
    let data_dir = common.join("aigit");
    let opened;
    let (store, look) = match store {
        Some(store) => (Some(store), overdue::look(&store.db)),
        None => match overdue::look_at(&data_dir) {
            Ok(look) => (None, Ok(look)),
            // Read-only `look_at` can fail on an older un-migrated DB (e.g.
            // missing `queue.alarmed`): open once via `Store::open` to migrate.
            Err(_) if data_dir.join("state.db").is_file() => match Store::open(common) {
                Ok(s) => {
                    opened = s;
                    let look = overdue::look(&opened.db);
                    (Some(&opened), look)
                }
                Err(e) => (None, Err(e)),
            },
            Err(e) => (None, Err(e)),
        },
    };
    let look = look.unwrap_or_default();
    let reask = look.maybe_due() && overdue_now(common, store, look);
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    // A runner that died after it moved main owes the work directories main.
    let owed = || store.is_some_and(crate::mirror::spread_owed) && !runner_alive(&data_dir);
    if !spread && !look.work && !reask && !owed() {
        return;
    }
    spawn_runner(common, &data_dir);
}

/// Say the requests in line too long, now, without waiting for a runner
/// (one may be held up by a hook for long). Returns whether a request told
/// to wait is due to be asked again: that is for a runner.
fn overdue_now(common: &Path, store: Option<&Store>, look: overdue::Look) -> bool {
    let opened;
    let store = match store {
        Some(store) => store,
        None => match Store::open(common) {
            Ok(store) => {
                opened = store;
                &opened
            }
            Err(_) => return false,
        },
    };
    let limits = overdue::Limits::of(store);
    let at = now();
    if look.alarm_due(limits, at)
        && let Err(e) = overdue::raise(store, limits)
    {
        eprintln!("aigit: 没能记下排得太久的落地请求：{}", e.message);
    }
    look.reask_due(limits, at)
}
