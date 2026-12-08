//! Waking an idle session from outside when todos arrive (`tell`, `on-event`),
//! and managing the repository's wake token (`aigit agent wake-token`).

use super::config::Config;
use super::deliver;
use super::place::Place;
use super::run::now;
use super::state::{self, DirState, Woken};
use super::tell::failure;
use super::word::mains;
use crate::contract::WakeCall;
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
    let tmp = home.join("wake-token.new");
    let mut file = platform::create_private_file(&tmp)
        .map_err(|e| format!("没能建 {}：{e}", tmp.display()))?;
    file.write_all(format!("{token}\n").as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("没能写 {}：{e}", tmp.display()))?;
    drop(file);
    fs::rename(&tmp, &path).map_err(|e| format!("没能写 {}：{e}", path.display()))?;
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

/// Try to wake an idle session while the caller holds the directory's state lock.
/// Callers persist the updated state before releasing the lock.
pub fn ring_locked(data: &Path, state: &mut DirState) {
    if state.idle.is_none() || state.session_ended.is_some() {
        return;
    }
    let Some(session) = state
        .session
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    let Some(host) = state.host.as_deref().and_then(hosts::by_name) else {
        return;
    };
    if !host.can_wake() || (state.idle_unsure && !host.wake_checks_idle()) {
        return;
    }
    let dir = PathBuf::from(&state.dir);
    let dir = dir.as_path();
    if !dir.is_dir() {
        return;
    }
    let config = Config::load(dir);
    if !config.wake {
        return;
    }

    deliver::refresh_stirred(state);

    let at = now();
    let Some((picked, text)) = deliver::pick_todos(state, mains, config.wait, at) else {
        return;
    };

    let token = read_token(data);
    let result = host.wake(&WakeCall {
        session: &session,
        dir,
        data,
        token: token.as_deref(),
        address: state.wake_to.as_deref(),
        text: &text,
    });

    match result {
        Ok(()) => {
            deliver::finish_todos(state, &picked, at);
            state.idle = None;
            state.woken = Some(Woken {
                at,
                ok: true,
                why: String::new(),
            });
        }
        Err(why) => {
            state.woken = Some(Woken { at, ok: false, why });
        }
    }
}
