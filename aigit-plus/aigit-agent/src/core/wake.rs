//! Waking an idle session from outside when todos arrive (`tell`, `on-event`),
//! and managing the repository's wake token (`aigit agent wake-token`).

use super::config::Config;
use super::deliver;
use super::place::Place;
use super::record;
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

/// Upper bound on wake re-check passes when concurrent callers mark `wake_dirty`
/// or new events arrive during a lockless refresh.
const MAX_WAKE_PASSES: usize = 4;

/// Try to wake an idle session without holding the directory state lock across
/// external `git`, `aigit`, or `host.wake()` I/O.
///
/// Lock ordering: `try_lock_wake` is non-blocking, so taking and dropping the
/// wake lock while holding the directory state lock cannot deadlock, and
/// linearizes `wake_dirty` handoffs against concurrent callers.
pub fn ring(data: &Path, mut locked: Locked) -> Result<Locked, String> {
    if wake_candidate(&locked.state).is_none() {
        return Ok(locked);
    }
    let dir_str = locked.state.dir.clone();
    // Acquire the non-blocking wake lock while still holding the directory lock
    // so a concurrent caller either wins or durably sets `wake_dirty` before
    // the current holder drops the wake lock under the same directory lock.
    let Some(wake_guard) = state::try_lock_wake(data, &dir_str)? else {
        locked.state.wake_dirty = true;
        locked.save(true)?;
        return Ok(locked);
    };

    let result = ring_loop(data, &dir_str, locked);
    // Drop `wake_guard` while `dir_lock` is still held (on Ok), or on error exit.
    drop(wake_guard);
    result
}

/// Snapshot of state fields that must remain unchanged for a lockless
/// `deliver::fetch_stirred` result to be applied safely.
struct RefreshSnap {
    stir_seq: u64,
    last_hook: u64,
    session: String,
    idle: Option<u64>,
}

fn ring_loop(data: &Path, dir_str: &str, mut locked: Locked) -> Result<Locked, String> {
    for _ in 0..MAX_WAKE_PASSES {
        locked.state.wake_dirty = false;
        let Some((snap_session, _, dir)) = wake_candidate(&locked.state) else {
            locked.save(true)?;
            return Ok(locked);
        };
        let needs_refresh = locked.state.stirred.is_some();
        let snap = RefreshSnap {
            stir_seq: locked.state.stir_seq,
            last_hook: locked.state.last_hook,
            session: snap_session,
            idle: locked.state.idle,
        };
        locked.save(true)?;
        drop(locked);

        let config = Config::load(&dir);
        if !config.wake {
            return state::lock(data, dir_str);
        }
        let fetched = needs_refresh
            .then(|| deliver::fetch_stirred(&dir))
            .flatten();

        locked = state::lock(data, dir_str)?;
        if let Some(refresh_data) = fetched {
            match apply_refresh(&mut locked.state, &snap, refresh_data) {
                RefreshOutcome::Applied => {}
                RefreshOutcome::Retry => continue,
                RefreshOutcome::Stop => {
                    locked.save(true)?;
                    return Ok(locked);
                }
            }
        }
        let Some((session, host, dir)) = wake_candidate(&locked.state) else {
            locked.save(true)?;
            return Ok(locked);
        };
        let at = now();
        let Some((picked_idx, text)) =
            deliver::pick_todos(&mut locked.state, mains, config.wait, at)
        else {
            let newly_stirred = !needs_refresh && locked.state.stirred.is_some();
            if locked.state.wake_dirty || newly_stirred {
                continue;
            }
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
        let wake_res = host.wake(&WakeCall {
            session: &session,
            dir: &dir,
            data,
            token: token.as_deref(),
            address: address.as_deref(),
            text: &text,
        });

        locked = state::lock(data, dir_str)?;
        record_wake_outcome(
            &mut locked.state,
            &session,
            idle_before,
            &picked,
            at,
            wake_res,
        );
        locked.save(true)?;
        if !locked.state.wake_dirty || wake_candidate(&locked.state).is_none() {
            return Ok(locked);
        }
    }
    Ok(locked)
}

enum RefreshOutcome {
    Applied,
    Retry,
    Stop,
}

fn is_refresh_fresh(state: &DirState, snap: &RefreshSnap) -> bool {
    state.stirred.is_some()
        && state.stir_seq == snap.stir_seq
        && state.last_hook == snap.last_hook
        && state.session.as_deref() == Some(snap.session.as_str())
        && state.idle == snap.idle
}

fn apply_refresh(
    state: &mut DirState,
    snap: &RefreshSnap,
    (dir_place, aigit, look): (Place, super::run::Aigit, super::look::Look),
) -> RefreshOutcome {
    if wake_candidate(state).is_none() {
        return RefreshOutcome::Stop;
    }
    if is_refresh_fresh(state, snap) {
        deliver::refresh(state, &dir_place, &aigit, &look);
        record::observe(state, &look, record::head_of(&dir_place, &look));
        RefreshOutcome::Applied
    } else if state.stirred.is_some() {
        RefreshOutcome::Retry
    } else {
        RefreshOutcome::Applied
    }
}

/// Apply the wake result only when the directory is still on the same session
/// we woke, so a new session started during wake I/O never loses its own todos.
fn record_wake_outcome(
    state: &mut DirState,
    session: &str,
    idle_before: Option<u64>,
    picked: &[deliver::PickedWord],
    at: u64,
    wake_res: Result<(), String>,
) {
    if state.session.as_deref() != Some(session) {
        return;
    }
    match wake_res {
        Ok(()) => {
            deliver::finish_picked(state, picked, at);
            if state.idle == idle_before {
                state.idle = None;
            }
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

/// Lock and attempt to wake one directory (used by `on-event` after durable marking).
pub fn ring_dir(data: &Path, dir: &str) -> Result<(), String> {
    let locked = state::lock(data, dir)?;
    let _ = ring(data, locked)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::word::{TELL, Word};

    #[test]
    fn refresh_freshness_rejects_any_concurrent_state_change() {
        let mut st = DirState::fresh("/tmp");
        st.session = Some("s1".into());
        st.idle = Some(100);
        st.stirred = Some(100);
        st.stir_seq = 5;
        st.last_hook = 50;

        let snap = RefreshSnap {
            stir_seq: 5,
            last_hook: 50,
            session: "s1".into(),
            idle: Some(100),
        };
        assert!(is_refresh_fresh(&st, &snap));

        // Any change in stir_seq, last_hook, session, idle, or stirred invalidates it.
        let mut s = st.clone();
        s.stir_seq = 6;
        assert!(!is_refresh_fresh(&s, &snap));

        let mut s = st.clone();
        s.last_hook = 51;
        assert!(!is_refresh_fresh(&s, &snap));

        let mut s = st.clone();
        s.session = Some("s2".into());
        assert!(!is_refresh_fresh(&s, &snap));

        let mut s = st.clone();
        s.idle = Some(101);
        assert!(!is_refresh_fresh(&s, &snap));

        let mut s = st.clone();
        s.stirred = None;
        assert!(!is_refresh_fresh(&s, &snap));
    }

    #[test]
    fn record_wake_outcome_ignores_stale_session() {
        let mut st = DirState::fresh("/tmp");
        st.session = Some("s2".into());
        st.idle = Some(200);
        st.put(Word::new(TELL, "k", true, vec![], "do it".into()), false);
        let picked = deliver::snapshot_picked(&st, &[0]);

        record_wake_outcome(&mut st, "s1", Some(200), &picked, 205, Ok(()));
        assert!(st.woken.is_none());
        assert_eq!(st.idle, Some(200));
        assert!(!st.word(TELL, "k").unwrap().done());

        // Matching session applies cleanly.
        record_wake_outcome(&mut st, "s2", Some(200), &picked, 205, Ok(()));
        assert_eq!(st.woken.as_ref().map(|w| w.ok), Some(true));
        assert_eq!(st.idle, None);
        assert!(st.word(TELL, "k").unwrap().done());
    }
}
