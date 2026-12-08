//! A command the agent left running in the background (Claude's Bash
//! `run_in_background`, a host's background task) is still using the work
//! directory after its tool call returns: main must not be brought in under
//! it. aigit brings main only into directories nobody is at work in, and
//! counts one where someone holds `aigit-wait.lock` in its git directory
//! (shared; docs/core/workdir.md, "什么叫没有命令在用"), as `land` does while
//! it waits. So while the directory's state says a background command runs
//! (`DirState::session.background`), a small process of this plugin
//! (`aigit-agent hold`) holds that lock.
//!
//! It lets go once the state no longer says so: the main agent's turn ended
//! without active background work, the session switched or ended, or
//! `aigit-agent.backgroundHold` seconds elapsed since the latest background
//! lease started (at which point `hold` clears `session.background` on disk
//! unless a newer background start refreshed the lease).

use super::config::Config;
use super::place::Place;
use super::run::{git, now};
use super::state::{self, DirState};
use crate::platform;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

/// The lock aigit looks at to tell someone waits in a work directory.
const WAIT_LOCK: &str = "aigit-wait.lock";
/// How often the holder checks state file metadata / timeout.
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// Force a full state re-read every N ticks even if mtime/size look unchanged
/// (guards filesystems with 1-second mtime granularity).
const FORCE_READ_TICKS: u8 = 4;
/// Consecutive transient read IO errors tolerated before releasing the lock.
const MAX_PEEK_ERRORS: u8 = 12;
/// How long the hook waits for the holder to say it holds the lock.
const START_WAIT: Duration = Duration::from_secs(3);

/// Whether confirmed background work is currently active and held for `state`.
/// Speculative `BeforeTool` leases (`provisional == true`) do not count until
/// confirmed by `AfterTool` or `TurnEnd(background: true)`.
pub fn background_active(data: &Path, state: &DirState) -> bool {
    state
        .session
        .background
        .as_ref()
        .is_some_and(|bg| !bg.provisional && held(data, &state.dir))
}

/// Start the background holder outside the directory state lock whenever
/// `needs_hold` is true and no holder is running yet. Errors go to stderr.
pub fn ensure(place: &Place, needs_hold: bool) {
    let data = place.data();
    let dir = place.root.to_string_lossy();
    if !needs_hold || held(&data, &dir) {
        return;
    }
    if let Err(e) = start(&data, &dir, &place.gitdir) {
        eprintln!("aigit-agent: 没能占住目录、挡住主干并入：{e}");
    }
}

/// The holder's own lock, beside the directory's state file.
fn holder_lock(data: &Path, dir: &str) -> PathBuf {
    state::home(data)
        .join("dirs")
        .join(format!("{}.hold", state::key(dir)))
}

fn open(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// Whether a holder is at work for `dir`.
pub fn held(data: &Path, dir: &str) -> bool {
    let Ok(file) = open(&holder_lock(data, dir)) else {
        return false;
    };
    matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

fn start(data: &Path, dir: &str, gitdir: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.arg("hold")
        .arg(data)
        .arg(dir)
        .arg(gitdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    platform::detach(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let out = child.stdout.take().ok_or("没有输出")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(out).read_line(&mut line);
        let _ = tx.send(line);
    });
    match rx.recv_timeout(START_WAIT) {
        Ok(line) if line.trim() == "held" => Ok(()),
        Ok(line) if line.trim() == "busy" => Ok(()),
        Ok(line) => Err(format!("占锁的进程说：{}", line.trim())),
        Err(_) => Err("占锁的进程没有及时回答".into()),
    }
}

/// `aigit-agent hold <data> <dir> [<gitdir>]`: hold the directory's wait lock
/// while its state says a background command runs. Says `held` (or `busy`:
/// another holder is at it) on standard output once it holds it, then exits
/// once background work ends or `backgroundHold` expires.
pub fn hold(args: &[String]) -> i32 {
    let (data, dir, given_gitdir) = match args {
        [data, dir] => (Path::new(data), dir.as_str(), None),
        [data, dir, gitdir] => (Path::new(data), dir.as_str(), Some(PathBuf::from(gitdir))),
        _ => {
            eprintln!("用法：aigit-agent hold <数据目录> <工作目录> [<git目录>]");
            return 2;
        }
    };
    let say = |what: &str| {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{what}").and_then(|()| out.flush());
    };
    let Ok(mine) = open(&holder_lock(data, dir)) else {
        say("没能打开自己的锁");
        return 1;
    };
    if mine.try_lock().is_err() {
        say("busy");
        return 0;
    }
    let gitdir = match given_gitdir {
        Some(gitdir) if gitdir.is_dir() => gitdir,
        _ => match git(Path::new(dir), &["rev-parse", "--absolute-git-dir"]) {
            Ok(gitdir) => PathBuf::from(gitdir),
            Err(e) => {
                say(&format!("找不到目录的 git 目录：{e}"));
                return 1;
            }
        },
    };
    let wait = match open(&gitdir.join(WAIT_LOCK)).and_then(|f| f.lock_shared().map(|()| f)) {
        Ok(wait) => wait,
        Err(e) => {
            say(&format!("没能占住 {WAIT_LOCK}：{e}"));
            return 1;
        }
    };
    say("held");
    let limit = Config::load(Path::new(dir)).background_hold;
    watch_lease(data, dir, limit);
    drop(wait);
    drop(mine);
    0
}

fn file_stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

fn watch_lease(data: &Path, dir: &str, limit: u64) {
    let state_file = state::state_path(data, dir);
    let mut cached_stamp: Option<(u64, Option<SystemTime>)> = None;
    let mut cached_since: Option<u64> = None;
    let mut ticks = 0u8;
    let mut io_errors = 0u8;
    loop {
        let stamp = file_stamp(&state_file);
        ticks = ticks.saturating_add(1);
        let need_read =
            cached_since.is_none() || stamp != cached_stamp || ticks >= FORCE_READ_TICKS;
        if need_read {
            ticks = 0;
            match state::peek_result(data, dir) {
                Ok(Some(st)) => {
                    io_errors = 0;
                    cached_stamp = stamp;
                    let active = st
                        .session
                        .background
                        .as_ref()
                        .filter(|_| st.session.ended.is_none())
                        .map(|bg| bg.since);
                    match active {
                        Some(since) => cached_since = Some(since),
                        None => break,
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    io_errors = io_errors.saturating_add(1);
                    if io_errors >= MAX_PEEK_ERRORS {
                        break;
                    }
                    std::thread::sleep(LOOK_EVERY);
                    continue;
                }
            }
        }
        if let Some(since) = cached_since
            && now().saturating_sub(since) >= limit
        {
            if expire_background(data, dir, since, limit) {
                break;
            }
            cached_stamp = None;
            cached_since = None;
            continue;
        }
        std::thread::sleep(LOOK_EVERY);
    }
}

/// Clear `session.background` on disk when the lease expires, unless a newer
/// background start refreshed `since` under the lock (M-03). Returns `true`
/// when the holder should release the lock and exit.
fn expire_background(data: &Path, dir: &str, expected_since: u64, limit: u64) -> bool {
    let Ok(mut locked) = state::lock(data, dir) else {
        return true;
    };
    if locked.state.session.ended.is_some() {
        return true;
    }
    match &locked.state.session.background {
        Some(bg) if bg.since == expected_since || now().saturating_sub(bg.since) >= limit => {
            locked.state.session.background = None;
            if let Err(e) = locked.save(false) {
                eprintln!("aigit-agent: {e}");
            }
            true
        }
        Some(_) => false,
        None => true,
    }
}
