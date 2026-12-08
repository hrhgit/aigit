//! A command the agent left running in the background (Claude's Bash
//! `run_in_background`, a host's background task) is still using the work
//! directory after its tool call returns: main must not be brought in under
//! it. aigit brings main only into directories nobody is at work in, and
//! counts one where someone holds `aigit-wait.lock` in its git directory
//! (shared; docs/core/workdir.md, "什么叫没有命令在用"), as `land` does while
//! it waits. So while the directory's state says a background command runs
//! (`DirState::background`), a small process of this plugin (`aigit-agent
//! hold`) holds that lock.
//!
//! It lets go once the state no longer says so: the main agent's turn ended
//! and the host did not say work is still running in the background
//! (`settled` not `false`: when it cannot tell, the end of the turn is
//! taken as the end), or the session ended; at the latest after
//! `aigit-agent.backgroundHold` seconds, so a session that died without
//! saying so does not keep the directory from main for good.

use super::config::Config;
use super::run::{git, now};
use super::state::{self, DirState};
use crate::platform;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// The lock aigit looks at to tell someone waits in a work directory.
const WAIT_LOCK: &str = "aigit-wait.lock";
/// How often the holder looks at the state.
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// How long the hook waits for the holder to say it holds the lock.
const START_WAIT: Duration = Duration::from_secs(3);

/// After the state was written: a background command runs in `dir` and
/// nobody holds the lock for it yet, so start the holder and wait until it
/// holds the lock. Errors are said on standard error, as the hook's are.
pub fn ensure(data: &Path, state: &DirState) {
    if state.session.background.is_none() || held(data, &state.dir) {
        return;
    }
    if let Err(e) = start(data, &state.dir) {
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

fn start(data: &Path, dir: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.arg("hold")
        .arg(data)
        .arg(dir)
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

/// `aigit-agent hold <data> <dir>`: hold the directory's wait lock while
/// its state says a background command runs. Says `held` (or `busy`: another
/// holder is at it) on standard output once it holds it, then nothing more.
pub fn hold(args: &[String]) -> i32 {
    let [data, dir] = args else {
        eprintln!("用法：aigit-agent hold <数据目录> <工作目录>");
        return 2;
    };
    let data = Path::new(data);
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
    let gitdir = match git(Path::new(dir), &["rev-parse", "--absolute-git-dir"]) {
        Ok(gitdir) => PathBuf::from(gitdir),
        Err(e) => {
            say(&format!("找不到目录的 git 目录：{e}"));
            return 1;
        }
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
    while still_running(data, dir, limit) {
        std::thread::sleep(LOOK_EVERY);
    }
    drop(wait);
    drop(mine);
    0
}

/// Whether the state still says a background command runs in `dir`.
fn still_running(data: &Path, dir: &str, limit: u64) -> bool {
    let Ok(Some(state)) = state::peek_result(data, dir) else {
        return false;
    };
    let Some(bg) = &state.session.background else {
        return false;
    };
    state.session.ended.is_none() && now().saturating_sub(bg.since) < limit
}
