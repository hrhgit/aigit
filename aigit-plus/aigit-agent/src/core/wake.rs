//! Waking an idle session from outside when todos arrive (`tell`, `on-event`),
//! and managing the repository's wake token (`aigit agent wake-token`).

use super::alarms;
use super::config::Config;
use super::delivery::note::CORE;
use super::delivery::wake::{self as delivery_wake, PickedNote, PreparedRefresh};
use super::place::Place;
use super::run::now;
use super::state::{self, DirState, IdleState, Locked, Woken};
use super::tell::failure;
use super::texts;
use crate::contract::{WakeAdapter, WakeCall, WakeOutcome, WakeRegistry};
use crate::wake_registry::InstalledHosts;
use aigit_plugin_kit::fsutil;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const LOCK_WAIT: Duration = Duration::from_secs(30);

/// `aigit agent wake-token [--if-exists] [--json]`: read the repository token,
/// creating it on first use unless `--if-exists` requests a read-only lookup.
pub fn token_cmd(cwd: &Path, args: &[String]) -> Value {
    let mut if_exists = false;
    for arg in args {
        match arg.as_str() {
            "--if-exists" => if_exists = true,
            "--json" => {}
            _ => {
                return failure(
                    "usage",
                    "用法：aigit agent wake-token [--if-exists] [--json]",
                );
            }
        }
    }
    let Some(place) = Place::locate_repo(cwd) else {
        return failure("not_aigit", "这里不是用着 aigit 的仓库");
    };
    let result = if if_exists {
        read_token(&place.data())
    } else {
        ensure_token(&place.data()).map(Some)
    };
    match result {
        Ok(token) => json!({"ok": true, "token": token}),
        Err(e) => failure("state", e),
    }
}

fn token_path(data: &Path) -> PathBuf {
    state::home(data).join("wake-token")
}

/// Read an existing repository wake token directly in-process for an explicit
/// directory (ignoring ambient `GIT_DIR`/`GIT_WORK_TREE`/`GIT_COMMON_DIR`),
/// without creating one if missing.
pub fn read_existing_token(dir: &Path) -> Result<Option<String>, String> {
    let Some(place) = Place::locate_repo_at(dir) else {
        return Err("这里不是用着 aigit 的仓库".into());
    };
    read_token(&place.data())
}

fn read_token(data: &Path) -> Result<Option<String>, String> {
    let raw = match fs::read_to_string(token_path(data)) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("读取叫醒口令失败".into()),
    };
    let token = raw.trim();
    Ok((!token.is_empty()).then(|| token.to_string()))
}

/// Return the repository's wake token, creating it atomically (0600 on Unix)
/// under a lock if it does not exist yet.
pub fn ensure_token(data: &Path) -> Result<String, String> {
    if let Some(existing) = read_token(data)? {
        return Ok(existing);
    }

    let lock_path = state::home(data).join("wake-token.lock");
    let _lock = fsutil::try_lock_exclusive_within(&lock_path, LOCK_WAIT)
        .map_err(|e| format!("没能锁上 {}：{e}", lock_path.display()))?
        .ok_or_else(|| format!("没能锁上 {}：等待文件锁超时", lock_path.display()))?;

    if let Some(existing) = read_token(data)? {
        return Ok(existing);
    }

    let token = generate_token()?;
    let path = token_path(data);
    fsutil::write_private_atomic(&path, format!("{token}\n").as_bytes(), true, true)
        .map_err(|e| format!("没能写 {}：{e}", path.display()))?;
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
    may_wake_with(state, &InstalledHosts)
}

/// Host-agnostic eligibility check against an arbitrary [`WakeRegistry`].
pub fn may_wake_with(state: &DirState, registry: &dyn WakeRegistry) -> bool {
    state
        .session
        .roots()
        .any(|r| root_candidate(state, r, registry).is_some())
}

fn wake_candidate(
    state: &DirState,
    registry: &dyn WakeRegistry,
) -> Option<(String, Box<dyn WakeAdapter>, PathBuf)> {
    root_candidate(state, &state.session.current, registry)
}

fn has_live_subagent(state: &DirState, slot: u64) -> bool {
    state
        .session
        .agents
        .iter()
        .any(|(id, entry)| !entry.ended && state::Session::actor_slot(id) == slot)
}

fn root_candidate(
    state: &DirState,
    root: &state::Root,
    registry: &dyn WakeRegistry,
) -> Option<(String, Box<dyn WakeAdapter>, PathBuf)> {
    if !root.idle.is_idle() || root.ended.is_some() {
        return None;
    }
    let session = root.id.as_deref().filter(|s| !s.is_empty())?.to_owned();
    let adapter = root
        .host
        .as_deref()
        .and_then(|h| registry.bound(h, root.binding.as_ref()))?;
    let caps = adapter.wake_capabilities();
    if !caps.can_wake
        || (!caps.checks_idle
            && (root.idle.is_unconfirmed() || has_live_subagent(state, root.slot)))
    {
        return None;
    }
    let dir = PathBuf::from(&state.dir);
    if !dir.is_dir() {
        return None;
    }
    Some((session, adapter, dir))
}

/// 已结束的会话只交给登记过的派工。沿用叫醒的收件人、前提和租约判断，
/// 由任务卡核实会话归属。派工接下后仍由正常 hook 确认交付。
pub(super) fn follow_up(state: &DirState) -> Result<(), String> {
    let Some((host, session)) = state
        .session
        .host
        .as_deref()
        .zip(state.session.id.as_deref())
    else {
        return Ok(());
    };
    if state.session.ended.is_none() {
        return Ok(());
    }
    let dir = Path::new(&state.dir);
    let Some(place) = super::place::Place::locate(dir) else {
        return Ok(());
    };
    let config = Config::load_for(&place);
    if !config.wake {
        return Ok(());
    }
    let Some((indices, text)) = delivery_wake::pick_todos(
        state,
        |note| note.hears_actor(session, true),
        config.wait,
        now(),
    ) else {
        return Ok(());
    };
    let git = aigit_plugin_kit::git::Git::discover(dir, false).map_err(|e| e.message)?;
    if !aigit_plugin_kit::card::dispatch_enabled(&git).map_err(|e| e.message)? {
        return Ok(());
    }
    let keys: Vec<_> = indices
        .iter()
        .map(|&i| {
            let note = &state.inbox.notes[i];
            (&note.key, super::delivery::receipt::fingerprint(note))
        })
        .collect();
    let key =
        aigit_plugin_kit::hash::sha256_hex(&serde_json::to_vec(&keys).map_err(|e| e.to_string())?);
    aigit_plugin_kit::card::follow_up(dir, &format!("{host}/{session}"), &key, &text)
        .map(|_| ())
        .map_err(|e| e.message)
}

/// Upper bound on wake re-check passes when concurrent callers mark `wake_dirty`
/// or new events arrive during a lockless refresh.
const MAX_WAKE_PASSES: usize = 4;
/// Short waking window protecting picked todos from duplicate delivery while
/// `host.wake()` runs outside the directory lock. Auto-expires if the waker crashes.
const WAKE_INFLIGHT_SECS: u64 = 30;

/// Try to wake an idle session without holding the directory state lock across
/// external `git`, `aigit`, or `host.wake()` I/O.
///
/// Lock ordering: `try_lock_wake` is non-blocking, so taking and dropping the
/// wake lock while holding the directory state lock cannot deadlock, and
/// linearizes `wake_dirty` handoffs against concurrent callers.
pub fn wake(data: &Path, locked: Locked) -> Result<Locked, String> {
    wake_with(data, locked, &InstalledHosts)
}

/// Host-agnostic wake entry point taking a [`WakeRegistry`] so tests and future
/// external host adapters can wake idle sessions without modifying built-in lists.
pub fn wake_with(
    data: &Path,
    mut locked: Locked,
    registry: &dyn WakeRegistry,
) -> Result<Locked, String> {
    if !may_wake_with(&locked.state, registry) {
        return Ok(locked);
    }
    let dir_str = locked.state.dir.clone();
    // Acquire the non-blocking wake lock while still holding the directory lock
    // so a concurrent caller either wins or durably sets `wake_dirty` before
    // the current holder drops the wake lock under the same directory lock.
    let Some(wake_guard) = state::try_lock_wake(data, &dir_str)? else {
        locked.state.inbox.wake_dirty = true;
        locked.save(true)?;
        return Ok(locked);
    };

    let result = wake_roots(data, &dir_str, locked, registry);
    // Drop `wake_guard` while `dir_lock` is still held (on Ok), or on error exit.
    drop(wake_guard);
    result
}

/// Snapshot of monotonic state counters that must remain unchanged for a
/// lockless `deliver::fetch_stirred` result to be applied safely.
struct RefreshSnap {
    stir_seq: u64,
    hook_seq: u64,
    session: String,
}

enum PassOutcome {
    Continue(Locked),
    Done(Locked),
}

fn wake_roots(
    data: &Path,
    dir: &str,
    mut locked: Locked,
    registry: &dyn WakeRegistry,
) -> Result<Locked, String> {
    let roots = locked
        .state
        .session
        .roots()
        .filter(|r| r.idle.is_idle())
        .map(|r| (r.host.clone(), r.id.clone()))
        .collect::<Vec<_>>();
    for (host, id) in roots {
        if locked
            .state
            .session
            .select_root(host.as_deref(), id.as_deref())
        {
            locked = wake_loop(data, dir, locked, registry)?;
        }
    }
    Ok(locked)
}

fn wake_loop(
    data: &Path,
    dir_str: &str,
    mut locked: Locked,
    registry: &dyn WakeRegistry,
) -> Result<Locked, String> {
    for _ in 0..MAX_WAKE_PASSES {
        match run_wake_pass(data, dir_str, locked, registry)? {
            PassOutcome::Continue(next) => locked = next,
            PassOutcome::Done(done) => return Ok(done),
        }
    }
    // Exhausted all wake passes without settling: clear `wake_dirty` so it
    // does not stay stranded on disk and surface a computed `wake_failed` alarm.
    locked.state.inbox.wake_dirty = false;
    locked
        .state
        .put_alarm_note(alarms::WAKE_FAILED, texts::ALARM_WAKE_FAILED.to_string());
    locked.save(true)?;
    Ok(locked)
}

fn run_wake_pass(
    data: &Path,
    dir_str: &str,
    mut locked: Locked,
    registry: &dyn WakeRegistry,
) -> Result<PassOutcome, String> {
    locked.state.inbox.wake_dirty = false;
    let Some((snap_session, _, dir)) = wake_candidate(&locked.state, registry) else {
        locked.save(true)?;
        return Ok(PassOutcome::Done(locked));
    };
    let host = locked.state.session.host.clone();
    let epoch = locked.state.session.generation;
    let needs_refresh = locked.state.inbox.stirred.is_some();
    let snap = RefreshSnap {
        stir_seq: locked.state.inbox.stir_seq,
        hook_seq: locked.state.session.hook_seq,
        session: snap_session,
    };
    let snap_state = needs_refresh.then(|| locked.state.clone());
    locked.save(true)?;
    drop(locked);

    let config = Config::load(&dir);
    if !config.wake {
        return Ok(PassOutcome::Done(state::lock(data, dir_str)?));
    }
    let fetched = snap_state
        .as_ref()
        .and_then(|st| delivery_wake::prepare_stirred(&dir, st, config.alarm_after));

    locked = state::lock(data, dir_str)?;
    if !locked
        .state
        .session
        .select_root(host.as_deref(), Some(&snap.session))
        || locked.state.session.generation != epoch
    {
        return Ok(PassOutcome::Done(locked));
    }
    if let Some(refresh_data) = fetched {
        match apply_refresh(&mut locked.state, &snap, refresh_data, registry) {
            RefreshOutcome::Applied => {}
            RefreshOutcome::Retry => return Ok(PassOutcome::Continue(locked)),
            RefreshOutcome::Stop => {
                locked.save(true)?;
                return Ok(PassOutcome::Done(locked));
            }
        }
    }
    let Some((session, adapter, dir)) = wake_candidate(&locked.state, registry) else {
        locked.save(true)?;
        return Ok(PassOutcome::Done(locked));
    };
    let at = now();
    let Some((picked_idx, text)) = delivery_wake::pick_todos(
        &locked.state,
        |note| note.hears_actor(&session, true),
        config.wait,
        at,
    ) else {
        let newly_stirred = !needs_refresh && locked.state.inbox.stirred.is_some();
        if locked.state.inbox.wake_dirty || newly_stirred {
            return Ok(PassOutcome::Continue(locked));
        }
        locked.save(true)?;
        return Ok(PassOutcome::Done(locked));
    };
    let address = locked.state.session.wake_to.clone();
    let hook_seq_before = locked.state.session.hook_seq;
    let generation = locked.state.session.session_gen;
    delivery_wake::mark_waking(
        &mut locked.state,
        &picked_idx,
        at.saturating_add(WAKE_INFLIGHT_SECS),
    );
    // Capture the lease too. Clear + reissue of identical text within a
    // second has the same fingerprint, but does not own this wake.
    let picked = delivery_wake::snapshot_picked(&locked.state, &picked_idx);
    locked.save(true)?;
    drop(locked);

    // Run external host wake I/O with the directory lock released.
    let wake_res = adapter.wake(&WakeCall {
        session: &session,
        dir: &dir,
        address: address.as_deref(),
        text: &text,
    });

    locked = state::lock(data, dir_str)?;
    if !locked
        .state
        .session
        .select_root(host.as_deref(), Some(&session))
        || locked.state.session.generation != epoch
        || locked.state.session.session_gen != generation
    {
        locked.state.session.select_active();
        // An old reply, even for a reused id, proves nothing about a new session.
        return Ok(PassOutcome::Continue(locked));
    }
    record_wake_outcome(
        &mut locked.state,
        &session,
        hook_seq_before,
        &picked,
        at,
        wake_res,
    );
    locked.save(true)?;
    if !locked.state.inbox.wake_dirty || wake_candidate(&locked.state, registry).is_none() {
        Ok(PassOutcome::Done(locked))
    } else {
        Ok(PassOutcome::Continue(locked))
    }
}

enum RefreshOutcome {
    Applied,
    Retry,
    Stop,
}

fn is_refresh_fresh(state: &DirState, snap: &RefreshSnap) -> bool {
    state.inbox.stirred.is_some()
        && state.inbox.stir_seq == snap.stir_seq
        && state.session.hook_seq == snap.hook_seq
        && state.session.id.as_deref() == Some(snap.session.as_str())
        && state.session.idle.is_idle()
}

fn apply_refresh(
    state: &mut DirState,
    snap: &RefreshSnap,
    prepared: PreparedRefresh,
    registry: &dyn WakeRegistry,
) -> RefreshOutcome {
    if wake_candidate(state, registry).is_none() {
        return RefreshOutcome::Stop;
    }
    if is_refresh_fresh(state, snap) {
        // Pure in-memory update: all `aigit` / `git` work was precomputed outside the lock.
        delivery_wake::apply_prepared_refresh(state, prepared);
        RefreshOutcome::Applied
    } else if state.inbox.stirred.is_some() {
        RefreshOutcome::Retry
    } else {
        RefreshOutcome::Applied
    }
}

/// Apply the wake result only when the directory is still on the same live
/// session we woke, so a new session or an ended session during wake I/O never
/// marks todos finished or writes stale `woken`; only clear `idle` when
/// `hook_seq` has not advanced (avoiding same-second ABA).
fn record_wake_outcome(
    state: &mut DirState,
    session: &str,
    hook_seq_before: u64,
    picked: &[PickedNote],
    at: u64,
    wake_res: WakeOutcome,
) {
    if state.session.id.as_deref() != Some(session) || state.session.ended.is_some() {
        delivery_wake::clear_waking(state, picked);
        return;
    }
    match wake_res {
        WakeOutcome::Delivered => {
            delivery_wake::finish_picked(state, picked, at);
            state.withdraw(CORE, alarms::WAKE_FAILED);
            if state.session.hook_seq == hook_seq_before {
                state.session.idle = IdleState::Busy;
            }
            state.session.woken = Some(Woken {
                at,
                ok: true,
                why: String::new(),
            });
        }
        WakeOutcome::Unconfirmed(why) => {
            // Keep `idle` intact so newer unrelated todos can still wake an
            // idle session; `defer_picked` already prevents re-sending `picked`.
            delivery_wake::defer_picked(state, picked);
            aigit_plugin_kit::warn!(
                code = "wake_unconfirmed",
                "aigit-agent: 没确认叫醒会话 {session}：{why}"
            );
            state.session.woken = Some(Woken { at, ok: false, why });
        }
        WakeOutcome::Failed(why) => {
            aigit_plugin_kit::warn!(
                code = "wake_failed",
                "aigit-agent: 没能叫醒会话 {session}：{why}"
            );
            state.session.woken = Some(Woken { at, ok: false, why });
        }
    }
    delivery_wake::clear_waking(state, picked);
}

/// Lock and attempt to wake one directory (used by `on-event` after durable marking).
pub fn wake_dir(data: &Path, dir: &str) -> Result<(), String> {
    wake_dir_with(data, dir, &InstalledHosts)
}

/// Host-agnostic version of [`wake_dir`] taking a [`WakeRegistry`].
pub fn wake_dir_with(data: &Path, dir: &str, registry: &dyn WakeRegistry) -> Result<(), String> {
    let locked = state::lock(data, dir)?;
    let _ = wake_with(data, locked, registry)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::delivery::note::{Note, TELL};

    #[test]
    fn refresh_freshness_rejects_any_concurrent_state_change() {
        let mut st = DirState::fresh("/tmp");
        st.session.id = Some("s1".into());
        st.session.idle = IdleState::Idle {
            since: 100,
            confirmed: true,
        };
        st.session.hook_seq = 50;
        st.inbox.stirred = Some(100);
        st.inbox.stir_seq = 5;

        let snap = RefreshSnap {
            stir_seq: 5,
            hook_seq: 50,
            session: "s1".into(),
        };
        assert!(is_refresh_fresh(&st, &snap));

        // Any change in stir_seq, hook_seq, session, idle, or stirred invalidates it.
        let mut s = st.clone();
        s.inbox.stir_seq = 6;
        assert!(!is_refresh_fresh(&s, &snap));

        let mut s = st.clone();
        s.session.hook_seq = 51;
        assert!(!is_refresh_fresh(&s, &snap));

        let mut s = st.clone();
        s.session.id = Some("s2".into());
        assert!(!is_refresh_fresh(&s, &snap));

        let mut s = st.clone();
        s.session.idle = IdleState::Busy;
        assert!(!is_refresh_fresh(&s, &snap));

        let mut s = st.clone();
        s.inbox.stirred = None;
        assert!(!is_refresh_fresh(&s, &snap));
    }

    #[test]
    fn record_wake_outcome_ignores_stale_session_and_same_second_aba() {
        let mut st = DirState::fresh("/tmp");
        st.session.id = Some("s2".into());
        st.session.idle = IdleState::Idle {
            since: 200,
            confirmed: true,
        };
        st.session.hook_seq = 10;
        st.put(
            Note::new(
                crate::core::delivery::note::RecipientSpec::one("s2"),
                TELL,
                "k",
                true,
                vec![],
                "do it".into(),
            ),
            false,
        );
        let picked = delivery_wake::snapshot_picked(&st, &[0]);

        record_wake_outcome(&mut st, "s1", 10, &picked, 205, WakeOutcome::Delivered);
        assert!(st.session.woken.is_none());
        assert_eq!(st.session.idle.since(), Some(200));
        assert!(!st.note(TELL, "k").unwrap().finished());

        // Same-second ABA: another turn started and became idle at the
        // exact same Unix second (200), advancing hook_seq from 10 to 12.
        // `idle` must NOT be cleared even though idle timestamp equals 200.
        let mut aba = st.clone();
        aba.session.hook_seq = 12;
        record_wake_outcome(&mut aba, "s2", 10, &picked, 200, WakeOutcome::Delivered);
        assert_eq!(aba.session.woken.as_ref().map(|w| w.ok), Some(true));
        assert_eq!(
            aba.session.idle.since(),
            Some(200),
            "same-second ABA must keep idle"
        );
        assert!(aba.note(TELL, "k").unwrap().finished());

        // Matching session and unchanged hook_seq clears idle cleanly.
        record_wake_outcome(&mut st, "s2", 10, &picked, 205, WakeOutcome::Delivered);
        assert_eq!(st.session.woken.as_ref().map(|w| w.ok), Some(true));
        assert_eq!(st.session.idle, IdleState::Busy);
        assert!(st.note(TELL, "k").unwrap().finished());
    }

    #[test]
    fn identical_todo_reissued_during_wake_does_not_inherit_the_old_receipt() {
        let mut state = DirState::fresh("/tmp");
        state.session.id = Some("s".into());
        let note = Note::new(
            crate::core::delivery::note::RecipientSpec::one("s"),
            TELL,
            "test",
            true,
            vec![],
            "same".into(),
        );
        state.put(note.clone(), false);
        delivery_wake::mark_waking(&mut state, &[0], 120);
        let picked = delivery_wake::snapshot_picked(&state, &[0]);
        state.withdraw(TELL, "test");
        state.put(note, false);
        record_wake_outcome(&mut state, "s", 0, &picked, 104, WakeOutcome::Delivered);
        assert!(!state.note(TELL, "test").unwrap().finished());
    }

    #[test]
    fn unconfirmed_wake_defers_sent_todos_and_preserves_unpicked() {
        let mut st = DirState::fresh("/tmp");
        st.session.id = Some("s1".into());
        st.session.idle = IdleState::Idle {
            since: 200,
            confirmed: true,
        };
        st.session.hook_seq = 10;
        st.put(
            Note::new(
                crate::core::delivery::note::RecipientSpec::one("s1"),
                TELL,
                "k1",
                true,
                vec![],
                "sent".into(),
            ),
            false,
        );
        let picked = delivery_wake::snapshot_picked(&st, &[0]);
        st.put(
            Note::new(
                crate::core::delivery::note::RecipientSpec::one("s1"),
                TELL,
                "k2",
                true,
                vec![],
                "later".into(),
            ),
            false,
        );

        record_wake_outcome(
            &mut st,
            "s1",
            10,
            &picked,
            205,
            WakeOutcome::Unconfirmed("读回复超时".into()),
        );
        assert_eq!(
            st.session.idle,
            IdleState::Idle {
                since: 200,
                confirmed: true,
            }
        );
        assert_eq!(st.session.woken.as_ref().map(|w| w.ok), Some(false));
        let pending = st.note(TELL, "k1").unwrap();
        assert!(!pending.finished() && pending.wake_unconfirmed && pending.due_next_turn);
        let later = st.note(TELL, "k2").unwrap();
        assert!(!later.finished() && !later.wake_unconfirmed);
    }

    #[test]
    fn live_subagent_blocks_unchecked_host_wake_until_ended_without_affecting_checked_or_other_slots()
     {
        use crate::contract::{HostBinding, WakeCapabilities};

        struct StubAdapter(bool);
        impl WakeAdapter for StubAdapter {
            fn wake_capabilities(&self) -> WakeCapabilities {
                WakeCapabilities {
                    can_wake: true,
                    checks_idle: self.0,
                }
            }
            fn wake(&self, _call: &WakeCall) -> WakeOutcome {
                WakeOutcome::Delivered
            }
        }
        struct StubRegistry;
        impl WakeRegistry for StubRegistry {
            fn bound(
                &self,
                host: &str,
                _binding: Option<&HostBinding>,
            ) -> Option<Box<dyn WakeAdapter>> {
                Some(Box::new(StubAdapter(host == "checked")))
            }
        }

        let mut st = DirState::fresh("/tmp");
        st.session.host = Some("unchecked".into());
        st.session.id = Some("s1".into());
        st.session.idle = IdleState::Idle {
            since: 100,
            confirmed: true,
        };
        assert!(may_wake_with(&st, &StubRegistry));

        // Live subagent in the same root slot blocks a host with `checks_idle: false`.
        st.register_agent("sub-1", None, true, false, 101);
        assert!(!may_wake_with(&st, &StubRegistry));

        // A host that verifies idleness itself (`checks_idle: true`) is still eligible.
        st.session.host = Some("checked".into());
        assert!(may_wake_with(&st, &StubRegistry));

        // Ending the subagent makes the unchecked host eligible again.
        st.session.host = Some("unchecked".into());
        st.end_agent("sub-1");
        assert!(may_wake_with(&st, &StubRegistry));

        // A live subagent belonging to another root slot does not block slot 0.
        st.register_agent("\x001/peer-sub", None, true, false, 102);
        assert!(may_wake_with(&st, &StubRegistry));
    }
}
