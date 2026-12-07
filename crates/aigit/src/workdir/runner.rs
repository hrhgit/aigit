//! Closing changes of gone work directories, and starting/tracking the queue runner.
use super::ask;
use super::state::{DIR_ID, OWNED, owner};
use aigit_core::error::Result;
use aigit_core::store::Store;
use aigit_core::{platform, queue};
use serde_json::{Value, json};
use std::fs::{self, File, TryLockError};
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
    for (key, note) in store.metas(OWNED)? {
        let change = &key[OWNED.len()..];
        let (dir, id) = owner(&note);
        if dir_there(store, &dir, id.as_deref()) {
            continue;
        }
        let close =
            json!({"op": "close", "change": change, "reason": "gone", "unless_queued": true});
        let ended = match ask(store, close) {
            Ok(ended) => ended,
            Err(e) if e.code == "not_found" => Value::Null,
            Err(e) => return Err(e),
        };
        if ended["change"]["state"] == "open" {
            continue; // a landing of it is asked for
        }
        if ended["change"]["close_reason"] == "gone" {
            closed.push(change.to_string());
        }
        store.write(|db| {
            db.execute("DELETE FROM meta WHERE key=?1", [&key])?;
            Ok(())
        })?;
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
    let lock = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(data_dir.join(RUNNER_LOCK))?;
    lock.lock_shared()?;
    Ok(lock)
}

/// Whether some runner lives. Cannot tell: taken for yes, and nothing is
/// started on that account.
fn runner_alive(data_dir: &Path) -> bool {
    let lock = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(data_dir.join(RUNNER_LOCK));
    lock.map_or(true, |lock| lock.try_lock().is_err())
}

/// Start the program that works through the queue, unless one is running.
pub fn spawn_runner(common: &Path, data_dir: &Path) {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return; // tests drive the queue themselves
    }
    let ready = || -> Result<bool> {
        let lock = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(data_dir.join("queue.lock"))?;
        match lock.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    };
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
/// or main not yet taken to the work directories. Reuse the command's
/// connection when it opened the center.
pub fn kick_runner(common: &Path, store: Option<&Store>, spread: bool) {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    let data_dir = common.join("aigit");
    let has_work = || match store {
        Some(store) => queue::has_work(&store.db),
        None => queue::runner_needed(&data_dir),
    };
    // A runner that died after it moved main owes the work directories main.
    let owed = || store.is_some_and(crate::mirror::spread_owed) && !runner_alive(&data_dir);
    if !spread && !has_work().unwrap_or(false) && !owed() {
        return;
    }
    spawn_runner(common, &data_dir);
}
