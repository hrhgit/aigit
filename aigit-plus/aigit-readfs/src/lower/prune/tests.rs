use super::auto::{AutoDecision, decide_auto};
use super::refs::parse_packed_ref;
use super::schedule::{
    BASE_COOLDOWN_SECS, CooldownStamp, PendingRunner, ScheduleState, begin_auto_check,
    commit_auto_backoff, enter_auto_prune, finish_real_prune, launch_auto_runner,
    next_cooldown_stamp, pending_is_active, record_auto_runner_backoff, stamp_in_cooldown,
};
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_store(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aigit-readfs-sched-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn read_last_prune_stamp(store: &Path) -> Option<CooldownStamp> {
    let raw = std::fs::read_to_string(store.join(crate::lower::LAST_PRUNE)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn read_sched_state(store: &Path) -> ScheduleState {
    let raw = std::fs::read_to_string(store.join(crate::lower::PRUNE_SCHEDULE_STATE)).unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[test]
fn parses_durations_and_never_and_rejects_bad_ones() {
    assert_eq!(parse_duration("now").unwrap(), Duration::ZERO);
    assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
    assert_eq!(parse_duration("45").unwrap(), Duration::from_secs(45));
    assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
    assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
    assert_eq!(parse_duration("24h").unwrap(), Duration::from_secs(86_400));
    assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(604_800));
    assert_eq!(
        parse_duration("2w").unwrap(),
        Duration::from_secs(14 * 86_400)
    );
    assert_eq!(parse_expire("never").unwrap(), EXPIRE_NEVER);
    assert_eq!(parse_expire("NEVER").unwrap(), EXPIRE_NEVER);
    assert_eq!(parse_duration("abc").unwrap_err().code, "usage");
    assert_eq!(parse_duration("-1h").unwrap_err().code, "usage");
    assert_eq!(parse_expire("abc").unwrap_err().code, "usage");
}

#[test]
fn parses_packed_refs_and_peeled_tags() {
    let sha1 = "0123456789abcdef0123456789abcdef01234567";
    let sha2 = "fedcba9876543210fedcba9876543210fedcba98";
    let sample = format!(
        "# pack-refs with: peeled fully-peeled sorted\n\
         {sha1} refs/heads/main\n\
         {sha1} refs/aigit/main\n\
         ^{sha2}\n"
    );
    assert_eq!(
        parse_packed_ref(&sample, "refs/aigit/main").as_deref(),
        Some(sha2)
    );
    let plain = format!("{sha1} refs/aigit/main\n");
    assert_eq!(
        parse_packed_ref(&plain, "refs/aigit/main").as_deref(),
        Some(sha1)
    );
    assert_eq!(parse_packed_ref(&plain, "refs/aigit/other"), None);
}

#[test]
fn auto_decision_always_runs_for_orphans_and_backoffs_unexpired_overflow() {
    assert_eq!(decide_auto(0, 0, 1, 32), AutoDecision::Run);
    assert_eq!(decide_auto(10, 0, 1, 32), AutoDecision::Run);
    assert_eq!(decide_auto(40, 0, 0, 32), AutoDecision::Backoff);
    assert_eq!(decide_auto(40, 33, 0, 32), AutoDecision::Run);
    assert_eq!(decide_auto(10, 10, 0, 32), AutoDecision::Skip);
}

#[test]
fn pending_runner_lease_and_cooldown_handle_bounds_and_clock_skew() {
    let lease_ms = timeouts::AUTO_PRUNE_LAUNCH_LEASE.as_millis() as u64;
    let p = Some(PendingRunner {
        real_prune_gen: 0,
        launched_at_ms: 10_000,
        bypass_backoff: false,
    });
    assert!(!pending_is_active(None, 10_000));
    assert!(pending_is_active(p, 10_000));
    assert!(pending_is_active(p, 10_000 + lease_ms - 1));
    assert!(!pending_is_active(p, 10_000 + lease_ms));
    // 时钟回拨时绝不永久卡住占位。
    assert!(!pending_is_active(p, 9_999));

    let stamp = Some(CooldownStamp {
        at: 1000,
        cooldown_secs: 300,
    });
    assert!(stamp_in_cooldown(stamp, 1000));
    assert!(stamp_in_cooldown(stamp, 1299));
    assert!(!stamp_in_cooldown(stamp, 1300));
    assert!(!stamp_in_cooldown(stamp, 999));

    assert_eq!(
        next_cooldown_stamp(stamp, false, 2000).cooldown_secs,
        BASE_COOLDOWN_SECS * 2
    );
    assert_eq!(
        next_cooldown_stamp(stamp, true, 2000).cooldown_secs,
        BASE_COOLDOWN_SECS
    );
}

#[test]
fn schedule_state_machine_prevents_backoff_from_blocking_run_and_avoids_double_backoff() {
    let store = temp_store("backoff-vs-run");
    let expired = CooldownStamp {
        at: now_secs().saturating_sub(1000),
        cooldown_secs: 300,
    };
    std::fs::write(
        store.join(crate::lower::LAST_PRUNE),
        serde_json::to_vec(&expired).unwrap(),
    )
    .unwrap();

    // A 和 B 基于同一旧快照通过前检。
    let snap_a = begin_auto_check(&store).unwrap().unwrap();
    let snap_b = begin_auto_check(&store).unwrap().unwrap();

    // A 先落盘 Backoff（300 -> 600）。
    commit_auto_backoff(&store, snap_a).unwrap();
    let after_a = read_last_prune_stamp(&store).unwrap();
    assert_eq!(after_a.cooldown_secs, 600);

    // B 的新 Run 仍可启动唯一 runner，且带 bypass_backoff。
    let mut spawned = 0usize;
    assert!(
        launch_auto_runner(&store, snap_b, || {
            spawned += 1;
            Ok(())
        })
        .unwrap()
    );
    assert_eq!(spawned, 1);
    assert!(
        read_sched_state(&store)
            .pending_runner
            .unwrap()
            .bypass_backoff
    );

    // 启动占位有效期内，另一个同批 Run 不得二次拉起。
    assert!(
        !launch_auto_runner(&store, snap_b, || {
            spawned += 1;
            Ok(())
        })
        .unwrap()
    );
    assert_eq!(spawned, 1);

    // runner 接管时允许越过 A 的 Backoff，且完成后若删 0 份不二次翻倍到 1200。
    let (guard, ctx) = enter_auto_prune(&store).unwrap().unwrap();
    assert!(ctx.bypassed_backoff);
    assert!(read_sched_state(&store).pending_runner.is_none());
    finish_real_prune(&store, false, Some(ctx));
    drop(guard);
    assert_eq!(read_last_prune_stamp(&store).unwrap().cooldown_secs, 600);
    assert_eq!(read_sched_state(&store).real_prune_gen, 1);

    // 若绕过 Backoff 的 runner 复核落入 Backoff，同样不二次翻倍。
    let _ = std::fs::remove_dir_all(&store);
}

#[test]
fn schedule_state_machine_rolls_back_on_spawn_error_and_respects_runner_backoff_bypass() {
    let store = temp_store("spawn-err");
    let snap = begin_auto_check(&store).unwrap().unwrap();
    let err = launch_auto_runner(&store, snap, || Err(crate::Error::new("io", "boom")));
    assert!(err.is_err());
    assert!(read_sched_state(&store).pending_runner.is_none());

    // 启动失败回滚后，下一次检查仍可立即启动。
    let snap2 = begin_auto_check(&store).unwrap().unwrap();
    commit_auto_backoff(&store, snap2).unwrap();
    let backed_off = read_last_prune_stamp(&store).unwrap();
    assert_eq!(backed_off.cooldown_secs, BASE_COOLDOWN_SECS);
    assert!(launch_auto_runner(&store, snap2, || Ok(())).unwrap());
    let (guard, ctx) = enter_auto_prune(&store).unwrap().unwrap();
    assert!(ctx.bypassed_backoff);
    record_auto_runner_backoff(&store, ctx).unwrap();
    drop(guard);
    assert_eq!(read_last_prune_stamp(&store).unwrap(), backed_off);

    let _ = std::fs::remove_dir_all(&store);
}
