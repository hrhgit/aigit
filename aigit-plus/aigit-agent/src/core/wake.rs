//! Waking an idle session from outside when todos arrive (`tell`, `on-event`),
//! and managing the repository's wake token (`aigit agent wake-token`).

use super::config::Config;
use super::deliver;
use super::place::Place;
use super::run::now;
use super::state::{self, DirState, Locked, Woken};
use super::tell::failure;
use super::word::mains;
use crate::contract::{Host, WakeCall};
use crate::{hosts, platform};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LOCK_WAIT: Duration = Duration::from_secs(30);

/// `aigit agent wake-token [--json]`: print or return the repository's wake token,
/// generating it on first use.
pub fn token_cmd(cwd: &Path, args: &[String]) -> Value {
    if args.iter().any(|a| a != "--json") {
        return failure("usage", "用法：aigit agent wake-token [--json]");
    }
    let Some(place) = Place::locate_repo(cwd) else {
        return failure("not_aigit", "这里不是用着 aigit 的仓库");
    };
    match ensure_token(&place.data()) {
        Ok(token) => json!({"ok": true, "token": token}),
        Err(e) => failure("state", e),
    }
}

fn token_path(data: &Path) -> PathBuf {
    state::home(data).join("wake-token")
}

/// Read the repository's wake token if it already exists; never generates one.
pub fn read_token(data: &Path) -> Option<String> {
    let raw = fs::read_to_string(token_path(data)).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Return the repository's wake token, creating it atomically (0600 on Unix)
/// under a lock if it does not exist yet.
pub fn ensure_token(data: &Path) -> Result<String, String> {
    let home = state::home(data);
    fs::create_dir_all(&home).map_err(|e| format!("没能建目录 {}：{e}", home.display()))?;
    let lock_path = home.join("wake-token.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("没能打开 {}：{e}", lock_path.display()))?;
    let until = Instant::now() + LOCK_WAIT;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("没能锁上 {}：{e}", lock_path.display())),
        }
    }

    if let Some(existing) = read_token(data) {
        return Ok(existing);
    }

    let token = generate_token()?;
    let path = token_path(data);
    let tmp = state::temp_path(&path);
    let mut file = platform::create_private_file(&tmp)
        .map_err(|e| format!("没能建 {}：{e}", tmp.display()))?;
    let write_res = file
        .write_all(format!("{token}\n").as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("没能写 {}：{e}", tmp.display()));
    }
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("没能写 {}：{e}", path.display()));
    }
    let _ = File::open(&home).and_then(|d| d.sync_all());
    Ok(token)
}

fn generate_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("没能生成随机口令：{e}"))?;
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Fast in-memory eligibility check: whether this directory could be woken.
pub fn may_wake(state: &DirState) -> bool {
    wake_candidate(state).is_some()
}

fn wake_candidate(state: &DirState) -> Option<(String, Box<dyn Host>, PathBuf)> {
    if state.idle.is_none() || state.session_ended.is_some() {
        return None;
    }
    let session = state
        .session
        .as_deref()
        .filter(|s| !s.is_empty())?
        .to_owned();
    let host = state.host.as_deref().and_then(hosts::by_name)?;
    if !host.can_wake() || (state.idle_unsure && !host.wake_checks_idle()) {
        return None;
    }
    let dir = PathBuf::from(&state.dir);
    if !dir.is_dir() {
        return None;
    }
    Some((session, host, dir))
}

/// Try to wake an idle session without holding the directory state lock across
/// external `git`, `aigit`, or `host.wake()` I/O.
///
/// The caller's state changes must already be saved (or will be saved here before
/// unlocking). Returns the re-locked state after persisting the wake outcome.
pub fn ring(data: &Path, mut locked: Locked) -> Result<Locked, String> {
    let Some((_, _, dir)) = wake_candidate(&locked.state) else {
        return Ok(locked);
    };
    let dir_str = locked.state.dir.clone();
    let needs_refresh = locked.state.stirred.is_some();
    // Ensure caller's mutations are durable before releasing the directory lock.
    locked.save(true)?;
    drop(locked);

    // Serialize concurrent wake attempts for this directory without blocking hooks or `tell`.
    let Some(_wake_guard) = state::try_lock_wake(data, &dir_str)? else {
        return state::lock(data, &dir_str);
    };

    // Perform config and stirred status fetches outside the directory lock.
    let config = Config::load(&dir);
    if !config.wake {
        return state::lock(data, &dir_str);
    }
    let fetched = if needs_refresh {
        deliver::fetch_stirred(&dir)
    } else {
        None
    };

    // Briefly re-acquire the directory lock to apply refreshed status and pick todos.
    locked = state::lock(data, &dir_str)?;
    if let Some((dir_place, aigit, look)) = fetched
        && locked.state.stirred.is_some()
    {
        deliver::refresh(&mut locked.state, &dir_place, &aigit, &look);
    }
    let Some((session, host, dir)) = wake_candidate(&locked.state) else {
        locked.save(true)?;
        return Ok(locked);
    };
    let at = now();
    let Some((picked_idx, text)) = deliver::pick_todos(&mut locked.state, mains, config.wait, at)
    else {
        locked.save(true)?;
        return Ok(locked);
    };
    let picked = deliver::snapshot_picked(&locked.state, &picked_idx);
    let address = locked.state.wake_to.clone();
    let idle_before = locked.state.idle;
    locked.save(true)?;
    drop(locked);

    // Run external host wake I/O with the directory lock released.
    let token = read_token(data);
    let result = host.wake(&WakeCall {
        session: &session,
        dir: &dir,
        data,
        token: token.as_deref(),
        address: address.as_deref(),
        text: &text,
    });

    // Re-lock and durably persist the wake result before releasing the wake guard.
    locked = state::lock(data, &dir_str)?;
    match result {
        Ok(()) => {
            deliver::finish_picked(&mut locked.state, &picked, at);
            if locked.state.idle == idle_before {
                locked.state.idle = None;
            }
            locked.state.woken = Some(Woken {
                at,
                ok: true,
                why: String::new(),
            });
        }
        Err(why) => {
            locked.state.woken = Some(Woken { at, ok: false, why });
        }
    }
    locked.save(true)?;
    Ok(locked)
}

/// Lock and attempt to wake one directory (used by `on-event` after durable marking).
pub fn ring_dir(data: &Path, dir: &str) -> Result<(), String> {
    let locked = state::lock(data, dir)?;
    let _ = ring(data, locked)?;
    Ok(())
}
